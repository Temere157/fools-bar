//! The terminal client driven by keys against a real server, its screen checked against snapshots.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fools_bar_protocol::SessionId;
use fools_bar_protocol::connection::Connection;
use fools_bar_protocol::grants::{Grants, Scope};
use fools_bar_protocol::mcp::Servers;
use fools_bar_protocol::schema::{
    self, Author, Catalogue, Index, Instance, Link, LinkKind, MessageStatus, Session, SessionStatus,
};
use fools_bar_protocol::{DocId, Replica};
use fools_bar_server::{
    Clock, Config, ECHO_REASONING, Echo, FetchConfig, Listener, McpAuth, McpConfig, McpOAuth,
    McpServer, Providers, SandboxConfig,
};
use fools_bar_tui::{App, CLIENT, QUIT_WINDOW, Sources, socket_candidates};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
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
fn start_server(dir: &Path, reasons: bool) -> (PathBuf, CancellationToken) {
    start_server_with_agents(dir, reasons, None)
}

/// Starts a server as [`start_server`] does, reading agent templates from `agents`.
fn start_server_with_agents(
    dir: &Path,
    reasons: bool,
    agents: Option<PathBuf>,
) -> (PathBuf, CancellationToken) {
    start_server_with_mcp(dir, reasons, agents, Default::default())
}

/// Starts a server as [`start_server_with_agents`] does, calling tools from the MCP servers `mcp` configures.
fn start_server_with_mcp(
    dir: &Path,
    reasons: bool,
    agents: Option<PathBuf>,
    mcp: McpConfig,
) -> (PathBuf, CancellationToken) {
    // MCP servers' authorization servers are discovered as fetches are, and the fakes listen on loopback.
    let fetch = FetchConfig {
        private_addresses: !mcp.servers.is_empty(),
        ..FetchConfig::default()
    };
    let socket = dir.join("server.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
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
    (socket, shutdown)
}

fn app() -> App {
    let mut next = 0u8;
    App::new(Sources {
        session_id: Box::new(move || {
            next += 1;
            SessionId::from_bytes([next; 8])
        }),
        now_ms: Box::new(|| 1_700_000_000_000),
        time_zone: Some("Pacific/Auckland".to_owned()),
    })
}

struct Harness {
    app: App,
    connection: Connection,
}

impl Harness {
    async fn connect(socket: &Path) -> Self {
        let mut app = app();
        let connection = Connection::connect(socket, &mut app.replica).await.unwrap();
        app.set_connected(true);
        let mut harness = Self { app, connection };
        harness
            .pump_until(|r| {
                let catalogue = Catalogue::read(r.doc(&DocId::Agents)?).ok()?;
                (r.loaded(&DocId::Index) && !catalogue.agents.is_empty()).then_some(())
            })
            .await;
        harness
    }

    async fn keys(&mut self, keys: &str) {
        for c in keys.chars() {
            self.key(KeyCode::Char(c)).await;
        }
    }

    async fn key(&mut self, code: KeyCode) {
        self.app.key(KeyEvent::new(code, KeyModifiers::NONE));
        self.connection.send(&mut self.app.replica).await.unwrap();
    }

    /// Waits until the server has finished working on every session, so whether one shows as running doesn't depend on timing.
    async fn wait_idle(&mut self) {
        self.pump_until(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            index
                .sessions
                .iter()
                .all(|e| e.status == SessionStatus::Idle)
                .then_some(())
        })
        .await;
    }

    async fn ctrl_c(&mut self) {
        self.app
            .key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        self.connection.send(&mut self.app.replica).await.unwrap();
    }

    async fn pump_until<T>(&mut self, mut f: impl FnMut(&Replica) -> Option<T>) -> T {
        loop {
            if let Some(found) = f(&self.app.replica) {
                return found;
            }
            let message =
                tokio::time::timeout(Duration::from_secs(600), self.connection.next_message())
                    .await
                    .expect("timed out waiting on the server")
                    .unwrap();
            self.app.receive(message).unwrap();
            self.connection.send(&mut self.app.replica).await.unwrap();
        }
    }

    /// Waits until the first session's reply reads `text`, with `status`.
    async fn reply_is(&mut self, text: &str, status: MessageStatus) {
        self.reasoned_reply_is(None, text, status).await;
    }

    /// Waits until the first session's reply reads `text`, with `status`, after reasoning `reasoning` if given.
    async fn reasoned_reply_is(
        &mut self,
        reasoning: Option<&str>,
        text: &str,
        status: MessageStatus,
    ) {
        let doc = DocId::Session(SessionId::from_bytes([1; 8]));
        self.pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let reply = session.messages.get(1)?;
            (reasoning.is_none_or(|r| reply.reasoning == r)
                && reply.text == text
                && reply.status == status)
                .then_some(())
        })
        .await;
    }

    fn screen(&self) -> TestBackend {
        self.screen_sized(50, 12)
    }

    /// The screen on a terminal of `width` by `height`, for what doesn't fit on the usual one.
    fn screen_sized(&self, width: u16, height: u16) -> TestBackend {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| self.app.draw(frame)).unwrap();
        terminal.backend().clone()
    }
}

