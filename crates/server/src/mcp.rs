//! Tools from remote MCP servers, called by the server on agents' behalf through [rmcp], and signing in to the servers that use OAuth.
//!
//! Each server configured keeps one connection, made when it's first needed and made again after it fails.
//! What the server knows of each, such as whether it's signed in and the tools it last listed, is kept in the [MCP document](fools_bar_protocol::mcp) for clients to show, and the user's requests to sign in or out or list the tools again are read from it.
//!
//! A server using OAuth keeps its tokens in a file of its own in the server's state, which no document holds.
//! Signing in makes a link for the user to follow, and the authorization server sends their browser back to [`CALLBACK_PATH`], which finishes it.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use fools_bar_protocol::DocId;
use fools_bar_protocol::SessionId;
use fools_bar_protocol::grants::{CALL, Resource};
use fools_bar_protocol::mcp::{self as doc, Action, Auth, Servers, Waiting};
use fools_bar_protocol::schema::Author;
use fools_bar_tools::details::{McpCall, McpContent};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientConfig, ContentBlock, Implementation,
    ProtocolVersion, ResourceContents,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RunningService, ServiceError};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::auth::{
    AuthClient, AuthError, AuthorizationManager, AuthorizationRequest, AuthorizationSession,
    CredentialStore, OAuthClientConfig, StoredCredentials,
};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransportConfig, StreamableHttpError,
};
use rmcp::transport::worker::WorkerQuitReason;
use rmcp::{ClientHandler, RoleClient};
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::Config;
use crate::store::Store;

/// Where the authorization server sends the user's browser back to once they've signed in, under the address the configuration gives the server.
pub const CALLBACK_PATH: &str = "/api/mcp/callback";

/// The call a reply waiting to be signed in to is recorded under, as it has no call of its own.
pub const REPLY: &str = "reply";

/// How long listing a server's tools, or connecting to it, can take before it's given up on for a reply.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a link to sign in with is offered before a new one is made, as authorization servers expire the attempt.
const SIGN_IN_FOR: Duration = Duration::from_secs(15 * 60);

/// How long signing in can take to start, discovering the authorization server and registering with it.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a call can take before it's given up on.
const CALL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The most text of a result kept in its details, in bytes, beyond which it's cut.
const RESULT_LIMIT: usize = 256 * 1024;

/// The longest name any API takes for a tool.
const NAME_LIMIT: usize = 64;

/// The MCP servers the server is configured with.
#[derive(Clone, Debug, Default)]
pub struct McpConfig {
    /// The address the user's browser reaches the server at, which the redirect back from signing in is made from.
    pub public_url: Option<String>,
    pub servers: Vec<ServerConfig>,
}

#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// The name its tools are offered under, `name__tool`.
    pub name: String,
    pub url: String,
    pub auth: AuthConfig,
}

#[derive(Clone, Debug)]
pub enum AuthConfig {
    None,
    /// Headers sent with every request, such as `Authorization`, by name and value.
    Headers(Vec<(String, String)>),
    OAuth(OAuthConfig),
}

/// How the client registers with a server's authorization server: a client registered by hand if `client_id` is given, else a metadata document at `metadata_url` if the server supports them, else registering itself.
#[derive(Clone, Debug, Default)]
pub struct OAuthConfig {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub metadata_url: Option<String>,
    /// The scopes to ask for, or those the server suggests if empty.
    pub scopes: Vec<String>,
}

impl AuthConfig {
    fn kind(&self) -> Auth {
        match self {
            AuthConfig::None => Auth::None,
            AuthConfig::Headers(_) => Auth::Headers,
            AuthConfig::OAuth(_) => Auth::OAuth,
        }
    }
}

/// Whether `name` can name a server: it's used in its tools' names, where `__` separates it from the tool's, so it can't hold `__`, and it can't be a built-in tool's, which a template could then mean either way.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!(
            "{name:?} can only have letters, digits, `-` and `_`"
        ));
    }
    if name.contains("__") || name.starts_with('_') || name.ends_with('_') {
        return Err(format!(
            "{name:?} can't have `__` in it, or start or end with `_`, as its tools' names are `{name}__<tool>`"
        ));
    }
    if name.len() > 32 {
        return Err(format!(
            "{name:?} is longer than 32 characters, leaving too little of its tools' names"
        ));
    }
    if crate::tools::get(name).is_some() {
        return Err(format!("{name:?} is a built-in tool's name"));
    }
    Ok(())
}

/// A tool a server listed, as an agent is offered it.
#[derive(Clone, Debug, PartialEq)]
pub struct McpTool {
    pub server: String,
    /// The name it's offered under, `server__tool`, changed to fit what every API takes.
    pub name: String,
    /// The name the server gave it, which it's called by.
    pub original: String,
    pub description: String,
    /// A JSON Schema for its arguments.
    pub parameters: Json,
    /// What its annotations say of it.
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent_hint: bool,
}

impl McpTool {
    /// Whether a call cut off by a crash can be run again: the server says it only reads, or that calling it twice does no more than once.
    pub fn idempotent(&self) -> bool {
        self.read_only || self.idempotent_hint
    }
}

/// Why a server's tools can't be had or called.
#[derive(Debug)]
pub enum Trouble {
    /// It uses OAuth and needs the user to sign in.
    SignIn,
    Failed(String),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Trouble::SignIn => f.write_str("it needs signing in to"),
            Trouble::Failed(e) => f.write_str(e),
        }
    }
}

/// The client's identity, as servers are told it.
#[derive(Clone)]
struct Client;

