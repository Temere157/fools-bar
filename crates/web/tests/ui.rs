//! The web UI's components against a real server, rendered to HTML.
//!
//! The browser's WebSocket is swapped for a native connection; the components and the client state they read are the same ones the browser runs.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use fools_bar_protocol::commands::{self, Command, Draft, Help};
use fools_bar_protocol::connection::Connection;
use fools_bar_protocol::grants::{self, Choice, Effect, Grants, Reach, Resource, Scope};
use fools_bar_protocol::mcp::{Action, Servers};
use fools_bar_protocol::schema::{
    self, Author, Catalogue, Index, Instance, Link, LinkKind, MessageStatus, Session, SessionStatus,
};
use fools_bar_protocol::wire::{Hello, Incompatible, ServerMessage};
use fools_bar_protocol::{DocId, Replica, ServerId, SessionId};
use fools_bar_server::{
    Clock, Config, Echo, FetchConfig, Listener, McpAuth, McpConfig, McpOAuth, McpServer, Providers,
    SandboxConfig,
};
use fools_bar_web::{
    App, CLIENT, Client, CommandHelp, GrantsView, McpView, Reconnect, RequestsView,
    SessionGrantsView, SessionMenu, SessionView, Sources, Storage,
};
use leptos::prelude::*;
use tokio_util::sync::CancellationToken;

#[path = "../../server/tests/common/mcp.rs"]
#[allow(dead_code)]
mod fake_mcp;

use fake_mcp::{FakeMcp, Requires};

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
    start_server_with_mcp(dir, reasons, agents, Default::default())
}

/// Starts a server as [`start_server_with_agents`] does, calling tools from the MCP servers `mcp` configures.
fn start_server_with_mcp(
    dir: &Path,
    reasons: bool,
    agents: Option<std::path::PathBuf>,
    mcp: McpConfig,
) -> CancellationToken {
    // MCP servers' authorization servers are discovered as fetches are, and the fakes listen on loopback.
    let fetch = FetchConfig {
        private_addresses: !mcp.servers.is_empty(),
        ..FetchConfig::default()
    };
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
        sandbox: SandboxConfig::from_env(),
        fetch,
        mcp,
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
struct MemoryStorage {
    values: Rc<RefCell<BTreeMap<String, Vec<u8>>>>,
    /// How many bytes of values it holds, if limited, as local storage is.
    capacity: Option<usize>,
}

impl Storage for MemoryStorage {
    fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.values.borrow().get(key).cloned()
    }

    fn set(&self, key: &str, value: &[u8]) -> bool {
        let mut values = self.values.borrow_mut();
        let others: usize = values
            .iter()
            .filter(|(k, _)| *k != key)
            .map(|(_, v)| v.len())
            .sum();
        if self.capacity.is_some_and(|c| others + value.len() > c) {
            return false;
        }
        values.insert(key.to_owned(), value.to_vec());
        true
    }

    fn remove(&self, key: &str) {
        self.values.borrow_mut().remove(key);
    }

    fn keys(&self) -> Vec<String> {
        self.values.borrow().keys().cloned().collect()
    }
}

/// A client that hasn't connected, as the page is before its socket opens.
fn new_client(storage: Option<MemoryStorage>) -> (Owner, Client) {
    new_client_reloading(storage, |_| false)
}

/// A client as [`new_client`] makes, whose page reloads as `reload` says.
fn new_client_reloading(
    storage: Option<MemoryStorage>,
    reload: impl FnMut(&Incompatible) -> bool + 'static,
) -> (Owner, Client) {
    new_client_with(storage, |sources| sources.reload = Box::new(reload))
}

