//! The web UI's components against a real server, rendered to HTML.
//!
//! The browser's WebSocket is swapped for a native connection; the components and the client state they read are the same ones the browser runs.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use fools_bar_protocol::connection::Connection;
use fools_bar_protocol::schema::{
    self, Author, Catalogue, Index, Instance, MessageStatus, Session, SessionStatus,
};
use fools_bar_protocol::{DocId, Replica, SessionId};
use fools_bar_server::{Clock, Config, Echo, Listener, Providers};
use fools_bar_web::{App, CLIENT, Client, SessionView, Sources, Storage};
use leptos::prelude::*;
use tokio_util::sync::CancellationToken;

struct FixedClock;

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        1_700_000_000_000
    }
}

/// Starts a server replying with the echo provider, which reasons first if `reasons`.
fn start_server(dir: &Path, reasons: bool) -> CancellationToken {
    start_server_with_agents(dir, reasons, None)
}

/// Starts a server as [`start_server`] does, reading agent templates from `agents`.
fn start_server_with_agents(
    dir: &Path,
    reasons: bool,
    agents: Option<std::path::PathBuf>,
) -> CancellationToken {
    let listener = tokio::net::UnixListener::bind(dir.join("server.sock")).unwrap();
    let shutdown = CancellationToken::new();
    let config = Config {
        state_dir: dir.join("state"),
        web_root: None,
        providers: Providers::single(
            Echo {
                delay: Duration::from_secs(1),
                word_delay: Duration::from_secs(1),
                continues: true,
                reasons,
            },
            "echo",
        ),
        agents_dir: agents,
        clock: Box::new(FixedClock),
    };
    tokio::spawn(fools_bar_server::run(
        config,
        vec![Listener::Unix(listener)],
        shutdown.clone(),
    ));
    shutdown
}

struct Harness {
    owner: Owner,
    client: Client,
    connection: Connection,
}

/// Stands in for the browser's local storage, shared by the clients of one test as by the visits to one page.
#[derive(Clone, Default)]
struct MemoryStorage(Rc<RefCell<BTreeMap<DocId, Vec<u8>>>>);

impl Storage for MemoryStorage {
    fn load(&self, id: &DocId) -> Option<Vec<u8>> {
        self.0.borrow().get(id).cloned()
    }

    fn store(&self, id: &DocId, saved: &[u8]) {
        self.0.borrow_mut().insert(id.clone(), saved.to_vec());
    }
}

/// A client that hasn't connected, as the page is before its socket opens.
fn new_client(storage: Option<MemoryStorage>) -> (Owner, Client) {
    let owner = Owner::new();
    let client = owner.with(|| {
        let mut next = 0u8;
        let client = Client::new(Sources {
            session_id: Box::new(move || {
                next += 1;
                SessionId::from_bytes([next; 16])
            }),
            now_ms: Box::new(|| 1_700_000_000_000),
            user_agent: Some("TestBrowser/1.0".to_owned()),
            storage: storage.map(|s| Box::new(s) as Box<dyn Storage>),
        });
        provide_context(client);
        client
    });
    (owner, client)
}

fn render(owner: &Owner, view: impl FnOnce() -> AnyView) -> String {
    let html = owner.with(|| view().to_html());
    html.replace("><", ">\n<")
}

impl Harness {
    async fn connect(dir: &Path) -> Self {
        let (owner, client) = new_client(None);
        Self::attach(dir, owner, client).await
    }

    /// Connects a client made with [`new_client`].
    async fn attach(dir: &Path, owner: Owner, client: Client) -> Self {
        let mut replica = Replica::new();
        let connection = Connection::connect(&dir.join("server.sock"), &mut replica)
            .await
            .unwrap();
        client.update(Replica::reset);
        client.connected.set(true);
        let mut harness = Self {
            owner,
            client,
            connection,
        };
        harness.flush().await;
        harness
            .pump_until(|r| {
                let catalogue = Catalogue::read(r.doc(&DocId::Agents)?).ok()?;
                (r.loaded(&DocId::Index) && !catalogue.agents.is_empty()).then_some(())
            })
            .await;
        harness
    }

    /// Sends what the client queued, as the browser's socket would.
    async fn flush(&mut self) {
        let messages = self.client.update(Replica::take_outgoing);
        self.connection.send_messages(messages).await.unwrap();
    }