impl ClientHandler for Client {
    fn get_info(&self) -> ClientConfig {
        let mut info = ClientConfig::default();
        info.client_info = Implementation::new("fools-bar", env!("CARGO_PKG_VERSION"));
        info
    }
}

type Connection = RunningService<RoleClient, Client>;

/// Signing in to a server, under way.
struct SigningIn {
    session: AuthorizationSession,
    /// The state the link carries, which the redirect back brings with it.
    state: String,
    started: tokio::time::Instant,
}

/// One server, as the server keeps it while it runs.
struct Server {
    config: ServerConfig,
    connection: tokio::sync::Mutex<Option<Arc<Connection>>>,
    signing_in: tokio::sync::Mutex<Option<SigningIn>>,
    /// Held while signing in starts, so two replies needing it at once make one link rather than each replacing the other's.
    starting: tokio::sync::Mutex<()>,
    /// How many times it's been signed in to since the server started, which calls waiting on it watch for.
    sign_ins: std::sync::atomic::AtomicU64,
    /// What clients are shown of it.
    shown: Mutex<doc::Server>,
}

/// The configured MCP servers.
pub struct Mcp {
    store: Arc<Store>,
    config: Arc<Config>,
    /// Where servers' tokens are kept.
    dir: PathBuf,
    redirect: Option<String>,
    /// Whether discovering an authorization server can reach private addresses.
    private_addresses: bool,
    servers: BTreeMap<String, Server>,
    /// Bumped whenever a server is signed in to or out of, which calls and replies waiting on one watch for.
    signed: watch::Sender<u64>,
}

impl Mcp {
    pub fn new(store: Arc<Store>, full: Arc<Config>) -> anyhow::Result<Self> {
        let dir = full.state_dir.join("mcp");
        let private_addresses = full.fetch.private_addresses;
        let config = &full.mcp;
        for server in &config.servers {
            check_name(&server.name)
                .map_err(|e| anyhow::anyhow!("MCP server {}: {e}", server.name))?;
        }
        let redirect = config
            .public_url
            .as_ref()
            .map(|url| format!("{}{CALLBACK_PATH}", url.trim_end_matches('/')));
        let servers = config
            .servers
            .iter()
            .map(|config| {
                let mut shown = doc::Server::new(&config.name, &config.url, config.auth.kind());
                shown.signed_in = matches!(config.auth, AuthConfig::OAuth(_))
                    && has_tokens(&token_file(&dir, &config.name));
                let server = Server {
                    config: config.clone(),
                    connection: tokio::sync::Mutex::new(None),
                    signing_in: tokio::sync::Mutex::new(None),
                    starting: tokio::sync::Mutex::new(()),
                    sign_ins: std::sync::atomic::AtomicU64::new(0),
                    shown: Mutex::new(shown),
                };
                (config.name.clone(), server)
            })
            .collect();
        let mcp = Self {
            store,
            config: full.clone(),
            dir,
            redirect,
            private_addresses,
            servers,
            signed: watch::Sender::new(0),
        };
        mcp.publish_all()?;
        Ok(mcp)
    }

    /// Whether a server is configured as `name`.
    pub fn has(&self, name: &str) -> bool {
        self.servers.contains_key(name)
    }

    fn server(&self, name: &str) -> Result<&Server, Trouble> {
        self.servers
            .get(name)
            .ok_or_else(|| Trouble::Failed(format!("there's no MCP server named {name}")))
    }

    /// Writes every server into the document as it stands, dropping any no longer configured, keeping the calls waiting on them and what the user asked for.
    fn publish_all(&self) -> anyhow::Result<()> {
        let entry = self.store.get(&DocId::Mcp)?;
        let shown: Vec<doc::Server> = self
            .servers
            .values()
            .map(|s| s.shown.lock().expect("not poisoned").clone())
            .collect();
        let names: Vec<&str> = self.servers.keys().map(String::as_str).collect();
        entry.change(|tx| {
            doc::retain_servers(tx, &names);
            for server in &shown {
                doc::put_server(tx, server);
            }
        })?;
        Ok(())
    }

    /// Changes what clients are shown of `server` with `f`, writing it if anything changed.
    ///
    /// The write is made while the change is held, so two changes reach the document in the order they were made.
    fn show(&self, server: &Server, f: impl FnOnce(&mut doc::Server)) {
        let mut shown = server.shown.lock().expect("not poisoned");
        let before = shown.clone();
        f(&mut shown);
        if *shown == before {
            return;
        }
        let written = self
            .store
            .get(&DocId::Mcp)
            .and_then(|entry| entry.change(|tx| doc::put_server(tx, &shown)));
        if let Err(e) = written {
            tracing::warn!("couldn't record MCP server {}: {e:#}", server.config.name);
        }
    }