/// A client as [`new_client`] makes, with `adjust` changing what it's given first.
fn new_client_with(
    storage: Option<MemoryStorage>,
    adjust: impl FnOnce(&mut Sources),
) -> (Owner, Client) {
    let owner = Owner::new();
    let client = owner.with(|| {
        let mut next = 0u8;
        let mut sources = Sources {
            session_id: Box::new(move || {
                next += 1;
                SessionId::from_bytes([next; 8])
            }),
            now_ms: Box::new(|| 1_700_000_000_000),
            user_agent: Some("TestBrowser/1.0".to_owned()),
            time_zone: Some("Pacific/Auckland".to_owned()),
            storage: storage.map(|s| Box::new(s) as Box<dyn Storage>),
            reload: Box::new(|_| false),
            web_version: None,
            reload_for_web: Box::new(|_| false),
            reload_now: Box::new(|| {}),
        };
        adjust(&mut sources);
        let client = Client::new(sources);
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
        let mut harness = Self {
            owner,
            client,
            connection,
        };
        harness.flush().await;
        harness
            .pump_until(|r| {
                let catalogue = Catalogue::read(r.doc(&DocId::Agents)?).ok()?;
                (r.greeted() && r.loaded(&DocId::Index) && !catalogue.agents.is_empty())
                    .then_some(())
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

    /// Waits until the server has finished working on the session, so whether it shows as running doesn't depend on timing.
    async fn wait_idle(&mut self, id: &SessionId) {
        self.pump_until(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (index.get(id)?.status == SessionStatus::Idle).then_some(())
        })
        .await;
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
async fn marks_sessions_streaming_and_with_new_messages() {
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
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (reply(r, &id)?.1 == MessageStatus::Streaming
                && index.get(&id)?.status == SessionStatus::Streaming)
                .then_some(())
        })
        .await;
    // Left while the reply streams, so it finishes unseen.
    harness.client.close(&id);
    insta::assert_snapshot!(
        "sessions_streaming",
        harness.render(|| view! { <App/> }.into_any())
    );

    harness.wait_idle(&id).await;
    insta::assert_snapshot!(
        "sessions_unseen",
        harness.render(|| view! { <App/> }.into_any())
    );

    // Opened while the page is hidden, it's not seen until the page shows.
    let unseen = |client: &Client| client.index().get(&id).is_some_and(|e| e.unseen());
    harness.client.set_visible(false);
    harness.client.open(&id);
    harness.flush().await;
    // It starts at the end of the copy stored when it was left, saying the latest is on its way.
    assert!(!harness.client.synced(&id));
    assert!(harness.client.take_to_end(&id));
    assert!(!harness.client.take_to_end(&id));
    // Its stored copy is from when it was left, mid-reply, so it waits for the rest.
    harness
        .pump_until(|r| (reply(r, &id)?.1 == MessageStatus::Complete).then_some(()))
        .await;
    assert!(unseen(&harness.client));
    harness.client.set_visible(true);
    harness.flush().await;
    assert!(!unseen(&harness.client));
    // It moves on to where the new messages start rather than the end.
    assert!(!harness.client.take_to_end(&id));
    // Marked where the messages it hadn't seen start, until it's left.
    let view_id = id.clone();
    insta::assert_snapshot!(
        "opened_unseen",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );
    harness.client.close(&id);
    assert_eq!(harness.client.first_new(&id), None);
    insta::assert_snapshot!(
        "sessions_seen",
        harness.render(|| view! { <App/> }.into_any())
    );
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn stops_a_session_from_its_button() {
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

    // What the stop button does.
    harness.client.stop(&id);
    harness.flush().await;
    harness
        .pump_until(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
            let stop = session.messages.get(2)?;
            (index.get(&id)?.status == SessionStatus::Idle && stop.metadata.received.is_some())
                .then_some(())
        })
        .await;
    assert_eq!(
        harness.pump_until(|r| reply(r, &id)).await,
        ("hello brave ".into(), MessageStatus::Complete)
    );
    // The button is gone, as there's nothing left to stop.
    let view_id = id.clone();
    insta::assert_snapshot!(
        "stopped",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );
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
    harness.wait_idle(&id).await;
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
    let builds = harness.client.create_session("builds", "default");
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
            // An agent in another session is named alone, over a line naming its session, which links to it.
            // The session's only agent goes without saying as the recipient.
            let reviewer = Author::in_session(&builds, "reviewer");
            schema::push_message(tx, "r", &reviewer, "done", MessageStatus::Complete, 0);
            schema::set_recipient(tx, "r", &Author::default_agent());
            // Any other recipient is named on that line.
            schema::push_message(
                tx,
                "q",
                &reviewer,
                "over to you",
                MessageStatus::Complete,
                0,
            );
            schema::set_recipient(tx, "q", &Author::Agent("other".to_owned()));
        })
    });
    harness.flush().await;
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 4 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle(&id).await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "authors",
        harness.render(move || {
            view! { <SessionView id=view_id on_open=Callback::new(|_| {})/> }.into_any()
        })
    );
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn shows_reactions_and_toggles_the_users_own() {
    let dir = tempfile::tempdir().unwrap();
    let shutdown = start_server(dir.path(), false);
    let mut harness = Harness::connect(dir.path()).await;

    let id = harness.client.create_session("reactions", "default");
    harness.client.open(&id);
    harness.flush().await;
    let doc = DocId::Session(id.clone());
    harness.pump_until(|r| r.loaded(&doc).then_some(())).await;
    harness.client.post(&id, "hello");
    harness.flush().await;
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 2 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle(&id).await;
    let reply = harness.client.session(&id).unwrap().messages[1].id.clone();
    // An agent's reaction is written by the server, as `react` does.
    harness.client.update(|r| {
        r.change(&doc, |tx| {
            schema::add_reaction(tx, &reply, "👍", &Author::default_agent(), 0);
        })
    });
    // The user's own, one of them on the same emoji, and one put on and taken off again.
    harness.client.react(&id, &reply, "👍");
    harness.client.react(&id, &reply, "🎉");
    harness.client.react(&id, &reply, "👀");
    harness.client.react(&id, &reply, "👀");
    harness.flush().await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "reactions",
        harness.render(move || {
            view! { <SessionView id=view_id on_open=Callback::new(|_| {})/> }.into_any()
        })
    );
    let reactions = &harness.client.session(&id).unwrap().messages[1].reactions;
    let emoji: Vec<(&str, &Author)> = reactions
        .iter()
        .map(|r| (r.emoji.as_str(), &r.by))
        .collect();
    assert_eq!(
        emoji,
        // The user's were added at the same moment, by this test's clock, so they're in the order of their emoji.
        [
            ("👍", &Author::default_agent()),
            ("🎉", &Author::User),
            ("👍", &Author::User)
        ]
    );
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn shows_repositories_with_links_to_their_patches() {
    let dir = tempfile::tempdir().unwrap();
    let shutdown = start_server(dir.path(), false);
    let mut harness = Harness::connect(dir.path()).await;

    let id = harness.client.create_session("work", "default");
    harness.client.open(&id);
    harness.flush().await;
    let doc = DocId::Session(id.clone());
    harness.pump_until(|r| r.loaded(&doc).then_some(())).await;
    for command in [
        "/repository https://github.com/a/fools-bar.git dev",
        "/repository https://github.com/b/fools-bar",
        "/repository ssh://example.invalid/c",
    ] {
        let Draft::Command(invocation) = commands::parse(command, commands::Client::Web) else {
            panic!("{command} isn't a command");
        };
        harness.client.run(&id, &invocation);
    }
    // What became of each is written by the server, once a command clones them in.
    harness.client.update(|r| {
        r.change(&doc, |tx| {
            schema::set_repository_cloned(tx, "fools-bar", Ok("0123456789abcdef0123"));
            schema::set_repository_cloned(
                tx,
                "c",
                Err("only https:// and file:// repositories can be cloned"),
            );
        })
    });
    let view_id = id.clone();
    insta::assert_snapshot!(
        "repositories",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );
    shutdown.cancel();
}