#[tokio::test(start_paused = true)]
async fn starts_with_no_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), false);
    let harness = Harness::connect(&socket).await;
    insta::assert_snapshot!(harness.screen());
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn shows_a_reply_as_it_streams_in() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), false);
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.keys("greeting").await;
    insta::assert_snapshot!("new_session", harness.screen());
    harness.key(KeyCode::Enter).await;
    harness.keys("hello brave new world").await;
    harness.key(KeyCode::Enter).await;

    harness
        .reply_is("hello brave ", MessageStatus::Streaming)
        .await;
    insta::assert_snapshot!("streaming", harness.screen());

    harness
        .reply_is("hello brave new world", MessageStatus::Complete)
        .await;
    harness.wait_idle().await;
    insta::assert_snapshot!("complete", harness.screen());
    // The message records the client that sent it, and the server records seeing it.
    let sent = harness
        .pump_until(|r| {
            let id = Index::read(r.doc(&DocId::Index)?)
                .ok()?
                .sessions
                .first()?
                .id
                .clone();
            let session = Session::read(r.doc(&DocId::Session(id))?).ok()?;
            let metadata = session.messages.first()?.metadata.clone();
            metadata.received.map(|_| metadata)
        })
        .await;
    assert_eq!(sent.client.as_deref(), Some(CLIENT));
    assert_eq!(sent.user_agent, None);
    assert_eq!(sent.received, Some(1_700_000_000_000));

    harness.key(KeyCode::Esc).await;
    harness
        .pump_until(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (index.sessions.first()?.status == SessionStatus::Idle).then_some(())
        })
        .await;
    insta::assert_snapshot!("listed", harness.screen());
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn marks_sessions_streaming_and_with_new_messages() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), false);
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.keys("greeting").await;
    harness.key(KeyCode::Enter).await;
    harness.keys("hello brave new world").await;
    harness.key(KeyCode::Enter).await;
    harness
        .reply_is("hello brave ", MessageStatus::Streaming)
        .await;
    // Left while the reply streams, so it finishes unseen.
    harness.key(KeyCode::Esc).await;
    harness
        .pump_until(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (index.sessions.first()?.status == SessionStatus::Streaming).then_some(())
        })
        .await;
    insta::assert_snapshot!("listed_streaming", harness.screen());

    harness.wait_idle().await;
    insta::assert_snapshot!("listed_unseen", harness.screen());

    // Opening it sees the reply, which every client then shows as seen.
    harness.key(KeyCode::Enter).await;
    let seen = harness
        .pump_until(|r| {
            let entry = Index::read(r.doc(&DocId::Index)?)
                .ok()?
                .sessions
                .first()?
                .clone();
            (!entry.unseen()).then_some(entry.seen)
        })
        .await;
    assert_eq!(seen, 1);
    // Marked where the messages it hadn't seen start, until it's left.
    insta::assert_snapshot!("opened_unseen", harness.screen());
    harness.key(KeyCode::Esc).await;
    insta::assert_snapshot!("listed_seen", harness.screen());
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn stops_and_continues_a_session_with_commands() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), false);
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.keys("greeting").await;
    harness.key(KeyCode::Enter).await;
    harness.keys("hello brave new world").await;
    harness.key(KeyCode::Enter).await;
    harness
        .reply_is("hello brave ", MessageStatus::Streaming)
        .await;
    harness.keys("/stop").await;
    harness.key(KeyCode::Enter).await;
    harness
        .reply_is("hello brave ", MessageStatus::Complete)
        .await;
    harness
        .pump_until(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (index.sessions.first()?.status == SessionStatus::Idle).then_some(())
        })
        .await;
    insta::assert_snapshot!("stopped", harness.screen());

    // Continuing has the agent carry on, answering the notice it's handed in place of a message.
    harness.keys("/continue").await;
    harness.key(KeyCode::Enter).await;
    let doc = DocId::Session(SessionId::from_bytes([1; 8]));
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let reply = session.messages.get(4)?;
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (session.messages[3].continues
                && reply.status == MessageStatus::Complete
                && index.sessions.first()?.status == SessionStatus::Idle)
                .then_some(())
        })
        .await;
    insta::assert_snapshot!("continued", harness.screen());
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn reacts_to_messages_with_a_command() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), false);
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.keys("greeting").await;
    harness.key(KeyCode::Enter).await;
    harness.keys("hello").await;
    harness.key(KeyCode::Enter).await;
    harness.reply_is("hello", MessageStatus::Complete).await;
    harness.wait_idle().await;
    // A shortcode, then an emoji, then the first again, which takes it off.
    for draft in ["/react :+1:", "/react 🎉", "/react thumbsup"] {
        harness.keys(draft).await;
        harness.key(KeyCode::Enter).await;
    }
    harness.keys("/react :tada:").await;
    harness.key(KeyCode::Enter).await;
    harness.keys("/react 🚀").await;
    harness.key(KeyCode::Enter).await;
    let doc = DocId::Session(SessionId::from_bytes([1; 8]));
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let emoji: Vec<&str> = session.messages[1]
                .reactions
                .iter()
                .map(|r| r.emoji.as_str())
                .collect();
            (emoji == ["🚀"]).then_some(())
        })
        .await;
    harness.keys("/react 👀").await;
    harness.key(KeyCode::Enter).await;
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            (session.messages[1].reactions.len() == 2).then_some(())
        })
        .await;
    insta::assert_snapshot!("reactions", harness.screen());

    harness.keys("/react nope").await;
    harness.key(KeyCode::Enter).await;
    insta::assert_snapshot!("reaction_invalid", harness.screen());
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn ctrl_c_stops_a_running_session_and_quits_an_idle_one_when_pressed_twice() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), false);
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.keys("greeting").await;
    harness.key(KeyCode::Enter).await;
    harness.keys("hello brave new world").await;
    harness.key(KeyCode::Enter).await;
    harness
        .reply_is("hello brave ", MessageStatus::Streaming)
        .await;
    harness.ctrl_c().await;
    harness
        .reply_is("hello brave ", MessageStatus::Complete)
        .await;
    harness
        .pump_until(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (index.sessions.first()?.status == SessionStatus::Idle).then_some(())
        })
        .await;
    assert!(!harness.app.should_quit());

    // Once it's idle, a single press only says how to quit.
    harness.ctrl_c().await;
    assert!(!harness.app.should_quit());
    insta::assert_snapshot!("quit_armed", harness.screen());
    // A second press too long after is taken as a first.
    tokio::time::sleep(QUIT_WINDOW * 2).await;
    harness.app.expire_quit();
    assert_eq!(harness.app.quit_deadline(), None);
    harness.ctrl_c().await;
    assert!(!harness.app.should_quit());
    harness.ctrl_c().await;
    assert!(harness.app.should_quit());
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn quits_with_a_command() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), false);
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.key(KeyCode::Enter).await;
    harness.keys("/quit").await;
    harness.key(KeyCode::Enter).await;
    assert!(harness.app.should_quit());
    // Nothing is posted.
    let session = harness
        .app
        .replica
        .doc(&DocId::Session(SessionId::from_bytes([1; 8])));
    assert!(Session::read(session.unwrap()).unwrap().messages.is_empty());
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn labels_each_message_by_who_wrote_it() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), false);
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.keys("team").await;
    harness.key(KeyCode::Enter).await;
    harness.keys("hi").await;
    harness.key(KeyCode::Enter).await;
    harness.reply_is("hi", MessageStatus::Complete).await;

    // Others' messages are posted by the server, as it will for agents in other sessions and its own notices.
    let doc = DocId::Session(SessionId::from_bytes([1; 8]));
    let builds = SessionId::from_bytes([2; 8]);
    harness.app.replica.change(&DocId::Index, |tx| {
        schema::add_session(tx, &builds, "builds", 0)
    });
    harness.app.replica.change(&doc, |tx| {
        let notice = Author::System("scheduler".to_owned());
        schema::push_message(tx, "n", &notice, "a reminder", MessageStatus::Complete, 0);
        schema::set_recipient(tx, "n", &Author::Agent("other".to_owned()));
        // An agent in another session is named with that session's title.
        let reviewer = Author::in_session(&builds, "reviewer");
        schema::push_message(tx, "r", &reviewer, "done", MessageStatus::Complete, 0);
    });
    harness
        .connection
        .send(&mut harness.app.replica)
        .await
        .unwrap();
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 5 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle().await;
    insta::assert_snapshot!("authors", harness.screen());
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn adds_repositories_and_shows_how_they_stand() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), false);
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.keys("work").await;
    harness.key(KeyCode::Enter).await;
    for command in [
        "/repository https://github.com/a/fools-bar.git dev",
        "/repository https://github.com/b/fools-bar",
        "/repository ssh://example.invalid/c",
    ] {
        harness.keys(command).await;
        harness.key(KeyCode::Enter).await;
    }

    // What became of each is written by the server, once a command clones them in.
    let doc = DocId::Session(SessionId::from_bytes([1; 8]));
    harness.app.replica.change(&doc, |tx| {
        schema::set_repository_cloned(tx, "fools-bar", Ok("0123456789abcdef0123"));
        schema::set_repository_cloned(
            tx,
            "c",
            Err("only https:// and file:// repositories can be cloned"),
        );
    });
    harness
        .connection
        .send(&mut harness.app.replica)
        .await
        .unwrap();
    harness.pump_until(|r| r.loaded(&doc).then_some(())).await;
    let session = Session::read(harness.app.replica.doc(&doc).unwrap()).unwrap();
    assert!(
        session.messages.is_empty(),
        "a command was posted as a message"
    );
    let names: Vec<_> = session
        .repositories
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(names, ["c", "fools-bar", "fools-bar-2"]);
    insta::assert_snapshot!("repositories", harness.screen());
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn explains_commands_as_they_are_typed() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), false);
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.keys("work").await;
    harness.key(KeyCode::Enter).await;
    let doc = DocId::Session(SessionId::from_bytes([1; 8]));
    harness.pump_until(|r| r.loaded(&doc).then_some(())).await;
    harness.keys("/").await;
    insta::assert_snapshot!("command_names", harness.screen());

    harness.keys("rep").await;
    harness.key(KeyCode::Tab).await;
    harness.keys("https://example.com/a").await;
    insta::assert_snapshot!("command_usage", harness.screen());

    for _ in "https://example.com/a".chars() {
        harness.key(KeyCode::Backspace).await;
    }
    harness.key(KeyCode::Enter).await;
    insta::assert_snapshot!("command_error", harness.screen());

    // A command that can't be run is kept rather than posted, and `//` posts a message starting with `/`.
    for _ in "/repository ".chars() {
        harness.key(KeyCode::Backspace).await;
    }
    harness.keys("/nope x").await;
    harness.key(KeyCode::Enter).await;
    for _ in "/nope x".chars() {
        harness.key(KeyCode::Backspace).await;
    }
    harness.keys("//etc/hosts").await;
    harness.key(KeyCode::Enter).await;
    let session = harness
        .pump_until(|r| {
            Session::read(r.doc(&doc)?)
                .ok()
                .filter(|s| !s.messages.is_empty())
        })
        .await;
    assert_eq!(session.messages[0].text, "/etc/hosts");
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
    let (socket, shutdown) = start_server_with_agents(dir.path(), false, Some(agents));
    let mut harness = Harness::connect(&socket).await;
    harness
        .pump_until(|r| {
            let catalogue = Catalogue::read(r.doc(&DocId::Agents)?).ok()?;
            (catalogue.agents.len() == 2).then_some(())
        })
        .await;

    harness.keys("n").await;
    harness.keys("review").await;
    harness.key(KeyCode::Down).await;
    insta::assert_snapshot!("choosing_agent", harness.screen());
    harness.key(KeyCode::Enter).await;
    harness.keys("hi").await;
    harness.key(KeyCode::Enter).await;
    harness.reply_is("hi", MessageStatus::Complete).await;
    harness.wait_idle().await;
    insta::assert_snapshot!("chosen_agent", harness.screen());

    let doc = DocId::Session(SessionId::from_bytes([1; 8]));
    let session = Session::read(harness.app.replica.doc(&doc).unwrap()).unwrap();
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
async fn shows_a_reply_s_reasoning_folded_until_tab() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), true);
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.keys("greeting").await;
    harness.key(KeyCode::Enter).await;
    harness.keys("hello world").await;
    harness.key(KeyCode::Enter).await;

    harness
        .reasoned_reply_is(Some("They want "), "", MessageStatus::Streaming)
        .await;
    insta::assert_snapshot!("thinking", harness.screen());

    harness
        .reasoned_reply_is(Some(ECHO_REASONING), "hello ", MessageStatus::Streaming)
        .await;
    insta::assert_snapshot!("thought", harness.screen());

    harness.key(KeyCode::Tab).await;
    insta::assert_snapshot!("thought_unfolded", harness.screen());

    harness.key(KeyCode::Tab).await;
    harness
        .reply_is("hello world", MessageStatus::Complete)
        .await;
    harness.wait_idle().await;
    insta::assert_snapshot!("thought_complete", harness.screen());
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn hides_an_agent_s_reaction_calls() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    std::fs::write(agents.join("default.md"), "---\ntools: [react]\n---\n").unwrap();
    let (socket, shutdown) = start_server_with_agents(dir.path(), false, Some(agents));
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.keys("reacting").await;
    harness.key(KeyCode::Enter).await;
    harness.keys(r#"!call react {"emoji":"👍"}"#).await;
    harness.key(KeyCode::Enter).await;
    let doc = DocId::Session(SessionId::from_bytes([1; 8]));
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 4 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle().await;
    // The reply making the call shows as nothing but the reaction it added, even unfolded.
    harness.key(KeyCode::Tab).await;
    insta::assert_snapshot!("reaction_call", harness.screen_sized(80, 12));
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn shows_tool_calls_folded_until_tab() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    std::fs::write(
        agents.join("default.md"),
        "---\ntools: [list_sessions]\n---\n",
    )
    .unwrap();
    let (socket, shutdown) = start_server_with_agents(dir.path(), false, Some(agents));
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.keys("lister").await;
    harness.key(KeyCode::Enter).await;
    harness.keys("!call list_sessions").await;
    harness.key(KeyCode::Enter).await;
    let doc = DocId::Session(SessionId::from_bytes([1; 8]));
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 4 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle().await;
    insta::assert_snapshot!("tool_call", harness.screen());

    harness.key(KeyCode::Tab).await;
    insta::assert_snapshot!("tool_call_unfolded", harness.screen());
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn shows_messages_sent_to_other_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    std::fs::write(
        agents.join("default.md"),
        "---\ntools: [send_message]\n---\n",
    )
    .unwrap();
    let (socket, shutdown) = start_server_with_agents(dir.path(), false, Some(agents));
    let mut harness = Harness::connect(&socket).await;

    let worker = SessionId::from_bytes([2; 8]);
    harness.app.replica.change(&DocId::Index, |tx| {
        schema::add_session(tx, &worker, "worker", 0)
    });
    harness.keys("n").await;
    harness.keys("lead").await;
    harness.key(KeyCode::Enter).await;
    harness
        .keys(&format!(
            r#"!call send_message {{"session": "{worker}", "text": "build it, then test it"}}"#
        ))
        .await;
    harness.key(KeyCode::Enter).await;
    let doc = DocId::Session(SessionId::from_bytes([1; 8]));
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 4 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle().await;
    insta::assert_snapshot!("message_sent", harness.screen_sized(80, 20));

    harness.key(KeyCode::Tab).await;
    insta::assert_snapshot!("message_sent_unfolded", harness.screen_sized(80, 20));
    shutdown.cancel();
}