    /// The tools of the servers named in a template's list, in its order, each server's in the order it lists them: a server's name stands for every tool it has, and `server__tool` for just that one.
    ///
    /// Names that are built-in tools are skipped.
    /// The servers are listed at once, each given [`LIST_TIMEOUT`].
    /// A server that needs signing in is returned among the second list once a link to sign in with is on offer; one that can't be reached, or signed in to, is left out, with a warning.
    pub async fn tools_for(&self, names: &[String]) -> (Vec<McpTool>, Vec<String>) {
        let wanted: Vec<(&str, Option<&str>)> = names
            .iter()
            .filter_map(|name| match fools_bar_tools::details::mcp_name(name) {
                Some((server, _)) => Some((server, Some(name.as_str()))),
                None if self.has(name) => Some((name.as_str(), None)),
                None => None,
            })
            .collect();
        let mut servers: Vec<&str> = wanted.iter().map(|(server, _)| *server).collect();
        servers.sort_unstable();
        servers.dedup();
        let lists =
            futures::future::join_all(servers.iter().map(|server| self.tools_of(server))).await;
        let mut signing_in = Vec::new();
        let mut listed: HashMap<&str, Vec<McpTool>> = HashMap::new();
        for (server, list) in servers.iter().zip(lists) {
            match list {
                Ok(found) => {
                    listed.insert(server, found);
                }
                Err(Trouble::SignIn) => {
                    signing_in.push((*server).to_owned());
                }
                Err(Trouble::Failed(e)) => {
                    tracing::warn!("leaving out MCP server {server}'s tools: {e}");
                }
            }
        }
        let mut tools = Vec::new();
        for (server, name) in wanted {
            let found = listed.get(server).map_or(&[][..], Vec::as_slice);
            match name {
                None => tools.extend(found.iter().cloned()),
                Some(name) => tools.extend(found.iter().find(|t| t.name == name).cloned()),
            }
        }
        // A tool named both alone and with its server is offered once.
        let mut seen = std::collections::HashSet::new();
        tools.retain(|t: &McpTool| seen.insert(t.name.clone()));
        (tools, signing_in)
    }

    /// The tools `name` lists for a reply, or [`Trouble::SignIn`] only if it needs signing in and a link to sign in with is on offer.
    async fn tools_of(&self, name: &str) -> Result<Vec<McpTool>, Trouble> {
        let listed = tokio::time::timeout(LIST_TIMEOUT, self.list(name))
            .await
            .unwrap_or_else(|_| {
                Err(Trouble::Failed(
                    "listing its tools took too long".to_owned(),
                ))
            });
        match listed {
            Err(Trouble::SignIn) => {
                let server = self.server(name)?;
                match self.start_sign_in(server).await {
                    Ok(()) => Err(Trouble::SignIn),
                    Err(e) => {
                        let e = format!("couldn't start signing in: {e}");
                        self.show(server, |shown| shown.error = Some(e.clone()));
                        Err(Trouble::Failed(e))
                    }
                }
            }
            other => other,
        }
    }

    /// The tools `server` lists now, recording them for clients.
    async fn list(&self, name: &str) -> Result<Vec<McpTool>, Trouble> {
        let server = self.server(name)?;
        let connection = self.connect(server).await?;
        let result = connection.list_all_tools().await;
        let listed = match result {
            Ok(listed) => listed,
            Err(e) => return Err(self.failed(server, &e).await),
        };
        let tools = offered(name, &listed);
        let now = self.now_ms();
        self.show(server, |shown| {
            let tools: Vec<doc::Tool> = tools
                .iter()
                .map(|t| doc::Tool {
                    name: t.name.clone(),
                    original: t.original.clone(),
                    description: t.description.clone(),
                    read_only: t.read_only,
                    destructive: t.destructive,
                    idempotent: t.idempotent_hint,
                })
                .collect();
            if shown.tools != tools || shown.listed.is_none() {
                shown.tools = tools;
                shown.listed = Some(now);
            }
            shown.error = None;
        });
        Ok(tools)
    }

    /// The server's connection, made if it has none.
    async fn connect(&self, server: &Server) -> Result<Arc<Connection>, Trouble> {
        let mut connection = server.connection.lock().await;
        if let Some(connection) = connection.as_ref()
            && !connection.is_closed()
        {
            return Ok(connection.clone());
        }
        *connection = None;
        let made = tokio::time::timeout(LIST_TIMEOUT, self.make_connection(server))
            .await
            .unwrap_or_else(|_| Err(Trouble::Failed("connecting took too long".to_owned())));
        match made {
            Ok(made) => {
                let made = Arc::new(made);
                *connection = Some(made.clone());
                Ok(made)
            }
            Err(trouble) => {
                drop(connection);
                self.trouble(server, &trouble);
                Err(trouble)
            }
        }
    }

    async fn make_connection(&self, server: &Server) -> Result<Connection, Trouble> {
        let config = &server.config;
        let lifecycle = ClientLifecycleMode::Auto {
            preferred_versions: vec![ProtocolVersion::LATEST],
            legacy_version: None,
        };
        let transport = StreamableHttpClientTransportConfig::with_uri(config.url.as_str());
        let made = match &config.auth {
            AuthConfig::None => {
                let transport =
                    StreamableHttpClientTransport::with_client(http_client()?, transport);
                Client.serve_with_lifecycle(transport, lifecycle).await
            }
            AuthConfig::Headers(headers) => {
                let mut map = HashMap::new();
                for (name, value) in headers {
                    let name = http::HeaderName::from_bytes(name.as_bytes())
                        .map_err(|e| Trouble::Failed(format!("header {name:?}: {e}")))?;
                    let mut value = http::HeaderValue::from_str(value)
                        .map_err(|e| Trouble::Failed(format!("header {name}'s value: {e}")))?;
                    value.set_sensitive(true);
                    map.insert(name, value);
                }
                let transport = StreamableHttpClientTransport::with_client(
                    http_client()?,
                    transport.custom_headers(map),
                );
                Client.serve_with_lifecycle(transport, lifecycle).await
            }
            AuthConfig::OAuth(oauth) => {
                let Some(manager) = self.signed_in_manager(server, oauth).await? else {
                    return Err(Trouble::SignIn);
                };
                let transport = StreamableHttpClientTransport::with_client(
                    AuthClient::new(http_client()?, manager),
                    transport,
                );
                Client.serve_with_lifecycle(transport, lifecycle).await
            }
        };
        made.map_err(|e| self.classify(server, &e, "couldn't connect: "))
    }