#[test]
fn explains_commands_as_they_are_typed() {
    let owner = Owner::new();
    let render_help = |draft: &str, error: Option<&str>| {
        let help = commands::help(draft, commands::Client::Web);
        let error = error.map(str::to_owned);
        render(&owner, move || {
            let pick = Callback::new(|_: &'static Command| {});
            view! { <CommandHelp help=Signal::stored(help) picked=Signal::stored(0) error=Signal::stored(error) pick/> }
                .into_any()
        })
    };
    insta::assert_snapshot!("command_names", render_help("/", None));
    insta::assert_snapshot!(
        "command_usage",
        render_help("/repository https://example.com/a", None)
    );
    let Draft::Invalid(why) = commands::parse("/repository ", commands::Client::Web) else {
        panic!("/repository with no URL was taken");
    };
    insta::assert_snapshot!("command_error", render_help("/repository ", Some(&why)));
    assert_eq!(render_help("hello", None), render_help("//etc", None));
    assert!(matches!(
        commands::help("/nope ", commands::Client::Web),
        Some(Help::Error(_))
    ));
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
    harness.wait_idle(&id).await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "thought",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn renders_an_agent_s_markdown_and_shows_the_user_s_as_typed() {
    let dir = tempfile::tempdir().unwrap();
    let shutdown = start_server(dir.path(), false);
    let mut harness = Harness::connect(dir.path()).await;

    let id = harness.client.create_session("markdown", "default");
    harness.client.open(&id);
    harness.flush().await;
    harness
        .pump_until(|r| r.loaded(&DocId::Session(id.clone())).then_some(()))
        .await;
    // The echo provider replies with the same text, so the reply shows how an agent's Markdown is rendered.
    harness.client.post(
        &id,
        "# Plan\n\n- **bold** and `code`\n- [docs](https://example.com) [bad](javascript:alert(1))\n\n```\nfn main() {}\n```\n\n<b>raw</b> ![cat](https://example.com/cat.png)",
    );
    harness.flush().await;
    harness
        .pump_until(|r| (reply(r, &id)?.1 == MessageStatus::Complete).then_some(()))
        .await;
    harness.wait_idle(&id).await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "markdown",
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
    harness.client.post(&id, "!call list_sessions");
    harness.flush().await;
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 4 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle(&id).await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "tool_call",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn hides_an_agent_s_reaction_calls() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    std::fs::write(agents.join("default.md"), "---\ntools: [react]\n---\n").unwrap();
    let shutdown = start_server_with_agents(dir.path(), false, Some(agents));
    let mut harness = Harness::connect(dir.path()).await;

    let id = harness.client.create_session("reacting", "default");
    harness.client.open(&id);
    harness.flush().await;
    harness
        .pump_until(|r| r.loaded(&DocId::Session(id.clone())).then_some(()))
        .await;
    harness.client.post(&id, r#"!call react {"emoji":"👍"}"#);
    harness.flush().await;
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 4 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle(&id).await;
    // The reply making the call shows as nothing but the reaction it added.
    let view_id = id.clone();
    insta::assert_snapshot!(
        "reaction_call",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn shows_a_message_sent_to_another_session() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    std::fs::write(
        agents.join("default.md"),
        "---\ntools: [send_message]\n---\n",
    )
    .unwrap();
    let shutdown = start_server_with_agents(dir.path(), false, Some(agents));
    let mut harness = Harness::connect(dir.path()).await;

    let id = harness.client.create_session("lead", "default");
    let worker = harness.client.create_session("worker", "default");
    harness.client.open(&id);
    harness.flush().await;
    harness
        .pump_until(|r| r.loaded(&DocId::Session(id.clone())).then_some(()))
        .await;
    harness.client.post(
        &id,
        &format!(
            r#"!call send_message {{"session": "{worker}", "text": "build it, then test it"}}"#
        ),
    );
    harness.flush().await;
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 4 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle(&id).await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "message_sent",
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
    let elsewhere = SessionId::from_bytes([9; 8]);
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
    // Having failed to reach the server, it counts down to its next try, which can be brought forward.
    client.reconnect.set(Reconnect::Waiting { seconds: 4 });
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

/// Starts a session on the client and waits for its reply.
async fn replied_session(harness: &mut Harness, title: &str, text: &str) -> SessionId {
    let id = harness.client.create_session(title, "default");
    harness.flush().await;
    let doc = DocId::Session(id.clone());
    harness.pump_until(|r| r.loaded(&doc).then_some(())).await;
    harness.client.post(&id, text);
    harness.flush().await;
    harness
        .pump_until(|r| (reply(r, &id)? == (text.into(), MessageStatus::Complete)).then_some(()))
        .await;
    id
}

fn titles(client: &Client) -> Vec<String> {
    client
        .index()
        .sessions
        .into_iter()
        .map(|entry| entry.title)
        .collect()
}

#[tokio::test(start_paused = true)]
async fn keeps_each_server_s_copies_apart() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let shutdown_first = start_server(first.path(), false);
    let shutdown_second = start_server(second.path(), false);
    let storage = MemoryStorage::default();

    let (owner, client) = new_client(Some(storage.clone()));
    let mut harness = Harness::attach(first.path(), owner, client).await;
    let id = replied_session(&mut harness, "first's", "hello first").await;
    harness.client.close(&id);
    let Harness { owner, client, .. } = harness;
    // Posted while disconnected, for the first server.
    client.open(&id);
    client.post(&id, "unsent");
    client.close(&id);

    // The page comes to reach another server at the same address, such as the first's state wiped.
    let mut harness = Harness::attach(second.path(), owner, client).await;
    assert!(titles(&harness.client).is_empty());
    let other = replied_session(&mut harness, "second's", "hello second").await;
    harness.client.close(&other);
    drop(harness);

    // A later visit, offline, shows the copies of the server it last reached.
    let (owner, client) = new_client(Some(storage.clone()));
    assert_eq!(titles(&client), ["second's"]);

    // Reaching the first again brings its copies back, the message posted for it included.
    let mut harness = Harness::attach(first.path(), owner, client).await;
    assert_eq!(titles(&harness.client), ["first's"]);
    harness.client.open(&id);
    harness.flush().await;
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
            let unsent = session.messages.iter().find(|m| m.text == "unsent")?;
            unsent.metadata.received
        })
        .await;
    shutdown_first.cancel();
    shutdown_second.cancel();
}

#[tokio::test(start_paused = true)]
async fn makes_room_by_dropping_other_servers_copies() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let shutdown_first = start_server(first.path(), false);
    let shutdown_second = start_server(second.path(), false);
    let storage = MemoryStorage::default();

    let (owner, client) = new_client(Some(storage.clone()));
    let mut harness = Harness::attach(first.path(), owner, client).await;
    let id = replied_session(&mut harness, "first's", "hello first").await;
    harness.client.close(&id);
    drop(harness);
    let first_bytes: usize = storage.values.borrow().values().map(Vec::len).sum();

    // Only room for about one server's copies.
    let storage = MemoryStorage {
        capacity: Some(first_bytes * 3 / 2),
        ..storage
    };
    let (owner, client) = new_client(Some(storage.clone()));
    let mut harness = Harness::attach(second.path(), owner, client).await;
    let other = replied_session(&mut harness, "second's", "hello second").await;
    harness.client.close(&other);
    drop(harness);

    let (_owner, client) = new_client(Some(storage.clone()));
    assert_eq!(titles(&client), ["second's"]);
    let servers = String::from_utf8(storage.get("servers").unwrap()).unwrap();
    let servers: Vec<&str> = servers.lines().collect();
    assert_eq!(servers.len(), 1, "the first server's copies were dropped");
    for key in storage.keys() {
        assert!(
            key == "servers" || key.starts_with(servers[0]),
            "{key} is left"
        );
    }
    shutdown_first.cancel();
    shutdown_second.cancel();
}

#[tokio::test]
async fn reloads_once_for_a_server_it_cant_talk_to() {
    let reloads = Rc::new(RefCell::new(0));
    let (owner, client) = new_client_reloading(Some(MemoryStorage::default()), {
        let reloads = reloads.clone();
        move |_| {
            *reloads.borrow_mut() += 1;
            // The page reloads the first time, and the bundle it brings is still out of date.
            *reloads.borrow() == 1
        }
    });
    let newer = Hello {
        protocol: fools_bar_protocol::wire::PROTOCOL_VERSION + 1,
        ..Hello::new(ServerId::from_bytes([1; 16]), None)
    };
    client.update(Replica::reset);
    client.receive(ServerMessage::Hello(newer.clone()));
    assert!(client.update(Replica::take_outgoing).is_empty());
    assert_eq!(client.incompatible.get_untracked(), None);

    client.update(Replica::reset);
    client.receive(ServerMessage::Hello(newer));
    assert!(client.update(Replica::take_outgoing).is_empty());
    assert_eq!(*reloads.borrow(), 2);
    insta::assert_snapshot!(
        "incompatible",
        render(&owner, || view! { <App/> }.into_any())
    );
}

#[tokio::test]
async fn reloads_for_a_newer_web_ui_unless_that_would_lose_text() {
    let reloads = Rc::new(RefCell::new(Vec::new()));
    let declines = Rc::new(RefCell::new(false));
    let asked = Rc::new(RefCell::new(0));
    let (owner, client) = new_client_with(Some(MemoryStorage::default()), |sources| {
        sources.web_version = Some("old".to_owned());
        sources.reload_for_web = Box::new({
            let reloads = reloads.clone();
            let declines = declines.clone();
            move |version| {
                reloads.borrow_mut().push(version.to_owned());
                !*declines.borrow()
            }
        });
        sources.reload_now = Box::new({
            let asked = asked.clone();
            move || *asked.borrow_mut() += 1
        });
    });
    let hello = |web: Option<&str>| {
        ServerMessage::Hello(Hello::new(
            ServerId::from_bytes([1; 16]),
            web.map(str::to_owned),
        ))
    };

    // The same version, or a server that serves none, leaves the page be.
    for web in [Some("old"), None] {
        client.update(Replica::reset);
        client.receive(hello(web));
    }
    assert!(reloads.borrow().is_empty());

    // A newer one reloads the page, which carries on talking to the server until it does.
    client.update(Replica::reset);
    client.receive(hello(Some("new")));
    assert_eq!(*reloads.borrow(), ["new"]);
    assert!(client.connected.get_untracked());
    assert!(!client.outdated.get_untracked());

    // When the page won't reload, such as with text typed but not sent, the user is told and can reload themselves.
    *declines.borrow_mut() = true;
    client.update(Replica::reset);
    client.receive(hello(Some("new")));
    assert!(client.outdated.get_untracked());
    insta::assert_snapshot!("outdated", render(&owner, || view! { <App/> }.into_any()));
    client.reload_now();
    assert_eq!(*asked.borrow(), 1);
}

#[tokio::test(start_paused = true)]
async fn gives_copies_from_before_servers_had_ids_to_the_first_server_reached() {
    let dir = tempfile::tempdir().unwrap();
    let shutdown = start_server(dir.path(), false);
    let storage = MemoryStorage::default();

    let (owner, client) = new_client(Some(storage.clone()));
    let mut harness = Harness::attach(dir.path(), owner, client).await;
    let id = replied_session(&mut harness, "before ids", "hello").await;
    harness.client.close(&id);
    drop(harness);
    // Stored as a page did before servers had ids, under the documents' names alone.
    storage.remove("servers");
    for key in storage.keys() {
        let (_, name) = key.split_once(':').unwrap();
        let saved = storage.get(&key).unwrap();
        storage.remove(&key);
        storage.set(name, &saved);
    }
    // Posted on a later visit while offline.
    let (owner, client) = new_client(Some(storage.clone()));
    client.open(&id);
    client.post(&id, "posted offline");
    client.close(&id);
    drop((owner, client));
    let stored: usize = storage.values.borrow().values().map(Vec::len).sum();
    assert!(storage.keys().iter().all(|k| !k.contains(':')));

    // With barely room for them once, so they only fit if they're never stored twice over.
    let storage = MemoryStorage {
        capacity: Some(stored + stored / 4),
        ..storage
    };
    let (owner, client) = new_client(Some(storage.clone()));
    let mut harness = Harness::attach(dir.path(), owner, client).await;
    let servers = String::from_utf8(storage.get("servers").unwrap()).unwrap();
    let server = servers.trim().to_owned();
    for key in storage.keys() {
        assert!(
            key == "servers" || key.starts_with(&format!("{server}:")),
            "{key} left behind"
        );
    }
    assert_eq!(titles(&harness.client), ["before ids"]);
    harness.client.open(&id);
    harness.flush().await;
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
            let posted = session
                .messages
                .iter()
                .find(|m| m.text == "posted offline")?;
            posted.metadata.received
        })
        .await;
    shutdown.cancel();
}