    async fn pump_until<T>(&mut self, mut f: impl FnMut(&Replica) -> Option<T>) -> T {
        loop {
            if let Some(found) = self.client.with(&mut f) {
                return found;
            }
            let message =
                tokio::time::timeout(Duration::from_secs(600), self.connection.next_message())
                    .await
                    .expect("timed out waiting on the server")
                    .unwrap();
            self.client.receive(message);
            self.flush().await;
        }
    }

    fn render(&self, view: impl FnOnce() -> AnyView) -> String {
        render(&self.owner, view)
    }
}

fn reasoned_reply(r: &Replica, id: &SessionId) -> Option<(String, String, MessageStatus)> {
    let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
    let reply = session.messages.get(1)?;
    Some((reply.reasoning.clone(), reply.text.clone(), reply.status))
}

fn reply(r: &Replica, id: &SessionId) -> Option<(String, MessageStatus)> {
    let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
    let reply = session.messages.get(1)?;
    Some((reply.text.clone(), reply.status))
}

#[tokio::test(start_paused = true)]
async fn shows_a_session_as_its_reply_streams_in() {
    let dir = tempfile::tempdir().unwrap();
    let shutdown = start_server(dir.path(), false);
    let mut harness = Harness::connect(dir.path()).await;

    let id = harness.client.create_session("greeting", "default");
    harness.client.open(&id);
    harness.flush().await;
    harness
        .pump_until(|r| r.loaded(&DocId::Session(id.clone())).then_some(()))
        .await;
    harness.client.post(&id, "hello brave new world");
    harness.flush().await;

    harness
        .pump_until(|r| {
            (reply(r, &id)? == ("hello brave ".into(), MessageStatus::Streaming)).then_some(())
        })
        .await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "streaming",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );

    harness
        .pump_until(|r| (reply(r, &id)?.1 == MessageStatus::Complete).then_some(()))
        .await;
    harness
        .pump_until(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (index.get(&id)?.status == SessionStatus::Idle).then_some(())
        })
        .await;
    insta::assert_snapshot!("app", harness.render(|| view! { <App/> }.into_any()));
    // The message records the client and browser that sent it, and the server records seeing it.
    let sent = harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
            Some(session.messages.first()?.metadata.clone())
        })
        .await;
    assert_eq!(sent.client.as_deref(), Some(CLIENT));
    assert_eq!(sent.user_agent.as_deref(), Some("TestBrowser/1.0"));
    assert_eq!(sent.received, Some(1_700_000_000_000));
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn starts_a_session_with_the_chosen_agent() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    std::fs::write(
        agents.join("reviewer.md"),
        "---\ndisplay_name: Reviewer\ndescription: Reviews changes.\n---\nReview.\n",
    )
    .unwrap();
    let shutdown = start_server_with_agents(dir.path(), false, Some(agents));
    let mut harness = Harness::connect(dir.path()).await;
    harness
        .pump_until(|r| {
            let catalogue = Catalogue::read(r.doc(&DocId::Agents)?).ok()?;
            (catalogue.agents.len() == 2).then_some(())
        })
        .await;
    insta::assert_snapshot!(
        "choosing_agent",
        harness.render(|| view! { <App/> }.into_any())
    );

    let id = harness.client.create_session("review", "reviewer");
    harness.flush().await;
    harness
        .pump_until(|r| r.loaded(&DocId::Session(id.clone())).then_some(()))
        .await;
    harness.client.post(&id, "hi");
    harness.flush().await;
    harness
        .pump_until(|r| (reply(r, &id)? == ("hi".into(), MessageStatus::Complete)).then_some(()))
        .await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "chosen_agent",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );
    let session = harness.client.session(&id).unwrap();
    assert_eq!(
        session.agents,
        [Instance {
            id: "reviewer".to_owned(),
            template: "reviewer".to_owned(),
        }]
    );
    assert_eq!(
        session.messages[1].author,
        Author::Agent("reviewer".to_owned())
    );
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn labels_each_message_by_who_wrote_it() {
    let dir = tempfile::tempdir().unwrap();
    let shutdown = start_server(dir.path(), false);
    let mut harness = Harness::connect(dir.path()).await;

    let id = harness.client.create_session("team", "default");
    harness.client.open(&id);
    harness.flush().await;
    let doc = DocId::Session(id.clone());
    harness.pump_until(|r| r.loaded(&doc).then_some(())).await;
    // Others' messages are posted by the server, as it will for agents in other sessions and its own notices.
    harness.client.update(|r| {
        r.change(&doc, |tx| {
            let notice = Author::System("scheduler".to_owned());
            schema::push_message(tx, "n", &notice, "a reminder", MessageStatus::Complete, 0);
            schema::set_recipient(tx, "n", &Author::Agent("other".to_owned()));
            let reviewer = Author::Agent("3f2a:reviewer".to_owned());
            schema::push_message(tx, "r", &reviewer, "done", MessageStatus::Complete, 0);
        })
    });
    harness.flush().await;
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 3 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "authors",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn folds_a_reply_s_reasoning_away() {
    let dir = tempfile::tempdir().unwrap();
    let shutdown = start_server(dir.path(), true);
    let mut harness = Harness::connect(dir.path()).await;

    let id = harness.client.create_session("greeting", "default");
    harness.client.open(&id);
    harness.flush().await;
    harness
        .pump_until(|r| r.loaded(&DocId::Session(id.clone())).then_some(()))
        .await;
    harness.client.post(&id, "hello world");
    harness.flush().await;

    harness
        .pump_until(|r| {
            let thinking = ("They want ".into(), String::new(), MessageStatus::Streaming);
            (reasoned_reply(r, &id)? == thinking).then_some(())
        })
        .await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "thinking",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );

    harness
        .pump_until(|r| (reply(r, &id)?.1 == MessageStatus::Complete).then_some(()))
        .await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "thought",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn shows_a_tool_call_with_its_result() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    std::fs::write(
        agents.join("default.md"),
        "---\ntools: [list_sessions]\n---\n",
    )
    .unwrap();
    let shutdown = start_server_with_agents(dir.path(), false, Some(agents));
    let mut harness = Harness::connect(dir.path()).await;

    let id = harness.client.create_session("lister", "default");
    harness.client.open(&id);
    harness.flush().await;
    harness
        .pump_until(|r| r.loaded(&DocId::Session(id.clone())).then_some(()))
        .await;
    harness.client.post(&id, "/call list_sessions");
    harness.flush().await;
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 4 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "tool_call",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn shows_stored_sessions_and_takes_messages_while_offline() {
    let dir = tempfile::tempdir().unwrap();
    let shutdown = start_server(dir.path(), false);
    let storage = MemoryStorage::default();
    let (owner, client) = new_client(Some(storage.clone()));
    let mut harness = Harness::attach(dir.path(), owner, client).await;

    let id = harness.client.create_session("trip", "default");
    harness.flush().await;
    let doc = DocId::Session(id.clone());
    harness.pump_until(|r| r.loaded(&doc).then_some(())).await;
    harness.client.post(&id, "pack light");
    harness.flush().await;
    harness
        .pump_until(|r| {
            (reply(r, &id)? == ("pack light".into(), MessageStatus::Complete)).then_some(())
        })
        .await;
    harness
        .pump_until(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (index.get(&id)?.status == SessionStatus::Idle).then_some(())
        })
        .await;
    // Another session, started elsewhere, that this page never opens while connected.
    let elsewhere = SessionId::from_bytes([9; 16]);
    harness.client.update(|r| {
        r.change(&DocId::Index, |tx| {
            schema::add_session(tx, &elsewhere, "elsewhere", 0)
        })
    });
    harness.flush().await;
    // The page closing stores what it has, as leaving the session does.
    harness.client.close(&id);
    drop(harness);

    // A later visit with no connection opens what was stored, and keeps what's posted for when it connects.
    let (owner, client) = new_client(Some(storage));
    client.open(&id);
    client.post(&id, "and an umbrella");
    let view_id = id.clone();
    insta::assert_snapshot!(
        "offline",
        render(&owner, move || {
            view! { <App/><SessionView id=view_id on_back=Callback::new(|()| ())/> }.into_any()
        })
    );

    // A session it never had says why it can't be shown, and still does after it's left and opened again.
    for _ in 0..2 {
        client.open(&elsewhere);
        let view_id = elsewhere.clone();
        insta::assert_snapshot!(
            "offline_unseen",
            render(&owner, move || view! { <SessionView id=view_id/> }
                .into_any())
        );
        client.close(&elsewhere);
    }

    let mut harness = Harness::attach(dir.path(), owner, client).await;
    let seen = harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let posted = session
                .messages
                .iter()
                .find(|m| m.text == "and an umbrella")?;
            posted.metadata.received
        })
        .await;
    assert_eq!(seen, 1_700_000_000_000);
    shutdown.cancel();
}
