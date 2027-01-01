//! The service: it keeps the documents, syncs them with clients over a WebSocket, and runs the sessions.
//!
//! It never opens a socket of its own; it serves the listeners it's handed, which in production come from systemd's socket activation.
//! The binary does only that and reading its configuration from the environment, so tests run the same server with listeners, a clock and a provider of their own.

mod agents;
mod fetch;
mod grants;
mod mcp;
mod provider;
mod repositories;
mod sandbox;
mod sessions;
mod store;
mod sync;
mod tools;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::{Path, RawQuery, State, WebSocketUpgrade};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use fools_bar_protocol::DocId;
use fools_bar_protocol::SessionId;
use fools_bar_protocol::schema::{Index, Session};
use fools_bar_protocol::wire::{API_PATH, SYNC_PATH};
use tokio::net::{TcpListener, UnixListener};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeader;

pub use fetch::FetchConfig;
pub use mcp::{
    AuthConfig as McpAuth, CALLBACK_PATH, McpConfig, OAuthConfig as McpOAuth,
    ServerConfig as McpServer,
};
pub use provider::{
    Counted, ECHO_REASONING, Echo, ModelRef, Native, OpenAi, Part, Piece, Provider, ProviderEntry,
    Providers, Resume, Slots, ToolSpec, Turn,
};
pub use sandbox::{Commits, SandboxConfig};

pub struct Config {
    /// Where the documents are kept.
    pub state_dir: PathBuf,
    /// The web UI's files, served at `/`, with its page also served at every path that isn't one of them or under [`API_PATH`].
    pub web_root: Option<PathBuf>,
    pub providers: Providers,
    /// The directory of agent templates, or `None` for just the built-in `default`.
    pub agents_dir: Option<PathBuf>,
    /// How to make sessions' sandboxes, or `None` for a server whose agents can't run commands.
    pub sandbox: Option<SandboxConfig>,
    /// How agents' fetches from the web are limited.
    pub fetch: FetchConfig,
    /// The MCP servers agents can use tools from.
    pub mcp: McpConfig,
    pub clock: Box<dyn Clock>,
}

/// The wall-clock time messages are stamped with, replaceable so tests get the same documents on every run.
pub trait Clock: Send + Sync + 'static {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> i64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
    }
}

pub enum Listener {
    Unix(UnixListener),
    Tcp(TcpListener),
}

#[derive(Clone)]
struct AppState {
    store: Arc<store::Store>,
    sandboxes: Arc<sandbox::Sandboxes>,
    repositories: Arc<repositories::Repositories>,
    mcp: Arc<mcp::Mcp>,
    shutdown: CancellationToken,
}