    /// A manager for `server`'s authorization with the tokens it has, or `None` if it has none, or none the authorization server still takes.
    async fn signed_in_manager(
        &self,
        server: &Server,
        oauth: &OAuthConfig,
    ) -> Result<Option<AuthorizationManager>, Trouble> {
        let store = FileStore(token_file(&self.dir, &server.config.name));
        if !store.0.exists() {
            self.show(server, |shown| {
                shown.signed_in = false;
                shown.scopes.clear();
            });
            return Ok(None);
        }
        let mut manager = self.manager(&server.config).await?;
        manager.set_credential_store(store.clone());
        let restored = manager
            .initialize_from_store()
            .await
            .map_err(|e| Trouble::Failed(format!("couldn't read its tokens: {e}")))?;
        if !restored {
            self.show(server, |shown| {
                shown.signed_in = false;
                shown.scopes.clear();
            });
            return Ok(None);
        }
        // A client registered by hand keeps its secret in the configuration rather than with its tokens.
        if let (Some(id), Some(secret)) = (&oauth.client_id, &oauth.client_secret) {
            let redirect = self.redirect.clone().unwrap_or_default();
            let mut config = OAuthClientConfig::new(id.clone(), redirect);
            config = config.with_client_secret(secret.clone());
            if !oauth.scopes.is_empty() {
                config = config.with_scopes(oauth.scopes.clone());
            }
            manager
                .configure_client(config)
                .map_err(|e| Trouble::Failed(format!("couldn't configure its client: {e}")))?;
        }
        let scopes = store
            .load()
            .await
            .ok()
            .flatten()
            .map(|c| c.granted_scopes)
            .unwrap_or_default();
        self.show(server, |shown| {
            shown.signed_in = true;
            shown.scopes = scopes;
        });
        Ok(Some(manager))
    }

    /// A manager for the authorization of the server at `config`'s address, refusing private addresses for its authorization server unless the configuration allows them.
    async fn manager(&self, config: &ServerConfig) -> Result<AuthorizationManager, Trouble> {
        let made = if self.private_addresses {
            AuthorizationManager::new_allowing_private_addresses(config.url.as_str()).await
        } else {
            AuthorizationManager::new(config.url.as_str()).await
        };
        made.map_err(|e| Trouble::Failed(format!("couldn't set up its authorization: {e}")))
    }

