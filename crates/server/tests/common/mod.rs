//! Running a server in-process and talking to it the way a client does.

#![allow(dead_code)]

pub mod llama;
pub mod mcp;

use std::path::{Path, PathBuf};
use std::time::Duration;

use fools_bar_protocol::connection::Connection;
use fools_bar_protocol::grants::{self, Effect, FETCH, Grants, Resource, Scope};
use fools_bar_protocol::mcp::Servers;
use fools_bar_protocol::schema::{
    self, Author, Catalogue, Index, Instance, MessageStatus, Role, Session,
};
use fools_bar_protocol::{DocId, Replica, SessionId};
use fools_bar_server::{
    Clock, Config, Echo, FetchConfig, Listener, McpConfig, Provider, Providers, SandboxConfig,
};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub struct FixedClock;

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        1_700_000_000_000
    }
}

/// A clock a millisecond further on each time it's read, from where [`FixedClock`] stands, for tests that need to tell what happened first.
#[derive(Default)]
pub struct TickingClock(std::sync::atomic::AtomicI64);

impl Clock for TickingClock {
    fn now_ms(&self) -> i64 {
        FixedClock.now_ms() + self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }
}

/// A clock that moves with tokio's, which tests pause and advance, from where [`FixedClock`] stands when it's made, for tests of what happens at a time of day.
///
/// A clone reads the same time, so a server started again can carry on from where the last stopped.
#[derive(Clone, Copy)]
pub struct TokioClock(tokio::time::Instant);

impl Default for TokioClock {
    fn default() -> Self {
        Self(tokio::time::Instant::now())
    }
}

impl Clock for TokioClock {
    fn now_ms(&self) -> i64 {
        FixedClock.now_ms() + self.0.elapsed().as_millis() as i64
    }
}

pub fn echo(continues: bool) -> Echo {
    Echo {
        delay: Duration::from_secs(1),
        word_delay: Duration::from_secs(1),
        continues,
        reasons: false,
    }
}

pub struct TestServer {
    pub socket: PathBuf,
    shutdown: CancellationToken,
    task: JoinHandle<anyhow::Result<()>>,
}

impl TestServer {
    /// Starts a server with just `provider`, its model named `test`, keeping its state in `dir` and listening on a socket there.
    pub fn start(dir: &Path, provider: impl Provider) -> Self {
        Self::with_providers(dir, Providers::single(provider, "test"))
    }

    pub fn with_providers(dir: &Path, providers: Providers) -> Self {
        Self::with_agents(dir, providers, None)
    }

    /// Starts a server as [`TestServer::with_providers`] does, reading agent templates from `agents`.
    pub fn with_agents(dir: &Path, providers: Providers, agents: Option<PathBuf>) -> Self {
        Self::with_sandbox(dir, providers, agents, SandboxConfig::from_env())
    }

    /// Starts a server as [`TestServer::with_agents`] does, making its sandboxes with `sandbox`.
    pub fn with_sandbox(
        dir: &Path,
        providers: Providers,
        agents: Option<PathBuf>,
        sandbox: Option<SandboxConfig>,
    ) -> Self {
        Self::launch(
            dir,
            Config {
                sandbox,
                ..config(dir, providers, agents)
            },
        )
    }

    /// Starts a server as [`TestServer::with_agents`] does, telling the time by `clock`.
    pub fn with_clock(
        dir: &Path,
        providers: Providers,
        agents: Option<PathBuf>,
        clock: impl Clock + 'static,
    ) -> Self {
        Self::launch(
            dir,
            Config {
                clock: Box::new(clock),
                ..config(dir, providers, agents)
            },
        )
    }

    /// Starts a server as [`TestServer::with_sandbox`] does, fetching as `fetch` says rather than letting fetches reach the tests' local servers.
    pub fn with_fetch(
        dir: &Path,
        providers: Providers,
        agents: Option<PathBuf>,
        fetch: FetchConfig,
    ) -> Self {
        Self::launch(
            dir,
            Config {
                fetch,
                ..config(dir, providers, agents)
            },
        )
    }