/// Runs a real command, so on the real clock: the sandbox's timeout would pass at once on a paused one.
#[tokio::test]
async fn shows_shell_commands_and_their_output() {
    // The echo provider's timings are measured, and vary from run to run on the real clock.
    let mut settings = insta::Settings::clone_current();
    settings.add_filter(r"\d+\.\d+ (s|tok/s)", "[$1]");
    let _settings = settings.bind_to_scope();
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    std::fs::write(agents.join("default.md"), "---\ntools: [shell]\n---\n").unwrap();
    let (socket, shutdown) = start_server_with_agents(dir.path(), false, Some(agents));
    let mut harness = Harness::connect(&socket).await;

    harness.keys("n").await;
    harness.keys("shell").await;
    harness.key(KeyCode::Enter).await;
    harness
        .keys(r#"!call shell {"command": "printf 'one\\ntwo\\n'\nexit 1"}"#)
        .await;
    harness.key(KeyCode::Enter).await;
    let doc = DocId::Session(SessionId::from_bytes([1; 8]));
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 4 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle().await;
    insta::assert_snapshot!("shell", harness.screen());

    harness.key(KeyCode::Tab).await;
    insta::assert_snapshot!("shell_unfolded", harness.screen_sized(50, 16));
    shutdown.cancel();
}

#[test]
fn shows_when_disconnected() {
    let app = app();
    let mut terminal = Terminal::new(TestBackend::new(50, 6)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    insta::assert_snapshot!(terminal.backend());
}

#[test]
fn looks_for_the_user_instance_before_the_system_one() {
    assert_eq!(
        socket_candidates("work", Some(Path::new("/run/user/1000"))),
        [
            PathBuf::from("/run/user/1000/fools-bar/work.sock"),
            PathBuf::from("/run/fools-bar/work.sock"),
        ]
    );
    assert_eq!(
        socket_candidates("default", None),
        [PathBuf::from("/run/fools-bar/default.sock")]
    );
}

#[tokio::test(start_paused = true)]
async fn starts_afresh_on_reaching_another_server() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let (first_socket, shutdown_first) = start_server(first.path(), false);
    let (second_socket, shutdown_second) = start_server(second.path(), false);
    let mut harness = Harness::connect(&first_socket).await;
    harness.keys("n").await;
    harness.keys("first's").await;
    harness.key(KeyCode::Enter).await;
    harness.keys("hi").await;
    harness.key(KeyCode::Enter).await;
    harness.reply_is("hi", MessageStatus::Complete).await;

    // A reconnect reaches another server's state, such as the first's wiped, which has none of its sessions.
    harness.connection = Connection::connect(&second_socket, &mut harness.app.replica)
        .await
        .unwrap();
    harness
        .pump_until(|r| {
            let catalogue = Catalogue::read(r.doc(&DocId::Agents)?).ok()?;
            (r.greeted() && r.loaded(&DocId::Index) && !catalogue.agents.is_empty()).then_some(())
        })
        .await;
    insta::assert_snapshot!(harness.screen());
    shutdown_first.cancel();
    shutdown_second.cancel();
}

#[tokio::test(start_paused = true)]
async fn lists_created_sessions_under_their_creators() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), false);
    let mut harness = Harness::connect(&socket).await;

    // Links are written by the server, as create_session will, and by later features of kinds this build doesn't know.
    let ids: Vec<SessionId> = (1..=4).map(|n| SessionId::from_bytes([n; 8])).collect();
    harness.app.replica.change(&DocId::Index, |tx| {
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
    });
    harness
        .connection
        .send(&mut harness.app.replica)
        .await
        .unwrap();
    insta::assert_snapshot!("created_sessions", harness.screen());

    harness.key(KeyCode::Down).await;
    harness.key(KeyCode::Enter).await;
    harness
        .pump_until(|r| r.loaded(&DocId::Session(ids[2].clone())).then_some(()))
        .await;
    insta::assert_snapshot!("created_session", harness.screen());
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn renames_archives_and_deletes_sessions_with_commands() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, shutdown) = start_server(dir.path(), false);
    let mut harness = Harness::connect(&socket).await;
    for title in ["first", "second"] {
        harness.keys("n").await;
        harness.keys(title).await;
        harness.key(KeyCode::Enter).await;
        harness.key(KeyCode::Esc).await;
    }
    harness.wait_idle().await;
    let index = Index::read(harness.app.replica.doc(&DocId::Index).unwrap()).unwrap();
    let top = index.tree()[0].entry.id.clone();
    let other = index.tree()[1].entry.id.clone();

    // Renamed and archived from inside it.
    harness.key(KeyCode::Up).await;
    harness.key(KeyCode::Enter).await;
    let doc = DocId::Session(top.clone());
    harness.pump_until(|r| r.loaded(&doc).then_some(())).await;
    harness.keys("/rename renamed").await;
    harness.key(KeyCode::Enter).await;
    harness.keys("/archive").await;
    harness.key(KeyCode::Enter).await;
    insta::assert_snapshot!("archived", harness.screen());
    harness.key(KeyCode::Esc).await;
    insta::assert_snapshot!("archived_hidden", harness.screen());
    harness.keys("a").await;
    insta::assert_snapshot!("archived_shown", harness.screen());
    let index = Index::read(harness.app.replica.doc(&DocId::Index).unwrap()).unwrap();
    let entry = index.get(&top).unwrap();
    assert_eq!(entry.title, "renamed");
    assert!(entry.archived.is_some());

    // Deleting asks to be sent again, and then leaves the session for the list.
    harness.key(KeyCode::Enter).await;
    let doc = DocId::Session(other.clone());
    harness.pump_until(|r| r.loaded(&doc).then_some(())).await;
    harness.keys("/delete").await;
    harness.key(KeyCode::Enter).await;
    insta::assert_snapshot!("delete_armed", harness.screen());
    harness.key(KeyCode::Enter).await;
    assert!(!harness.app.replica.is_open(&doc));
    insta::assert_snapshot!("deleted", harness.screen());
    let index = Index::read(harness.app.replica.doc(&DocId::Index).unwrap()).unwrap();
    assert!(index.is_deleted(&other));
    shutdown.cancel();
}

