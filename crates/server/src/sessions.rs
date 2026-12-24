//! Running sessions: one task per session in the index, its agent replying to each new message in turn.
//!
//! Each reply reads the agent's template afresh, so its model and instructions are whatever its file says when the reply starts.
//!
//! The documents are the only record of what's left to do: a session where someone has written since its agent last did needs a reply, and one whose agent's last message is a reply still marked streaming was cut off.
//! So starting up after a shutdown or crash needs no queue of its own: every session's task looks at its document and carries on from there.
//! A reply whose generation fails is left the same way, and picked up again after a delay.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use fools_bar_protocol::schema::{
    self, Author, Index, Instance, MessageStatus, Pending, Role, Session, SessionStatus,
};
use fools_bar_protocol::{DocId, SessionId};
use futures::StreamExt;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::Config;
use crate::agents::{self, Template, Templates};
use crate::provider::{Part, Piece, Provider, Resume, Turn};
use crate::store::{Entry, Store};

/// Watches the index, starting a task for each session listed in it, until `shutdown`.
pub async fn supervise(
    store: Arc<Store>,
    templates: Arc<Templates>,
    config: Arc<Config>,
    shutdown: CancellationToken,
) {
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
                    templates: templates.clone(),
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
    templates: Arc<Templates>,
    config: Arc<Config>,
    shutdown: CancellationToken,
}

/// The agent replying, with what it replies with.
struct Agent<'a> {
    author: Author,
    template: Template,
    system: String,
    provider: &'a dyn Provider,
}

/// How a reply ended.
enum Ended {
    Complete,
    Shutdown,
    /// The provider failed; the reply is left streaming, to be resumed like one a crash cut off.
    Failed,
}

/// How long to wait before resuming a reply after `failures` failures in a row.
fn backoff(failures: u32) -> Duration {
    const FIRST: Duration = Duration::from_secs(1);
    const MAX: Duration = Duration::from_secs(60);
    FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(MAX)
}

impl SessionTask {
    async fn run(self) -> anyhow::Result<()> {
        let doc = self.store.get(&DocId::Session(self.id.clone()))?;
        let mut changed = doc.subscribe();
        // A template that couldn't be read may be fixed, which shows in the catalogue.
        let mut catalogue = self.store.get(&DocId::Agents)?.subscribe();
        let mut failures = 0;
        loop {
            changed.borrow_and_update();
            catalogue.borrow_and_update();
            let session = doc.read(Session::read)?;
            let instance = self.instance(&session);
            let author = instance.author();
            self.stamp_received(&doc, &author)?;
            let pending = session.pending(&author);
            let agent = match pending.as_ref().map(|_| self.agent(&instance)) {
                Some(Ok(agent)) => Some(agent),
                Some(Err(e)) => {
                    tracing::warn!("session {}: can't reply as {}: {e:#}", self.id, instance.id);
                    None
                }
                None => None,
            };
            let ended = match (pending, agent) {
                (None, _) | (_, None) => {
                    self.set_status(SessionStatus::Idle)?;
                    tokio::select! {
                        () = self.shutdown.cancelled() => return Ok(()),
                        result = changed.changed() => if result.is_err() { return Ok(()) },
                        result = catalogue.changed() => if result.is_err() { return Ok(()) },
                    }
                    continue;
                }
                (Some(Pending::Reply), Some(agent)) => {
                    self.set_status(SessionStatus::Running)?;
                    let conversation = conversation(&session, &agent.author, None);
                    self.reply(&doc, &agent, &conversation).await?
                }
                // Every reply this task starts is finished before it looks again, so one still streaming was left by an earlier run of the server.
                (Some(Pending::Unfinished(reply)), Some(agent)) => {
                    self.set_status(SessionStatus::Running)?;
                    let conversation = conversation(&session, &agent.author, Some(&reply));
                    let partial = session
                        .messages
                        .iter()
                        .find(|m| m.id == reply)
                        .map(|m| m.text.clone())
                        .unwrap_or_default();
                    let model = &agent.template.model.model;
                    match agent.provider.resume(model, &conversation, &partial) {
                        // There's nothing to keep but perhaps some reasoning, which the retry will redo, so it's started over in place.
                        _ if partial.is_empty() => {
                            tracing::info!("session {}: retrying reply {reply}", self.id);
                            doc.change(|tx| schema::clear_reasoning(tx, &reply))?;
                            self.stream(&doc, &agent, &conversation, &reply, "").await?
                        }
                        Resume::Continue => {
                            tracing::info!("session {}: continuing reply {reply}", self.id);
                            self.stream(&doc, &agent, &conversation, &reply, &partial)
                                .await?
                        }
                        Resume::Restart => {
                            tracing::info!("session {}: restarting reply {reply}", self.id);
                            doc.change(|tx| {
                                schema::set_message_status(tx, &reply, MessageStatus::Interrupted)
                            })?;
                            self.reply(&doc, &agent, &conversation).await?
                        }
                    }
                }
            };
            match ended {
                Ended::Complete => failures = 0,
                Ended::Shutdown => return Ok(()),
                Ended::Failed => {
                    failures += 1;
                    let delay = backoff(failures);
                    tracing::info!("session {}: resuming in {delay:?}", self.id);
                    tokio::select! {
                        () = self.shutdown.cancelled() => return Ok(()),
                        () = tokio::time::sleep(delay) => {}
                    }
                }
            }
        }
    }