    /// Starts a server as [`TestServer::with_agents`] does, with the MCP servers `mcp` configures.
    pub fn with_mcp(
        dir: &Path,
        providers: Providers,
        agents: Option<PathBuf>,
        mcp: McpConfig,
    ) -> Self {
        Self::launch(
            dir,
            Config {
                mcp,
                ..config(dir, providers, agents)
            },
        )
    }

    /// Starts a server as [`TestServer::start`] does with the echo provider, serving the web UI's files from `web_root`.
    pub fn with_web_root(dir: &Path, web_root: PathBuf) -> Self {
        let providers = Providers::single(echo(true), "test");
        Self::launch(
            dir,
            Config {
                sandbox: None,
                web_root: Some(web_root),
                ..config(dir, providers, None)
            },
        )
    }

    /// Starts a server with `config`, listening on a socket in `dir`.
    fn launch(dir: &Path, config: Config) -> Self {
        let socket = dir.join("server.sock");
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(fools_bar_server::run(
            config,
            vec![Listener::Unix(listener)],
            shutdown.clone(),
        ));
        Self {
            socket,
            shutdown,
            task,
        }
    }

    /// Shuts the server down as SIGTERM does, waiting for it to finish.
    pub async fn stop(self) {
        self.shutdown.cancel();
        self.task.await.unwrap().unwrap();
    }
}

/// The configuration tests start a server with unless they say otherwise: state in `dir`, sandboxes as the environment allows, fetches reaching the tests' local servers, no MCP servers, and the fixed clock.
fn config(dir: &Path, providers: Providers, agents: Option<PathBuf>) -> Config {
    Config {
        state_dir: dir.join("state"),
        web_root: None,
        providers,
        agents_dir: agents,
        sandbox: SandboxConfig::from_env(),
        fetch: local_fetches(),
        mcp: McpConfig::default(),
        clock: Box::new(FixedClock),
    }
}

/// Fetching as configured by default, but reaching the loopback addresses the tests' websites listen on.
pub fn local_fetches() -> FetchConfig {
    FetchConfig {
        private_addresses: true,
        ..FetchConfig::default()
    }
}

pub struct Client {
    pub replica: Replica,
    connection: Connection,
}

impl Client {
    pub async fn connect(socket: &Path) -> Self {
        let mut replica = Replica::new();
        replica.open(DocId::Index);
        let connection = Connection::connect(socket, &mut replica).await.unwrap();
        let mut client = Self {
            replica,
            connection,
        };
        client
            .wait_for(|r| r.loaded(&DocId::Index).then_some(()))
            .await;
        client
    }

    /// Exchanges messages with the server until `f` returns something.
    pub async fn wait_for<T>(&mut self, mut f: impl FnMut(&Replica) -> Option<T>) -> T {
        loop {
            if let Some(found) = f(&self.replica) {
                return found;
            }
            let message =
                tokio::time::timeout(Duration::from_secs(600), self.connection.next_message())
                    .await
                    .expect("timed out waiting on the server")
                    .unwrap();
            self.replica.receive(message).unwrap();
            self.connection.send(&mut self.replica).await.unwrap();
        }
    }

    /// Connects again after losing the server, keeping the documents.
    pub async fn reconnect(&mut self, socket: &Path) {
        self.connection = Connection::connect(socket, &mut self.replica)
            .await
            .unwrap();
    }

    pub async fn flush(&mut self) {
        self.connection.send(&mut self.replica).await.unwrap();
    }

    pub async fn create_session(&mut self, n: u8, title: &str) -> SessionId {
        let id = SessionId::from_bytes([n; 8]);
        self.replica.open(DocId::Session(id.clone()));
        self.replica.change(&DocId::Index, |tx| {
            schema::add_session(tx, &id, title, FixedClock.now_ms())
        });
        self.flush().await;
        id
    }