    /// What `error` from `server` means: signing in, if the server wants it and uses OAuth, as no other way of authenticating can be fixed by the user signing in; otherwise a failure, described after `prefix`.
    fn classify(
        &self,
        server: &Server,
        error: &(dyn std::error::Error + 'static),
        prefix: &str,
    ) -> Trouble {
        match &server.config.auth {
            AuthConfig::OAuth(_) if needs_sign_in(error) => Trouble::SignIn,
            AuthConfig::None | AuthConfig::Headers(_) if needs_sign_in(error) => {
                Trouble::Failed(format!(
                    "{prefix}it refused the credentials the configuration gives: {}",
                    error_chain(error)
                ))
            }
            _ => Trouble::Failed(format!("{prefix}{}", error_chain(error))),
        }
    }

    /// Records why `server` failed, dropping its connection so the next use makes another, and returns what's wrong.
    async fn failed(&self, server: &Server, error: &ServiceError) -> Trouble {
        *server.connection.lock().await = None;
        let trouble = self.classify(server, error, "");
        self.trouble(server, &trouble);
        trouble
    }

    fn trouble(&self, server: &Server, trouble: &Trouble) {
        match trouble {
            Trouble::SignIn => self.show(server, |shown| {
                shown.signed_in = false;
                shown.scopes.clear();
            }),
            Trouble::Failed(e) => {
                let e = e.clone();
                self.show(server, |shown| shown.error = Some(e));
            }
        }
    }

    /// Calls `tool` with `arguments` for an agent of `template` in `session`, once the user lets it and once the server is signed in to, returning its details or why it failed.
    pub async fn call(
        &self,
        cx: &crate::tools::Context<'_>,
        tool: &McpTool,
        arguments: Json,
    ) -> Result<Json, String> {
        crate::grants::ensure_resource(cx, CALL, &Resource::tool(&tool.server, &tool.original))
            .await?;
        let server = self.server(&tool.server).map_err(|e| e.to_string())?;
        let arguments = match arguments {
            Json::Object(map) => map,
            Json::Null => serde_json::Map::new(),
            _ => return Err("the arguments must be an object".to_owned()),
        };
        loop {
            // Read before trying, so a sign-in finishing while the attempt fails isn't waited for again.
            let before = server.sign_ins.load(std::sync::atomic::Ordering::SeqCst);
            let connection = match self.connect(server).await {
                Ok(connection) => connection,
                Err(Trouble::SignIn) => {
                    self.wait_for_sign_in(cx, &tool.server, before).await?;
                    continue;
                }
                Err(Trouble::Failed(e)) => {
                    return Err(format!("couldn't reach MCP server {}: {e}", tool.server));
                }
            };
            let params =
                CallToolRequestParams::new(tool.original.clone()).with_arguments(arguments.clone());
            let Ok(response) =
                tokio::time::timeout(CALL_TIMEOUT, connection.call_tool_once(params)).await
            else {
                *server.connection.lock().await = None;
                return Err(format!(
                    "the call took longer than {} minutes",
                    CALL_TIMEOUT.as_secs() / 60
                ));
            };
            let result = match response {
                Ok(CallToolResponse::Complete(result)) => result,
                Ok(CallToolResponse::InputRequired(_)) => {
                    return Err(format!(
                        "{} asked for input from the user partway through the call, which fools-bar can't give it yet",
                        tool.server
                    ));
                }
                Ok(CallToolResponse::Task(_)) => {
                    return Err(format!(
                        "{} made the call a task to check on later, which fools-bar can't follow yet",
                        tool.server
                    ));
                }
                Ok(_) => {
                    return Err(format!(
                        "{} answered the call in a way fools-bar doesn't know",
                        tool.server
                    ));
                }
                Err(e) => match self.failed(server, &e).await {
                    Trouble::SignIn => {
                        self.wait_for_sign_in(cx, &tool.server, before).await?;
                        continue;
                    }
                    Trouble::Failed(e) => return Err(e),
                },
            };
            let details = McpCall {
                server: tool.server.clone(),
                tool: tool.original.clone(),
                content: limit_content(result.content.iter().map(content).collect()),
                structured: None,
            };
            let mut details = details;
            if let Some(json) = &result.structured_content {
                let size = json.to_string().len();
                if size <= RESULT_LIMIT {
                    details.structured = Some(json.clone());
                } else {
                    details.content.push(McpContent::Text {
                        text: format!("[structured content of {size} bytes left out]"),
                    });
                }
            }
            if result.is_error == Some(true) {
                let text = details.text();
                return Err(if text.trim().is_empty() {
                    "the tool failed without saying why".to_owned()
                } else {
                    text
                });
            }
            return Ok(serde_json::to_value(details).expect("details serialize"));
        }
    }

    /// Waits until `server` is signed in to more often than `before` times, showing that the call of `cx` is waiting on it and offering a link to sign in with, for as long as it waits.
    pub async fn wait_for_sign_in(
        &self,
        cx: &crate::tools::Context<'_>,
        name: &str,
        before: u64,
    ) -> Result<(), String> {
        let (session, call, agent, waiting) = (cx.session, cx.call, cx.agent, cx.waiting);
        let server = self.server(name).map_err(|e| e.to_string())?;
        let mut signed = self.signed.subscribe();
        signed.borrow_and_update();
        if server.sign_ins.load(std::sync::atomic::Ordering::SeqCst) > before {
            return Ok(());
        }
        tracing::info!("session {session}: call {call} is waiting to sign in to {name}");
        self.start_sign_in(server)
            .await
            .map_err(|e| format!("couldn't start signing in to {name}: {e}"))?;
        let record = Waiting {
            session: session.clone(),
            call: call.to_owned(),
            agent: agent.label().to_owned(),
            since: self.now_ms(),
        };
        let entry = self.store.get(&DocId::Mcp).map_err(|e| e.to_string())?;
        entry
            .change(|tx| doc::add_waiting(tx, name, &record))
            .map_err(|e| e.to_string())?;
        let _waiting = WaitingOn::start(waiting);
        let outcome = loop {
            if server.sign_ins.load(std::sync::atomic::Ordering::SeqCst) > before {
                break Ok(());
            }
            if signed.changed().await.is_err() {
                break Err("the server is shutting down".to_owned());
            }
        };
        let _ = entry.change(|tx| doc::remove_waiting(tx, Some(name), session, Some(call)));
        outcome
    }

    fn now_ms(&self) -> i64 {
        self.config.clock.now_ms()
    }

    /// A watch that changes whenever a server is signed in to or out of.
    pub fn signed(&self) -> watch::Receiver<u64> {
        self.signed.subscribe()
    }

    /// Records that a reply of `session` is waiting for `server` to be signed in to, with signing in under way since [`Mcp::tools_for`] found it needed.
    pub async fn reply_waiting(&self, session: &SessionId, agent: &Author, name: &str) {
        if !self.has(name) {
            return;
        }
        let record = Waiting {
            session: session.clone(),
            call: REPLY.to_owned(),
            agent: agent.label().to_owned(),
            since: self.now_ms(),
        };
        let written = self
            .store
            .get(&DocId::Mcp)
            .and_then(|entry| entry.change(|tx| doc::add_waiting(tx, name, &record)));
        if let Err(e) = written {
            tracing::warn!("couldn't record session {session} waiting on {name}: {e:#}");
        }
    }

    /// Makes a link to sign in to `server` with, unless one made recently is still on offer.
    async fn start_sign_in(&self, server: &Server) -> Result<(), String> {
        let AuthConfig::OAuth(oauth) = &server.config.auth else {
            return Err("it doesn't use OAuth".to_owned());
        };
        let Some(redirect) = &self.redirect else {
            return Err(
                "the configuration doesn't give the server's public_url, which the authorization server sends the browser back to"
                    .to_owned(),
            );
        };
        tokio::time::timeout(SIGN_IN_TIMEOUT, async {
            let _starting = server.starting.lock().await;
            if server
                .signing_in
                .lock()
                .await
                .as_ref()
                .is_some_and(|s| s.started.elapsed() < SIGN_IN_FOR)
            {
                return Ok(());
            }
            self.make_sign_in(server, oauth, redirect).await
        })
        .await
        .unwrap_or_else(|_| Err("its authorization server took too long to answer".to_owned()))
    }

    /// Discovers `server`'s authorization server, registers with it as `oauth` allows, and offers the link to sign in with.
    async fn make_sign_in(
        &self,
        server: &Server,
        oauth: &OAuthConfig,
        redirect: &str,
    ) -> Result<(), String> {
        let mut manager = self
            .manager(&server.config)
            .await
            .map_err(|e| e.to_string())?;
        let metadata = manager
            .resolve_metadata()
            .await
            .map_err(|e| format!("couldn't discover its authorization server: {e}"))?;
        manager.set_metadata(metadata.metadata);
        manager.set_credential_store(FileStore(token_file(&self.dir, &server.config.name)));
        let mut request =
            AuthorizationRequest::new(redirect.to_owned()).with_client_name("fools-bar");
        if !oauth.scopes.is_empty() {
            request = request.with_scopes(oauth.scopes.iter().cloned());
        }
        if let Some(id) = &oauth.client_id {
            request = request.with_preregistered_client(id.clone());
            if let Some(secret) = &oauth.client_secret {
                request = request.with_client_secret(secret.clone());
            }
        }
        if let Some(url) = &oauth.metadata_url {
            request = request.with_client_metadata_url(url.clone());
        }
        let session = AuthorizationSession::new(manager, request)
            .await
            .map_err(|(_, e)| e.to_string())?;
        let link = session.get_authorization_url().to_owned();
        let parsed = url::Url::parse(&link)
            .map_err(|e| format!("its authorization link isn't a URL: {e}"))?;
        // The link comes from the authorization server and is opened by the user's browser, so it must be a web page, such as no `javascript:` link is.
        let loopback = matches!(parsed.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
            || matches!(parsed.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback())
            || parsed.host_str() == Some("localhost");
        if !(parsed.scheme() == "https"
            || (parsed.scheme() == "http" && self.private_addresses && loopback))
        {
            return Err(format!(
                "its authorization link {link:?} isn't an https address"
            ));
        }
        let state = parsed
            .query_pairs()
            .find(|(k, _)| k == "state")
            .map(|(_, v)| v.into_owned())
            .ok_or("its authorization link has no state")?;
        let mut signing_in = server.signing_in.lock().await;
        *signing_in = Some(SigningIn {
            session,
            state,
            started: tokio::time::Instant::now(),
        });
        tracing::info!(
            "offering a link to sign in to MCP server {}",
            server.config.name
        );
        self.show(server, |shown| {
            shown.sign_in = Some(link);
            shown.error = None;
        });
        drop(signing_in);
        Ok(())
    }

    /// Finishes signing in with the redirect back from the authorization server, whose query is `query`, returning the server signed in to, or why it couldn't be.
    pub async fn finish_sign_in(self: &Arc<Self>, query: &str) -> Result<String, String> {
        let redirect = self
            .redirect
            .as_deref()
            .ok_or("the server has no public_url")?;
        let url = format!("{redirect}?{query}");
        let url = url.as_str();
        let parsed = url::Url::parse(url).map_err(|e| format!("not a URL: {e}"))?;
        let query: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
        if let Some(error) = query.get("error") {
            let description = query.get("error_description").map_or("", String::as_str);
            return Err(format!(
                "the authorization server refused: {error} {description}"
            ));
        }
        let state = query
            .get("state")
            .ok_or("there's no state in the redirect")?;
        for server in self.servers.values() {
            let mut signing_in = server.signing_in.lock().await;
            if signing_in.as_ref().is_none_or(|s| &s.state != state) {
                continue;
            }
            let session = signing_in.take().expect("just checked");
            drop(signing_in);
            let name = server.config.name.clone();
            if let Err(e) = session.session.handle_callback_url(url).await {
                self.show(server, |shown| {
                    shown.sign_in = None;
                    shown.error = Some(format!("couldn't sign in: {e}"));
                });
                return Err(format!("couldn't sign in to {name}: {e}"));
            }
            tracing::info!("signed in to MCP server {name}");
            *server.connection.lock().await = None;
            self.show(server, |shown| {
                shown.sign_in = None;
                shown.error = None;
                shown.signed_in = true;
            });
            server
                .sign_ins
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.signed.send_modify(|n| *n += 1);
            // Lists its tools, which also records its scopes, without keeping the browser waiting.
            let mcp = self.clone();
            let listing = name.clone();
            tokio::spawn(async move {
                match tokio::time::timeout(LIST_TIMEOUT, mcp.list(&listing)).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => tracing::warn!(
                        "couldn't list MCP server {listing}'s tools after signing in: {e}"
                    ),
                    Err(_) => tracing::warn!(
                        "listing MCP server {listing}'s tools after signing in took too long"
                    ),
                }
            });
            return Ok(name);
        }
        Err("there's no sign-in under way that this redirect finishes; start again".to_owned())
    }

    /// Forgets `server`'s tokens, and its registration if the client registered itself.
    async fn sign_out(&self, server: &Server) {
        *server.connection.lock().await = None;
        *server.signing_in.lock().await = None;
        let file = token_file(&self.dir, &server.config.name);
        if let Err(e) = std::fs::remove_file(&file)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("couldn't remove {}: {e}", file.display());
        }
        tracing::info!("signed out of MCP server {}", server.config.name);
        self.show(server, |shown| {
            shown.signed_in = false;
            shown.scopes.clear();
            shown.sign_in = None;
        });
        self.signed.send_modify(|n| *n += 1);
    }