    /// The agent that replies in the session.
    ///
    /// Sessions only have one until the rule for which agent replies to what lets several take turns, so if a session lists more, the first by id replies.
    fn instance(&self, session: &Session) -> Instance {
        if session.agents.len() > 1 {
            tracing::warn!(
                "session {}: has several agents, but only the first, {}, replies",
                self.id,
                session.agents[0].id
            );
        }
        session
            .agents
            .first()
            .cloned()
            .unwrap_or_else(Instance::default_agent)
    }

    /// Reads `instance`'s template, for a reply about to start.
    fn agent(&self, instance: &Instance) -> anyhow::Result<Agent<'_>> {
        let providers = &self.config.providers;
        let template = self.templates.load(&instance.template, providers)?;
        let provider = providers
            .get(&template.model.provider)
            .expect("templates are checked against the providers");
        Ok(Agent {
            author: instance.author(),
            system: agents::system_prompt(&instance.id, &template),
            template,
            provider,
        })
    }

    /// Starts a new reply and generates it.
    async fn reply(
        &self,
        doc: &Entry,
        agent: &Agent<'_>,
        conversation: &[Turn],
    ) -> anyhow::Result<Ended> {
        let reply = schema::new_message_id();
        let now = self.config.clock.now_ms();
        doc.change(|tx| {
            schema::push_message(tx, &reply, &agent.author, "", MessageStatus::Streaming, now);
        })?;
        self.stream(doc, agent, conversation, &reply, "").await
    }

    /// Generates the rest of a reply that already holds `prefill`, appending as it goes.
    ///
    /// On shutdown the reply is left marked streaming, for the next run of the server to pick up, and on failure for this one to.
    async fn stream(
        &self,
        doc: &Entry,
        agent: &Agent<'_>,
        conversation: &[Turn],
        reply: &str,
        prefill: &str,
    ) -> anyhow::Result<Ended> {
        let template = &agent.template;
        let model = &template.model;
        doc.change(|tx| {
            schema::start_metadata(tx, reply, &template.name, &model.provider, &model.model)
        })?;
        let mut pieces =
            agent
                .provider
                .generate(&model.model, &agent.system, conversation, prefill);
        // Messages the user posts while the reply is written are seen as they arrive.
        let mut changed = doc.subscribe();
        loop {
            let piece = tokio::select! {
                () = self.shutdown.cancelled() => return Ok(Ended::Shutdown),
                result = changed.changed() => {
                    if result.is_ok() {
                        self.stamp_received(doc, &agent.author)?;
                    }
                    continue;
                }
                piece = pieces.next() => piece,
            };
            match piece {
                Some(Ok(Piece::Text(text))) => {
                    doc.change(|tx| schema::append_text(tx, reply, &text))?;
                }
                Some(Ok(Piece::Reasoning(text))) => {
                    doc.change(|tx| schema::append_reasoning(tx, reply, &text))?;
                }
                Some(Ok(Piece::Report(report))) => {
                    doc.change(|tx| schema::record_report(tx, reply, &report))?;
                }
                Some(Err(e)) => {
                    tracing::warn!(
                        "session {}: generating reply {reply} failed: {e:#}",
                        self.id
                    );
                    return Ok(Ended::Failed);
                }
                None => {
                    let now = self.config.clock.now_ms();
                    doc.change(|tx| {
                        schema::set_finished(tx, reply, now);
                        schema::set_message_status(tx, reply, MessageStatus::Complete)
                    })?;
                    return Ok(Ended::Complete);
                }
            }
        }
    }

    /// Records the server seeing the user's messages it hasn't yet.
    fn stamp_received(&self, doc: &Entry, agent: &Author) -> anyhow::Result<()> {
        let unreceived = doc.read(|doc| schema::unreceived(doc, agent));
        if !unreceived.is_empty() {
            let now = self.config.clock.now_ms();
            doc.change(|tx| {
                for id in &unreceived {
                    schema::set_received(tx, id, now);
                }
            })?;
        }
        Ok(())
    }

    fn set_status(&self, status: SessionStatus) -> anyhow::Result<()> {
        self.index
            .change(|tx| schema::set_session_status(tx, &self.id, status))
    }
}

/// The conversation to hand a provider, as `agent` sees it: every message it can see but interrupted replies and `excluding`, with consecutive messages handed over as the same role joined.
///
/// Replies are handed back without their reasoning, as reasoning models expect, and no agent is handed another's.
fn conversation(session: &Session, agent: &Author, excluding: Option<&str>) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    let messages = session.messages.iter().filter(|m| {
        m.status != MessageStatus::Interrupted
            && Some(m.id.as_str()) != excluding
            && m.visible_to(agent)
    });
    for m in messages {
        let role = if &m.author == agent {
            Role::Assistant
        } else {
            Role::User
        };
        let part = Part {
            author: m.author.clone(),
            text: m.text.clone(),
        };
        match turns.last_mut() {
            Some(turn) if turn.role == role => turn.parts.push(part),
            _ => turns.push(Turn {
                role,
                parts: vec![part],
            }),
        }
    }
    turns
}