    pub async fn open(&mut self, id: &SessionId) {
        let doc = DocId::Session(id.clone());
        self.replica.open(doc.clone());
        self.flush().await;
        self.wait_for(|r| r.loaded(&doc).then_some(())).await;
    }

    pub async fn post(&mut self, id: &SessionId, message_id: &str, text: &str) {
        self.post_all(id, &[(message_id, Author::User, None, text)])
            .await;
    }

    /// Posts a message of the user's as a client in the time zone `zone` does, recording the zone on it.
    pub async fn post_in_zone(&mut self, id: &SessionId, message_id: &str, text: &str, zone: &str) {
        self.replica.change(&DocId::Session(id.clone()), |tx| {
            schema::push_message(
                tx,
                message_id,
                &Author::User,
                text,
                MessageStatus::Complete,
                FixedClock.now_ms(),
            );
            schema::set_client(tx, message_id, "test", None, Some(zone));
        });
        self.flush().await;
    }

    /// Posts several messages in one change, each as `(id, author, recipient, text)`, as the server will for agents and its own notices.
    ///
    /// Posted together, the server can't start a reply between them.
    pub async fn post_all(
        &mut self,
        id: &SessionId,
        messages: &[(&str, Author, Option<Author>, &str)],
    ) {
        self.replica.change(&DocId::Session(id.clone()), |tx| {
            for (message_id, author, recipient, text) in messages {
                schema::push_message(
                    tx,
                    message_id,
                    author,
                    text,
                    MessageStatus::Complete,
                    FixedClock.now_ms(),
                );
                if let Some(recipient) = recipient {
                    schema::set_recipient(tx, message_id, recipient);
                }
            }
        });
        self.flush().await;
    }

    /// Stops the session, as a client does when the user presses its stop button.
    pub async fn stop(&mut self, id: &SessionId, message_id: &str) {
        self.replica.change(&DocId::Session(id.clone()), |tx| {
            schema::push_stop(tx, message_id, FixedClock.now_ms())
        });
        self.flush().await;
    }

    /// Asks the session to continue, as a client does when the user types `/continue`.
    pub async fn continue_session(&mut self, id: &SessionId, message_id: &str) {
        self.replica.change(&DocId::Session(id.clone()), |tx| {
            schema::push_continue(tx, message_id, FixedClock.now_ms())
        });
        self.flush().await;
    }

    /// Toggles the user's reaction `emoji` on the message `message`, as a client does when the user clicks it.
    pub async fn react(&mut self, id: &SessionId, message: &str, emoji: &str) {
        self.replica.change(&DocId::Session(id.clone()), |tx| {
            schema::toggle_reaction(tx, message, emoji, &Author::User, FixedClock.now_ms())
        });
        self.flush().await;
    }

    pub fn session(&self, id: &SessionId) -> Session {
        Session::read(self.replica.doc(&DocId::Session(id.clone())).unwrap()).unwrap()
    }

    /// Chooses a session's agents, as the client that creates it does.
    pub async fn set_agents(&mut self, id: &SessionId, agents: &[Instance]) {
        self.replica.change(&DocId::Session(id.clone()), |tx| {
            schema::set_agents(tx, agents)
        });
        self.flush().await;
    }

    /// Opens the catalogue of agents, waiting until it satisfies `f`.
    pub async fn wait_catalogue<T>(&mut self, mut f: impl FnMut(&Catalogue) -> Option<T>) -> T {
        if !self.replica.is_open(&DocId::Agents) {
            self.replica.open(DocId::Agents);
            self.flush().await;
        }
        self.wait_for(|r| f(&Catalogue::read(r.doc(&DocId::Agents)?).ok()?))
            .await
    }

    /// Adds a repository to a session, as a client does when the user types `/repository`.
    pub async fn add_repository(&mut self, id: &SessionId, url: &str, branch: Option<&str>) {
        self.replica.change(&DocId::Session(id.clone()), |tx| {
            schema::add_repository_at(tx, url, branch)
        });
        self.flush().await;
    }