/// Runs the server until `shutdown` is cancelled and everything it started has stopped.
///
/// Replies in progress are left for the next run to pick up, exactly as a crash would leave them.
pub async fn run(
    config: Config,
    listeners: Vec<Listener>,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    let store = Arc::new(store::Store::new(&config.state_dir)?);
    let web_root = config.web_root.clone();
    let templates = Arc::new(agents::Templates::new(
        config.agents_dir.clone(),
        config.mcp.servers.iter().map(|s| s.name.clone()).collect(),
    ));
    let sandboxes = Arc::new(sandbox::Sandboxes::new(
        config.state_dir.join("sandboxes"),
        config.sandbox.clone(),
    ));
    let repositories = Arc::new(repositories::Repositories::new(
        config.state_dir.join("mirrors"),
        config.sandbox.as_ref().map(|s| s.git.clone()),
    ));
    let fetches = Arc::new(fetch::Fetches::new(
        config.state_dir.join("fetches"),
        config.fetch.clone(),
    ));
    let config = Arc::new(config);
    let mcp = Arc::new(mcp::Mcp::new(store.clone(), config.clone())?);

    // Everything but the web UI is under one path, so every other path can be one of the UI's pages.
    let mut router = Router::new()
        .route(SYNC_PATH, get(sync_socket))
        .route(&format!("{API_PATH}/health"), get(|| async { "ok" }))
        .route(CALLBACK_PATH, get(mcp_callback))
        .route(
            &format!("{API_PATH}/sessions/{{session}}/repositories/{{file}}"),
            get(repository_patch),
        )
        .route(
            &format!("{API_PATH}/sessions/{{session}}/repositories/{{name}}/{{*branch}}"),
            get(branch_patch),
        )
        .route(
            &format!("{API_PATH}/sessions/{{session}}/exports/{{file}}"),
            get(export_patch),
        )
        .route(
            &format!("{API_PATH}/{{*rest}}"),
            any(|| async { StatusCode::NOT_FOUND }),
        );
    if let Some(root) = web_root {
        // A path that isn't one of the UI's files is one of its pages, which the page itself tells apart.
        // Any file may have compressed copies beside it, named for their encoding, which are served in its place to a browser that accepts them, since the bundle is large enough that a slow connection takes a long while to fetch it whole.
        let page = ServeFile::new(root.join("index.html"))
            .precompressed_br()
            .precompressed_gzip();
        let files = ServeDir::new(root)
            .precompressed_br()
            .precompressed_gzip()
            .fallback(page);
        // Whichever copy was served, a cache between here and the browser must keep them apart.
        let files = SetResponseHeader::appending(
            files,
            header::VARY,
            HeaderValue::from_static("accept-encoding"),
        );
        router = router.fallback_service(files);
    }
    let router = router.with_state(AppState {
        store: store.clone(),
        sandboxes: sandboxes.clone(),
        repositories: repositories.clone(),
        mcp: mcp.clone(),
        shutdown: shutdown.clone(),
    });

    let mut tasks = JoinSet::new();
    tasks.spawn(check_providers(config.clone(), shutdown.clone()));
    tasks.spawn(agents::publish(
        store.clone(),
        templates.clone(),
        config.clone(),
        shutdown.clone(),
    ));
    tasks.spawn(mcp.clone().serve(shutdown.clone()));
    let services = sessions::Services {
        templates,
        sandboxes,
        repositories,
        fetches,
        mcp,
    };
    tasks.spawn(sessions::supervise(
        store,
        services,
        config,
        shutdown.clone(),
    ));
    for listener in listeners {
        let router = router.clone();
        let shutdown = shutdown.clone().cancelled_owned();
        tasks.spawn(async move {
            let result = match listener {
                Listener::Unix(l) => {
                    axum::serve(l, router)
                        .with_graceful_shutdown(shutdown)
                        .await
                }
                Listener::Tcp(l) => {
                    axum::serve(l, router)
                        .with_graceful_shutdown(shutdown)
                        .await
                }
            };
            if let Err(e) = result {
                tracing::error!("listener failed: {e}");
            }
        });
    }
    while tasks.join_next().await.transpose()?.is_some() {}
    Ok(())
}

/// Logs the models each provider offers, and warns if the default isn't among them, so a misconfiguration shows at startup rather than at the first reply.
///
/// It's only advice: a provider may be down for now, and the server runs either way.
async fn check_providers(config: Arc<Config>, shutdown: CancellationToken) {
    let providers = &config.providers;
    let check = async {
        for name in providers.names() {
            match providers.models(name).await {
                Ok(Some(models)) => {
                    tracing::info!("provider {name} offers {models:?}");
                    let default = providers.default_model();
                    if default.provider == name && !models.contains(&default.model) {
                        tracing::warn!(
                            "provider {name} doesn't offer the default model {:?}",
                            default.model
                        );
                    }
                }
                Ok(None) => tracing::info!("provider {name} takes any model"),
                Err(e) => tracing::warn!("couldn't list provider {name}'s models: {e:#}"),
            }
        }
    };
    tokio::select! {
        () = shutdown.cancelled() => {}
        () = check => {}
    }
}