    /// Acts on what the user asks for in the document, until `shutdown`.
    pub async fn serve(self: Arc<Self>, shutdown: CancellationToken) {
        let entry = match self.store.get(&DocId::Mcp) {
            Ok(entry) => entry,
            Err(e) => {
                tracing::error!("couldn't open the MCP document: {e:#}");
                return;
            }
        };
        let mut changed = entry.subscribe();
        loop {
            changed.borrow_and_update();
            let servers = entry.read(Servers::read).unwrap_or_default();
            for shown in &servers.servers {
                if !self.has(&shown.name) {
                    continue;
                }
                for action in Action::ALL {
                    let Some(asked) = shown.wanted(action) else {
                        continue;
                    };
                    if let Err(e) =
                        entry.change(|tx| doc::mark_done(tx, &shown.name, action, asked))
                    {
                        tracing::warn!("couldn't record acting on {}: {e:#}", shown.name);
                    }
                    let mcp = self.clone();
                    let name = shown.name.clone();
                    tokio::spawn(async move { mcp.act(&name, action).await });
                }
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                result = changed.changed() => if result.is_err() { return },
            }
        }
    }

    /// Does what the user asked for on the server `name`, each action in a task of its own so one server that's slow to answer holds up no other.
    async fn act(&self, name: &str, action: Action) {
        let Ok(server) = self.server(name) else {
            return;
        };
        match action {
            Action::SignIn => {
                if let Err(e) = self.start_sign_in(server).await {
                    self.show(server, |shown| {
                        shown.error = Some(format!("couldn't start signing in: {e}"));
                    });
                }
            }
            Action::SignOut => self.sign_out(server).await,
            Action::Refresh => {
                *server.connection.lock().await = None;
                match tokio::time::timeout(LIST_TIMEOUT, self.list(name)).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => tracing::warn!("couldn't list MCP server {name}'s tools: {e}"),
                    Err(_) => self.show(server, |shown| {
                        shown.error = Some("listing its tools took too long".to_owned());
                    }),
                }
            }
        }
    }
}