    /// Opens the grants, waiting until they satisfy `f`.
    pub async fn wait_grants<T>(&mut self, mut f: impl FnMut(&Grants) -> Option<T>) -> T {
        if !self.replica.is_open(&DocId::Grants) {
            self.replica.open(DocId::Grants);
            self.flush().await;
        }
        self.wait_for(|r| f(&Grants::read(r.doc(&DocId::Grants)?).ok()?))
            .await
    }

    /// Writes a grant to fetch from `resource`, as a client does when the user makes one.
    pub async fn grant(&mut self, scope: Scope, resource: Resource, effect: Effect) {
        self.wait_grants(|_| Some(())).await;
        self.replica.change(&DocId::Grants, |tx| {
            grants::put_grant(tx, &scope, &resource, FETCH, effect, FixedClock.now_ms())
        });
        self.flush().await;
    }

    /// Edits the grants, as a client does when the user answers a request or changes a grant.
    pub async fn change_grants(
        &mut self,
        f: impl FnOnce(&mut automerge::transaction::Transaction<'_>),
    ) {
        self.wait_grants(|_| Some(())).await;
        self.replica.change(&DocId::Grants, f);
        self.flush().await;
    }

    /// Opens the MCP servers document, waiting until it satisfies `f`.
    pub async fn wait_mcp<T>(&mut self, mut f: impl FnMut(&Servers) -> Option<T>) -> T {
        if !self.replica.is_open(&DocId::Mcp) {
            self.replica.open(DocId::Mcp);
            self.flush().await;
        }
        self.wait_for(|r| f(&Servers::read(r.doc(&DocId::Mcp)?).ok()?))
            .await
    }

    /// Edits the MCP servers document, as a client does when the user asks for something done with a server.
    pub async fn change_mcp(
        &mut self,
        f: impl FnOnce(&mut automerge::transaction::Transaction<'_>),
    ) {
        self.wait_mcp(|_| Some(())).await;
        self.replica.change(&DocId::Mcp, f);
        self.flush().await;
    }

    pub fn index(&self) -> Index {
        Index::read(self.replica.doc(&DocId::Index).unwrap()).unwrap()
    }

    /// Exchanges messages with the server until `f` returns something for the session.
    pub async fn wait_session<T>(
        &mut self,
        id: &SessionId,
        mut f: impl FnMut(&Session) -> Option<T>,
    ) -> T {
        let doc = DocId::Session(id.clone());
        self.wait_for(|r| f(&Session::read(r.doc(&doc)?).ok()?))
            .await
    }

    /// Waits until the session's last message is a complete reply, and returns the session's messages as (role, status, text).
    pub async fn wait_idle(&mut self, id: &SessionId) -> Vec<(Role, MessageStatus, String)> {
        let doc = DocId::Session(id.clone());
        self.wait_for(|r| {
            let session = Session::read(r.doc(&doc)?).ok()?;
            let last = session.messages.last()?;
            (last.role == Role::Assistant && last.status == MessageStatus::Complete).then(|| {
                session
                    .messages
                    .iter()
                    .map(|m| (m.role, m.status, m.text.clone()))
                    .collect()
            })
        })
        .await
    }
}

/// Gets `path` from the server's HTTP on `socket`, returning the status and body.
pub async fn http_get(socket: &Path, path: &str) -> (u16, Vec<u8>) {
    let (status, _, body) = http_get_with(socket, path, &[]).await;
    (status, body)
}

/// Gets `path` as [`http_get`] does, sending `headers` too and also returning the response's headers, with their names in lower case.
pub async fn http_get_with(
    socket: &Path,
    path: &str,
    headers: &[(&str, &str)],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
    let extra: String = headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{extra}\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let end = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a response has headers");
    let head = String::from_utf8_lossy(&response[..end]);
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    assert!(
        !headers
            .iter()
            .any(|(name, value)| name == "transfer-encoding" && value.contains("chunked")),
        "the body is chunked: {head}"
    );
    (status, headers, response[end + 4..].to_vec())
}