/// Where an MCP server's authorization server sends the user's browser back to once they've signed in, finishing it.
async fn mcp_callback(State(state): State<AppState>, RawQuery(query): RawQuery) -> Response {
    let (status, heading, text) = match state.mcp.finish_sign_in(&query.unwrap_or_default()).await {
        Ok(server) => (
            StatusCode::OK,
            "Signed in",
            format!("Signed in to {server}. You can close this page."),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, "Couldn't sign in", e),
    };
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let page = format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>{heading}</title></head><body><h1>{heading}</h1><p>{}</p></body></html>\n",
        escape(&text)
    );
    (
        status,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        page,
    )
        .into_response()
}

/// The branch checked out in a session's repository, as a patch of its commits after the session's base, at `<name>.patch`.
async fn repository_patch(
    State(state): State<AppState>,
    Path((session, file)): Path<(String, String)>,
) -> Response {
    match file.strip_suffix(".patch") {
        Some(name) => patch(&state, &session, name, None).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A branch of a session's repository as a patch, at `<name>/<branch>.patch`.
async fn branch_patch(
    State(state): State<AppState>,
    Path((session, name, branch)): Path<(String, String, String)>,
) -> Response {
    match branch.strip_suffix(".patch") {
        Some(branch) => patch(&state, &session, &name, Some(branch)).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// An export's commits as a patch, at `<id>.patch`, the same every time it's asked for.
async fn export_patch(
    State(state): State<AppState>,
    Path((session, file)): Path<(String, String)>,
) -> Response {
    let Some(id) = file.strip_suffix(".patch") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(session) = known_session(&state, &session) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let export = state
        .store
        .get(&DocId::Session(session.clone()))
        .and_then(|doc| Ok(doc.read(Session::read)?))
        .ok()
        .and_then(|s| s.exports.into_iter().find(|e| e.id == id));
    let Some(export) = export else {
        return StatusCode::NOT_FOUND.into_response();
    };
    patch_response(state.repositories.export_patch(&session, &export).await)
}

/// The session `session` names, if the server has it.
fn known_session(state: &AppState, session: &str) -> Option<SessionId> {
    let session = SessionId::parse(session).ok()?;
    // Asking the store for a session it doesn't have would create one.
    let known = state
        .store
        .get(&DocId::Index)
        .and_then(|index| Ok(index.read(Index::read)?))
        .is_ok_and(|index| index.get(&session).is_some());
    known.then_some(session)
}

/// Headers for a response holding text an agent wrote, served from the web UI's origin: browsers mustn't guess it's anything but text, nor run anything in it.
const AGENTS_TEXT: [(header::HeaderName, &str); 2] = [
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::CONTENT_SECURITY_POLICY, "sandbox"),
];

/// Pulls a branch out of a session's sandbox and serves its commits as a patch.
///
/// Opening the patch is what pulls the branch out, so it's always the sandbox's latest.
async fn patch(state: &AppState, session: &str, name: &str, branch: Option<&str>) -> Response {
    let Some(session) = known_session(state, session) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    patch_response(
        state
            .repositories
            .patch(&state.store, &state.sandboxes, &session, name, branch)
            .await,
    )
}

/// A patch, or why it couldn't be made, as text served beside the web UI.
fn patch_response(patch: anyhow::Result<Vec<u8>>) -> Response {
    match patch {
        Ok(patch) => (
            [(header::CONTENT_TYPE, "text/x-patch; charset=utf-8")],
            AGENTS_TEXT,
            patch,
        )
            .into_response(),
        Err(e) => {
            let status = if e.is::<repositories::NotFound>() {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::UNPROCESSABLE_ENTITY
            };
            (
                status,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                AGENTS_TEXT,
                format!("{e:#}\n"),
            )
                .into_response()
        }
    }
}

async fn sync_socket(State(state): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(move |ws| sync::serve(ws, state.store, state.shutdown))
}