/// Tells the session its call is waiting on the user until it's dropped.
struct WaitingOn<'a>(&'a watch::Sender<bool>);

impl<'a> WaitingOn<'a> {
    fn start(sender: &'a watch::Sender<bool>) -> Self {
        sender.send_replace(true);
        Self(sender)
    }
}

impl Drop for WaitingOn<'_> {
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}

fn http_client() -> Result<reqwest::Client, Trouble> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        // A redirect would carry the configuration's headers to wherever it points.
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("fools-bar/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| Trouble::Failed(format!("couldn't make an HTTP client: {e}")))
}

/// The tools `server` listed as agents are offered them, named to fit what every API takes, and apart from one another.
fn offered(server: &str, listed: &[rmcp::model::Tool]) -> Vec<McpTool> {
    let mut tools: Vec<McpTool> = listed
        .iter()
        .map(|tool| {
            let annotations = tool.annotations.as_ref();
            McpTool {
                server: server.to_owned(),
                name: tool_name(server, &tool.name, false),
                original: tool.name.to_string(),
                description: tool
                    .description
                    .as_deref()
                    .map(str::to_owned)
                    .or_else(|| tool.title.clone())
                    .unwrap_or_default(),
                parameters: Json::Object((*tool.input_schema).clone()),
                read_only: annotations.and_then(|a| a.read_only_hint) == Some(true),
                destructive: annotations.and_then(|a| a.destructive_hint) == Some(true),
                idempotent_hint: annotations.and_then(|a| a.idempotent_hint) == Some(true),
            }
        })
        .collect();
    // Two tools whose names were changed to the same one are told apart by hashes of their own names.
    let mut counts: HashMap<String, usize> = HashMap::new();
    for tool in &tools {
        *counts.entry(tool.name.clone()).or_default() += 1;
    }
    for tool in &mut tools {
        if counts[&tool.name] > 1 {
            tool.name = tool_name(server, &tool.original, true);
        }
    }
    tools
}

/// `server__tool`, with characters no API takes made `_`, and cut to fit with a hash of `tool` on its end if it's too long, or if `hashed` asks for one.
pub fn tool_name(server: &str, tool: &str, hashed: bool) -> String {
    let clean: String = tool
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = format!("{server}__{clean}");
    if name.len() <= NAME_LIMIT && !hashed {
        return name;
    }
    let hash = Sha256::digest(tool.as_bytes());
    let hash: String = hash[..4].iter().map(|b| format!("{b:02x}")).collect();
    let keep = NAME_LIMIT - hash.len() - 1;
    let cut = &name[..name.len().min(keep)];
    format!("{cut}_{hash}")
}

/// A block of a result, as its details keep it.
fn content(block: &ContentBlock) -> McpContent {
    match block {
        ContentBlock::Text(text) => McpContent::Text {
            text: text.text.clone(),
        },
        ContentBlock::Image(image) => McpContent::Image {
            mime_type: image.mime_type.clone(),
            bytes: decoded_size(&image.data),
        },
        ContentBlock::Audio(audio) => McpContent::Audio {
            mime_type: audio.mime_type.clone(),
            bytes: decoded_size(&audio.data),
        },
        ContentBlock::ResourceLink(link) => McpContent::ResourceLink {
            uri: link.uri.clone(),
            name: link.name.clone(),
        },
        ContentBlock::Resource(embedded) => match &embedded.resource {
            ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                ..
            } => McpContent::Resource {
                uri: uri.clone(),
                mime_type: mime_type.clone(),
                text: Some(text.clone()),
            },
            ResourceContents::BlobResourceContents { uri, mime_type, .. } => McpContent::Resource {
                uri: uri.clone(),
                mime_type: mime_type.clone(),
                text: None,
            },
            _ => McpContent::Other,
        },
        #[allow(unreachable_patterns)]
        _ => McpContent::Other,
    }
}

/// `blocks` with their text cut to [`RESULT_LIMIT`] in all, so a large result doesn't swell the session's document.
fn limit_content(mut blocks: Vec<McpContent>) -> Vec<McpContent> {
    let mut left = RESULT_LIMIT;
    for block in &mut blocks {
        let text = match block {
            McpContent::Text { text } => text,
            McpContent::Resource {
                text: Some(text), ..
            } => text,
            _ => continue,
        };
        if text.len() > left {
            let mut cut = left;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            let dropped = text.len() - cut;
            text.truncate(cut);
            text.push_str(&format!("\n[cut: {dropped} more bytes]"));
        }
        left -= text.len().min(left);
    }
    blocks
}