#[tokio::test(start_paused = true)]
async fn asks_before_a_fetch_and_lists_what_was_granted() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    std::fs::write(agents.join("default.md"), "---\ntools: [fetch]\n---\n").unwrap();
    let (socket, shutdown) = start_server_with_agents(dir.path(), false, Some(agents));
    let mut harness = Harness::connect(&socket).await;
    let id = SessionId::from_bytes([1; 8]);
    let waiting = |r: &Replica| {
        let index = Index::read(r.doc(&DocId::Index)?).ok()?;
        let grants = Grants::read(r.doc(&DocId::Grants)?).ok()?;
        // The reply making the call is finished before the call asks, but its document can arrive after the grants'.
        let session = Session::read(r.doc(&DocId::Session(SessionId::from_bytes([1; 8])))?).ok()?;
        (index.get(&SessionId::from_bytes([1; 8]))?.status == SessionStatus::Waiting
            && !grants.requests.is_empty()
            && session.messages.len() >= 3
            && session.messages[1].status == MessageStatus::Complete)
            .then_some(())
    };

    harness.keys("n").await;
    harness.keys("fetcher").await;
    harness.key(KeyCode::Enter).await;
    harness
        .keys(r#"!call fetch {"url": "https://docs.example.com/guide"}"#)
        .await;
    harness.key(KeyCode::Enter).await;
    harness.pump_until(waiting).await;
    insta::assert_snapshot!("asking", harness.screen_sized(100, 24));

    // Denied in the session, the call fails without being fetched.
    harness.keys("/deny 3").await;
    harness.key(KeyCode::Enter).await;
    let doc = DocId::Session(id.clone());
    harness
        .pump_until(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let last = session.messages.last()?;
            (session.messages.len() == 4 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    harness.wait_idle().await;
    harness.keys("/grants").await;
    harness.key(KeyCode::Enter).await;
    insta::assert_snapshot!("session_grants", harness.screen_sized(100, 12));

    // Asked again, the request is answered from the list of every request, everywhere.
    harness.key(KeyCode::Esc).await;
    harness
        .keys(r#"!call fetch {"url": "https://docs.example.org/"}"#)
        .await;
    harness.key(KeyCode::Enter).await;
    harness.pump_until(waiting).await;
    harness.key(KeyCode::Esc).await;
    harness.keys("r").await;
    harness.key(KeyCode::Right).await;
    harness.keys("ww").await;
    insta::assert_snapshot!("requests", harness.screen_sized(100, 16));
    harness.keys("n").await;
    harness
        .pump_until(|r| {
            let grants = Grants::read(r.doc(&DocId::Grants)?).ok()?;
            grants.requests.is_empty().then_some(())
        })
        .await;
    harness.wait_idle().await;
    harness.key(KeyCode::Esc).await;
    harness.keys("g").await;
    insta::assert_snapshot!("grants", harness.screen_sized(100, 8));
    harness.keys("x").await;
    let grants = Grants::read(harness.app.replica.doc(&DocId::Grants).unwrap()).unwrap();
    assert!(
        grants.grants.iter().all(|g| g.scope != Scope::Global),
        "{grants:?}"
    );
    shutdown.cancel();
}

/// Runs on the real clock, since the MCP servers are reached over the network, whose waits would pass at once on a paused one.
#[tokio::test]
async fn lists_mcp_servers_and_asks_to_sign_in_for_a_waiting_reply() {
    // The fake servers listen on whichever port was free, and a link to sign in with carries values made afresh each time, so screens showing one are wide enough for it to fit on a line.
    let mut settings = insta::Settings::clone_current();
    settings.add_filter(r"127\.0\.0\.1:\d{3,}", "127.0.0.1:[port]");
    settings.add_filter(
        r"http://127\.0\.0\.1:\[port\]/authorize\?\S*",
        "[sign-in link]",
    );
    settings.add_filter(r" {8,}│", " │");
    settings.add_filter(r"─{8,}", "────");
    settings.add_filter(r#" {8,}"$"#, "\"");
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
    let (socket, shutdown) = start_server_with_mcp(dir.path(), false, Some(agents), mcp);
    let mut harness = Harness::connect(&socket).await;
    let servers = |r: &Replica| Servers::read(r.doc(&DocId::Mcp)?).ok();
    harness
        .pump_until(|r| (servers(r)?.servers.len() == 2).then_some(()))
        .await;

    // Listing a server's tools again shows them with what they say of themselves.
    harness.keys("mj").await;
    harness.keys("l").await;
    harness
        .pump_until(|r| servers(r)?.get("search")?.listed.map(|_| ()))
        .await;

    // A reply offering docs' tools waits for the user to sign in to it.
    harness.key(KeyCode::Esc).await;
    harness.keys("n").await;
    harness.keys("reader").await;
    harness.key(KeyCode::Enter).await;
    harness.keys("hello").await;
    harness.key(KeyCode::Enter).await;
    harness
        .pump_until(|r| {
            let docs = servers(r)?.get("docs")?.clone();
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            let status = index.get(&SessionId::from_bytes([1; 8]))?.status;
            (!docs.waiting.is_empty() && docs.sign_in.is_some() && status == SessionStatus::Waiting)
                .then_some(())
        })
        .await;
    insta::assert_snapshot!("mcp_waiting", harness.screen_sized(400, 10));

    // A call to a server's tool asks the user first, listed below the wait to sign in.
    harness.key(KeyCode::Esc).await;
    harness.keys("n").await;
    harness.key(KeyCode::Down).await;
    harness.keys("searcher").await;
    harness.key(KeyCode::Enter).await;
    harness.keys(r#"!call search__echo {"text": "hi"}"#).await;
    harness.key(KeyCode::Enter).await;
    harness
        .pump_until(|r| {
            let grants = Grants::read(r.doc(&DocId::Grants)?).ok()?;
            (!grants.requests.is_empty()).then_some(())
        })
        .await;
    harness.key(KeyCode::Esc).await;
    harness.keys("r").await;
    insta::assert_snapshot!("mcp_requests", harness.screen_sized(400, 14));
    harness.key(KeyCode::Esc).await;
    harness.keys("m").await;
    insta::assert_snapshot!("mcp_servers", harness.screen_sized(400, 22));
    shutdown.cancel();
}