/// Runs a real command, so on the real clock: the sandbox's timeout would pass at once on a paused one.
#[tokio::test]
async fn shows_a_shell_command_with_its_output() {
    // The echo provider's timings are measured, and vary from run to run on the real clock.
    let mut settings = insta::Settings::clone_current();
    settings.add_filter(r"\d+\.\d+ (s|tok/s|tokens/s)", "[$1]");
    let _settings = settings.bind_to_scope();
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    std::fs::write(agents.join("default.md"), "---\ntools: [shell]\n---\n").unwrap();
    let shutdown = start_server_with_agents(dir.path(), false, Some(agents));
    let mut harness = Harness::connect(dir.path()).await;

    let id = harness.client.create_session("shell", "default");
    harness.client.open(&id);
    harness.flush().await;
    harness
        .pump_until(|r| r.loaded(&DocId::Session(id.clone())).then_some(()))
        .await;
    harness.client.post(
        &id,
        r#"!call shell {"command": "printf 'one\\ntwo\\n'\nexit 1"}"#,
    );
    harness.flush().await;
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 4 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle(&id).await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "shell",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn lists_created_sessions_under_their_creators() {
    let dir = tempfile::tempdir().unwrap();
    let shutdown = start_server(dir.path(), false);
    let mut harness = Harness::connect(dir.path()).await;

    // Links are written by the server, as create_session will, and by later features of kinds this build doesn't know.
    let ids: Vec<SessionId> = (1..=4).map(|n| SessionId::from_bytes([n; 8])).collect();
    harness.client.update(|r| {
        r.change(&DocId::Index, |tx| {
            for (id, title) in ids.iter().zip(["lead", "elsewhere", "helper", "fork"]) {
                schema::add_session(tx, id, title, 0);
            }
            let link = |kind, session: &SessionId| Link {
                kind,
                session: session.clone(),
                agent: None,
                other_agent: Some("default".to_owned()),
            };
            schema::add_link(tx, &ids[2], &link(LinkKind::CreatedBy, &ids[0]));
            // A creator that isn't listed is shown beside the session it created instead.
            let gone = SessionId::from_bytes([9; 8]);
            schema::add_link(tx, &ids[1], &link(LinkKind::CreatedBy, &gone));
            let forked = LinkKind::Other("forked-from".to_owned());
            schema::add_link(tx, &ids[3], &link(forked, &ids[2]));
        })
    });
    insta::assert_snapshot!(
        "created_sessions",
        harness.render(|| view! { <App/> }.into_any())
    );
    let view_id = ids[2].clone();
    insta::assert_snapshot!(
        "created_session",
        harness.render(move || {
            view! { <SessionView id=view_id on_open=Callback::new(|_| ())/> }.into_any()
        })
    );

    // The call that made it, as the server writes it, links to it from its result.
    let lead = DocId::Session(ids[0].clone());
    harness.client.open(&ids[0]);
    harness.flush().await;
    harness.pump_until(|r| r.loaded(&lead).then_some(())).await;
    let agent = Author::default_agent();
    harness.client.update(|r| {
        r.change(&lead, |tx| {
            schema::push_message(tx, "r1", &agent, "", MessageStatus::Complete, 0);
            schema::push_call(tx, "r1", "c1", "create_session");
            schema::append_call_arguments(tx, "r1", r#"{"title": "helper", "message": "help"}"#);
            schema::push_result(tx, "t1", &agent, "c1", "create_session", 0);
            let details = serde_json::json!({ "id": ids[2].as_str(), "title": "helper" });
            schema::set_result(tx, "t1", &details, false);
            schema::set_message_status(tx, "t1", MessageStatus::Complete);
        })
    });
    let view_id = ids[0].clone();
    insta::assert_snapshot!(
        "creating_session",
        harness.render(move || {
            view! { <SessionView id=view_id on_open=Callback::new(|_| ())/> }.into_any()
        })
    );
    harness.flush().await;
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn folds_archived_sessions_away_and_shows_deleted_ones_gone() {
    let dir = tempfile::tempdir().unwrap();
    let shutdown = start_server(dir.path(), false);
    let mut harness = Harness::connect(dir.path()).await;

    let ids: Vec<SessionId> = (1..=4).map(|n| SessionId::from_bytes([n; 8])).collect();
    harness.client.update(|r| {
        r.change(&DocId::Index, |tx| {
            for (id, title) in ids.iter().zip(["kept", "lead", "helper", "gone"]) {
                schema::add_session(tx, id, title, 0);
            }
            let created_by = Link {
                kind: LinkKind::CreatedBy,
                session: ids[1].clone(),
                agent: None,
                other_agent: Some("default".to_owned()),
            };
            schema::add_link(tx, &ids[2], &created_by);
        })
    });
    // Archived with the session it created, from the lead's details, and the last deleted for good.
    harness.client.set_archived(&ids[1..3], true);
    harness.client.delete(&ids[3..]);
    harness.client.rename(&ids[0], "kept, renamed");
    harness.flush().await;
    insta::assert_snapshot!(
        "archived_sessions",
        harness.render(|| view! { <App/> }.into_any())
    );

    // Its menu offers to bring it back, alone or with the session created from it, and deleting asks to be confirmed.
    let lead = ids[1].clone();
    insta::assert_snapshot!(
        "session_menu",
        harness.render(move || {
            let client = expect_context::<Client>();
            let index = Memo::new(move |_| client.index());
            let open = RwSignal::new(true);
            let renaming = RwSignal::new(None);
            view! { <SessionMenu id=lead index open renaming/> }.into_any()
        })
    );

    let lead = ids[1].clone();
    harness.client.open(&lead);
    harness.flush().await;
    let doc = DocId::Session(lead.clone());
    harness.pump_until(|r| r.loaded(&doc).then_some(())).await;
    insta::assert_snapshot!(
        "archived_session",
        harness.render(move || view! { <SessionView id=lead/> }.into_any())
    );
    // Writing in it brings it back.
    harness.client.post(&ids[1], "still needed");
    assert_eq!(harness.client.index().get(&ids[1]).unwrap().archived, None);

    let gone = ids[3].clone();
    insta::assert_snapshot!(
        "deleted_session",
        harness.render(move || view! { <SessionView id=gone/> }.into_any())
    );
    harness.flush().await;
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn deletes_a_session_with_its_command() {
    let dir = tempfile::tempdir().unwrap();
    let shutdown = start_server(dir.path(), false);
    let mut harness = Harness::connect(dir.path()).await;
    let id = harness.client.create_session("doomed", "default");
    harness.flush().await;

    let Draft::Command(delete) = commands::parse("/delete", commands::Client::Web) else {
        panic!("/delete is a command");
    };
    assert_eq!(
        delete.confirm(),
        Some("send again to delete this session for good")
    );
    harness.client.run(&id, &delete);
    harness.flush().await;
    let doc = DocId::Session(id.clone());
    harness.pump_until(|r| r.is_gone(&doc).then_some(())).await;
    assert!(harness.client.deleted(&id));
    assert!(harness.client.index().sessions.is_empty());
    shutdown.cancel();
}

/// Waits until `id` has a request waiting on the user, returning it.
async fn wait_asked(harness: &mut Harness, id: &SessionId) -> grants::Request {
    harness
        .pump_until(|r| {
            let grants = Grants::read(r.doc(&DocId::Grants)?).ok()?;
            let request = grants.waiting_in(id).first().cloned().cloned()?;
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            // The reply making the call is finished before the call asks, but its document can arrive after the grants'.
            let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
            let reply = session.messages.get(1)?;
            (index.get(id)?.status == SessionStatus::Waiting
                && reply.status == MessageStatus::Complete)
                .then_some(request)
        })
        .await
}

#[tokio::test(start_paused = true)]
async fn asks_before_a_fetch_and_lists_what_was_granted() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    std::fs::write(agents.join("default.md"), "---\ntools: [fetch]\n---\n").unwrap();
    let shutdown = start_server_with_agents(dir.path(), false, Some(agents));
    let mut harness = Harness::connect(dir.path()).await;

    // A grant to widen, which the card offers since the host asked about is under it.
    harness.client.edit_grants(|tx, now| {
        grants::put_grant(
            tx,
            &Scope::Template("default".into()),
            &Resource::host("example.com"),
            grants::FETCH,
            Effect::Allow,
            now,
        );
    });
    let id = harness.client.create_session("fetcher", "default");
    harness.client.open(&id);
    harness.flush().await;
    harness
        .pump_until(|r| r.loaded(&DocId::Session(id.clone())).then_some(()))
        .await;
    harness.client.post(
        &id,
        r#"!call fetch {"url": "https://docs.example.com/guide"}"#,
    );
    harness.flush().await;
    let request = wait_asked(&mut harness, &id).await;
    let view_id = id.clone();
    insta::assert_snapshot!(
        "asking",
        harness.render(move || view! { <SessionView id=view_id/> }.into_any())
    );
    insta::assert_snapshot!(
        "requests",
        harness.render(|| view! { <RequestsView/> }.into_any())
    );
    let sidebar = harness.render(|| view! { <App/> }.into_any());
    assert!(
        sidebar.contains("<span class=\"count\">1</span>"),
        "{sidebar}"
    );
    assert!(sidebar.contains("Waiting for you"), "{sidebar}");

    // Denied everywhere, the call fails, and offers to ask in this session instead.
    harness.client.edit_grants(move |tx, now| {
        grants::answer_all(
            tx,
            &[request],
            &Choice::New(Resource::Domain {
                host: "example.com".into(),
                subdomains: true,
            }),
            Effect::Deny,
            Reach::Global,
            now,
        );
    });
    harness.flush().await;
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&DocId::Session(id.clone()))?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 4 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle(&id).await;
    let view_id = id.clone();
    let refused = harness.render(move || view! { <SessionView id=view_id/> }.into_any());
    assert!(refused.contains("Ask me in this session"), "{refused}");
    assert!(!refused.contains("class=\"request\""), "{refused}");
    insta::assert_snapshot!(
        "grants",
        harness.render(|| view! { <GrantsView/> }.into_any())
    );

    let override_id = id.clone();
    harness.client.edit_grants(move |tx, now| {
        let resource = Resource::Domain {
            host: "example.com".into(),
            subdomains: true,
        };
        grants::put_grant(
            tx,
            &Scope::Session(override_id),
            &resource,
            grants::FETCH,
            Effect::Ask,
            now,
        );
    });
    let view_id = id.clone();
    let asked_again = harness.render(move || view! { <SessionView id=view_id/> }.into_any());
    assert!(
        !asked_again.contains("Ask me in this session"),
        "{asked_again}"
    );
    let view_id = id.clone();
    insta::assert_snapshot!(
        "session_grants",
        harness.render(move || view! { <SessionGrantsView id=view_id/> }.into_any())
    );

    // A denial of the session's own isn't offered to be asked about again, since it's the user's answer in this session.
    let deny_id = id.clone();
    harness.client.edit_grants(move |tx, now| {
        let resource = Resource::Domain {
            host: "example.com".into(),
            subdomains: true,
        };
        grants::put_grant(
            tx,
            &Scope::Session(deny_id),
            &resource,
            grants::FETCH,
            Effect::Deny,
            now,
        );
    });
    let view_id = id.clone();
    let denied_here = harness.render(move || view! { <SessionView id=view_id/> }.into_any());
    assert!(
        !denied_here.contains("Ask me in this session"),
        "{denied_here}"
    );
    assert!(
        denied_here.contains("class=\"grants-summary\""),
        "{denied_here}"
    );
    let view_id = id.clone();
    insta::assert_snapshot!(
        "session_grants_denied",
        harness.render(move || view! { <SessionGrantsView id=view_id/> }.into_any())
    );
    shutdown.cancel();
}

/// Waits until the MCP servers document satisfies `f`.
async fn wait_mcp(harness: &mut Harness, mut f: impl FnMut(&Servers) -> bool) {
    harness
        .pump_until(|r| f(&Servers::read(r.doc(&DocId::Mcp)?).ok()?).then_some(()))
        .await;
}

#[tokio::test]
async fn lists_mcp_servers_and_asks_to_sign_in_for_a_waiting_reply() {
    // The fake servers listen on whichever port was free, and a link to sign in with carries values made afresh each time.
    let mut settings = insta::Settings::clone_current();
    settings.add_filter(r"127\.0\.0\.1:\d{3,}", "127.0.0.1:[port]");
    settings.add_filter(
        r#"http://127\.0\.0\.1:\[port\]/authorize\?[^"<\s]*"#,
        "[sign-in link]",
    );
    let _settings = settings.bind_to_scope();
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    std::fs::write(agents.join("default.md"), "---\ntools: [docs]\n---\n").unwrap();
    std::fs::write(agents.join("searcher.md"), "---\ntools: [search]\n---\n").unwrap();
    let docs = FakeMcp::start(Requires::OAuth {
        cimd: false,
        dcr: true,
    })
    .await;
    let search = FakeMcp::start(Requires::None).await;
    let mcp = McpConfig {
        public_url: Some("https://fools-bar.test".into()),
        servers: vec![
            McpServer {
                name: "docs".into(),
                url: docs.url.clone(),
                auth: McpAuth::OAuth(McpOAuth::default()),
            },
            McpServer {
                name: "search".into(),
                url: search.url.clone(),
                auth: McpAuth::None,
            },
        ],
    };
    let shutdown = start_server_with_mcp(dir.path(), false, Some(agents), mcp);
    let mut harness = Harness::connect(dir.path()).await;
    wait_mcp(&mut harness, |s| s.servers.len() == 2).await;
    let page = harness.render(|| view! { <McpView/> }.into_any());
    assert!(
        page.contains("Its tools haven't been listed yet."),
        "{page}"
    );

    // Listing a server's tools again shows them with what they say of themselves.
    harness.client.want_mcp("search", Action::Refresh);
    harness.flush().await;
    let page = harness.render(|| view! { <McpView/> }.into_any());
    assert!(page.contains("Listing…"), "{page}");
    wait_mcp(&mut harness, |s| {
        s.get("search").is_some_and(|d| d.listed.is_some())
    })
    .await;

    // A reply offering the server's tools waits for the user to sign in to it.
    let id = harness.client.create_session("reader", "default");
    harness.client.open(&id);
    harness.client.post(&id, "hello");
    harness.flush().await;
    wait_mcp(&mut harness, |s| {
        s.get("docs")
            .is_some_and(|d| !d.waiting.is_empty() && d.sign_in.is_some())
    })
    .await;

    // A call to a server's tool asks the user first, alongside the wait to sign in.
    let searcher = harness.client.create_session("searcher", "searcher");
    harness.client.open(&searcher);
    harness
        .client
        .post(&searcher, r#"!call search__echo {"text": "hi"}"#);
    harness.flush().await;
    wait_asked(&mut harness, &searcher).await;
    insta::assert_snapshot!(
        "mcp_sign_in_requests",
        harness.render(|| view! { <RequestsView/> }.into_any())
    );
    let view_id = id.clone();
    let session = harness.render(move || view! { <SessionView id=view_id/> }.into_any());
    assert!(session.contains("sign-in-request"), "{session}");
    insta::assert_snapshot!(
        "mcp_servers",
        harness.render(|| view! { <McpView/> }.into_any())
    );

    // Stopping the reply withdraws its wait.
    harness.client.stop(&id);
    harness.flush().await;
    wait_mcp(&mut harness, |s| s.needing_user().is_empty()).await;
    shutdown.cancel();
}