/// Whether the tokens file at `path` holds tokens, rather than only a registration.
fn has_tokens(path: &Path) -> bool {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<StoredCredentials>(&bytes).ok())
        .is_some_and(|c| c.token_response.is_some())
}

/// How many bytes base64 `data` decodes to.
fn decoded_size(data: &str) -> u64 {
    let padding = data.bytes().rev().take_while(|&b| b == b'=').count();
    (data.len() / 4 * 3).saturating_sub(padding) as u64
}

/// What `error` came from, after itself: its sources, and the errors rmcp wraps in fields it doesn't give as sources.
fn causes<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> impl Iterator<Item = &'a (dyn std::error::Error + 'static)> {
    std::iter::successors(Some(error), |error| {
        if let Some(rmcp::service::ClientInitializeError::TransportError { error, .. }) =
            error.downcast_ref()
        {
            return Some(error as &(dyn std::error::Error + 'static));
        }
        if let Some(WorkerQuitReason::Fatal { error, .. }) =
            error.downcast_ref::<WorkerQuitReason<StreamableHttpError<reqwest::Error>>>()
        {
            return Some(error as &(dyn std::error::Error + 'static));
        }
        error.source()
    })
}

/// Whether `error`, or anything it came from, is the server asking to be signed in to.
fn needs_sign_in(error: &(dyn std::error::Error + 'static)) -> bool {
    causes(error).any(|error| {
        matches!(
            error.downcast_ref::<StreamableHttpError<reqwest::Error>>(),
            Some(StreamableHttpError::AuthRequired(_))
        ) || matches!(
            error.downcast_ref::<AuthError>(),
            Some(AuthError::AuthorizationRequired | AuthError::TokenRefreshRejected(_))
        )
    })
}

/// `error` and what it came from, as one line.
fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = String::new();
    for error in causes(error) {
        let more = error.to_string();
        if !text.contains(&more) {
            if !text.is_empty() {
                text.push_str(": ");
            }
            text.push_str(&more);
        }
    }
    text
}

/// Where `server`'s tokens are kept.
fn token_file(dir: &Path, server: &str) -> PathBuf {
    dir.join(format!("{server}.json"))
}

/// A server's tokens, kept in a file only the server's user can read.
#[derive(Clone)]
struct FileStore(PathBuf);

#[async_trait]
impl CredentialStore for FileStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        match tokio::fs::read(&self.0).await {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| AuthError::CredentialStoreError(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(AuthError::CredentialStoreError(e.to_string())),
        }
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let bytes = serde_json::to_vec(&credentials)
            .map_err(|e| AuthError::CredentialStoreError(e.to_string()))?;
        let path = self.0.clone();
        tokio::task::spawn_blocking(move || write_private(&path, &bytes))
            .await
            .map_err(|e| AuthError::CredentialStoreError(e.to_string()))?
            .map_err(|e| AuthError::CredentialStoreError(e.to_string()))
    }

    async fn clear(&self) -> Result<(), AuthError> {
        match tokio::fs::remove_file(&self.0).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(AuthError::CredentialStoreError(e.to_string())),
        }
    }
}

/// Writes `bytes` to `path` whole, readable only by the server's user, replacing what was there only once it's all written.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let partial = path.with_extension(format!("{}.{n}.partial", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&partial)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&partial, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_tools_as_every_api_takes() {
        assert_eq!(
            tool_name("linear", "create_issue", false),
            "linear__create_issue"
        );
        assert_eq!(tool_name("gh", "repos.get", false), "gh__repos_get");
        let long = "x".repeat(80);
        let name = tool_name("gh", &long, false);
        assert_eq!(name.len(), 64);
        assert!(name.starts_with("gh__xxx"));
        assert_ne!(name, tool_name("gh", &"x".repeat(81), false));
    }

    #[test]
    fn tells_apart_tools_named_alike() {
        let tool = |name: &str| {
            rmcp::model::Tool::new(name.to_owned(), "", Arc::new(serde_json::Map::new()))
        };
        let tools = offered("gh", &[tool("a.b"), tool("a_b"), tool("c")]);
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_ne!(names[0], names[1]);
        assert!(names[0].starts_with("gh__a_b_"));
        assert_eq!(names[2], "gh__c");
    }

    #[test]
    fn refuses_names_that_cant_name_servers() {
        assert!(check_name("linear").is_ok());
        assert!(check_name("my-server_2").is_ok());
        assert!(check_name("a__b").is_err());
        assert!(check_name("shell").is_err());
        assert!(check_name("a.b").is_err());
        assert!(check_name("").is_err());
    }

    #[test]
    fn measures_base64() {
        assert_eq!(decoded_size("aGVsbG8="), 5);
        assert_eq!(decoded_size("aGVsbG8h"), 6);
    }

    #[test]
    fn cuts_long_results_across_their_blocks() {
        let text = |n: usize| McpContent::Text {
            text: "é".repeat(n),
        };
        let blocks = limit_content(vec![
            text(RESULT_LIMIT / 4),
            text(RESULT_LIMIT / 2),
            text(1),
        ]);
        let lengths: Vec<usize> = blocks
            .iter()
            .map(|b| match b {
                McpContent::Text { text } => text.len(),
                _ => 0,
            })
            .collect();
        assert_eq!(lengths[0], RESULT_LIMIT / 2);
        let McpContent::Text { text } = &blocks[1] else {
            unreachable!()
        };
        assert!(
            text.ends_with(&format!("[cut: {} more bytes]", RESULT_LIMIT / 2)),
            "{}",
            &text[text.len() - 40..]
        );
        assert!(matches!(&blocks[2], McpContent::Text { text } if text.starts_with("\n[cut: 2")));
    }
}
