//! Running sessions: one task per session in the index, replying to each user message in turn.
//!
//! The documents are the only record of what's left to do: a session whose last message is the user's needs a reply, and one whose last message is a reply still marked streaming was cut off.
//! So starting up after a shutdown or crash needs no queue of its own: every session's task looks at its document and carries on from there.

use std::collections::HashSet;
use std::sync::Arc;

use fools_bar_protocol::schema::{
    self, Index, MessageStatus, Pending, Role, Session, SessionStatus,
};
use fools_bar_protocol::{DocId, SessionId};
use futures::StreamExt;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::Config;
use crate::provider::{Resume, Turn};
use crate::store::{Entry, Store};

/// Watches the index, starting a task for each session listed in it, until `shutdown`.
pub async fn supervise(store: Arc<Store>, config: Arc<Config>, shutdown: CancellationToken) {
    let mut tasks = JoinSet::new();
    let index = match store.get(&DocId::Index) {
        Ok(index) => index,
        Err(e) => {
            tracing::error!("couldn't load the index: {e:#}");
            return;
        }
    };
    let mut changed = index.subscribe();
    let mut running = HashSet::new();
    loop {
        let listed = match index.read(Index::read) {
            Ok(listed) => listed,
            Err(e) => {
                tracing::error!("couldn't read the index: {e:#}");
                return;
            }
        };
        for entry in listed.sessions {
            if running.insert(entry.id.clone()) {
                let task = SessionTask {
                    id: entry.id,
                    index: index.clone(),
                    store: store.clone(),
                    config: config.clone(),
                    shutdown: shutdown.clone(),
                };
                tasks.spawn(async move {
                    let id = task.id.clone();
                    if let Err(e) = task.run().await {
                        tracing::error!("session {id} stopped: {e:#}");
                    }
                });
            }
        }
        tokio::select! {
            () = shutdown.cancelled() => break,
            result = changed.changed() => if result.is_err() { break },
        }
    }
    while tasks.join_next().await.is_some() {}
}

struct SessionTask {
    id: SessionId,
    index: Arc<Entry>,
    store: Arc<Store>,
    config: Arc<Config>,
    shutdown: CancellationToken,
}

/// How a reply ended.
enum Ended {
    Complete,
    Shutdown,
}

impl SessionTask {
    async fn run(self) -> anyhow::Result<()> {
        let doc = self.store.get(&DocId::Session(self.id.clone()))?;
        let mut changed = doc.subscribe();
        loop {
            changed.borrow_and_update();
            let session = doc.read(Session::read)?;
            let ended = match session.pending() {
                None => {
                    self.set_status(SessionStatus::Idle)?;
                    tokio::select! {
                        () = self.shutdown.cancelled() => return Ok(()),
                        result = changed.changed() => if result.is_err() { return Ok(()) },
                    }
                    continue;
                }
                Some(Pending::Reply) => {
                    self.set_status(SessionStatus::Running)?;
                    let conversation = conversation(&session, None);
                    self.reply(&doc, &conversation).await?
                }
                // Every reply this task starts is finished before it looks again, so one still streaming was left by an earlier run of the server.
                Some(Pending::Unfinished(reply)) => {
                    self.set_status(SessionStatus::Running)?;
                    let conversation = conversation(&session, Some(&reply));
                    let partial = session
                        .messages
                        .iter()
                        .find(|m| m.id == reply)
                        .map(|m| m.text.clone())
                        .unwrap_or_default();
                    match self.config.provider.resume(&conversation, &partial) {
                        Resume::Continue => {
                            tracing::info!("session {}: continuing reply {reply}", self.id);
                            self.stream(&doc, &conversation, &reply, &partial).await?
                        }
                        Resume::Restart => {
                            tracing::info!("session {}: restarting reply {reply}", self.id);
                            doc.change(|tx| {
                                schema::set_message_status(tx, &reply, MessageStatus::Interrupted)
                            })?;
                            self.reply(&doc, &conversation).await?
                        }
                    }
                }
            };
            if let Ended::Shutdown = ended {
                return Ok(());
            }
        }
    }

    /// Starts a new reply and generates it.
    async fn reply(&self, doc: &Entry, conversation: &[Turn]) -> anyhow::Result<Ended> {
        let reply = schema::new_message_id();
        let now = self.config.clock.now_ms();
        doc.change(|tx| {
            schema::push_message(
                tx,
                &reply,
                Role::Assistant,
                "",
                MessageStatus::Streaming,
                now,
            );
        })?;
        self.stream(doc, conversation, &reply, "").await
    }

    /// Generates the rest of a reply that already holds `prefill`, appending as it goes.
    ///
    /// On shutdown the reply is left marked streaming, for the next run of the server to pick up.
    async fn stream(
        &self,
        doc: &Entry,
        conversation: &[Turn],
        reply: &str,
        prefill: &str,
    ) -> anyhow::Result<Ended> {
        let mut pieces = self.config.provider.generate(conversation, prefill);
        loop {
            let piece = tokio::select! {
                () = self.shutdown.cancelled() => return Ok(Ended::Shutdown),
                piece = pieces.next() => piece,
            };
            match piece {
                Some(text) => {
                    doc.change(|tx| schema::append_text(tx, reply, &text))?;
                }
                None => {
                    doc.change(|tx| {
                        schema::set_message_status(tx, reply, MessageStatus::Complete)
                    })?;
                    return Ok(Ended::Complete);
                }
            }
        }
    }

    fn set_status(&self, status: SessionStatus) -> anyhow::Result<()> {
        self.index
            .change(|tx| schema::set_session_status(tx, &self.id, status))
    }
}

/// The conversation to hand a provider: every message but interrupted replies and `excluding`.
fn conversation(session: &Session, excluding: Option<&str>) -> Vec<Turn> {
    session
        .messages
        .iter()
        .filter(|m| m.status != MessageStatus::Interrupted && Some(m.id.as_str()) != excluding)
        .map(|m| Turn {
            role: m.role,
            text: m.text.clone(),
        })
        .collect()
}
