//! The service: it keeps the documents, syncs them with clients over a WebSocket, and runs the sessions.
//!
//! It never opens a socket of its own; it serves the listeners it's handed, which in production come from systemd's socket activation.
//! The binary does only that and reading its configuration from the environment, so tests run the same server with listeners, a clock and a provider of their own.

mod provider;
mod sessions;
mod store;
mod sync;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::{State, WebSocketUpgrade};
use axum::response::Response;
use axum::routing::get;
use fools_bar_protocol::wire::SYNC_PATH;
use tokio::net::{TcpListener, UnixListener};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tower_http::services::ServeDir;

pub use provider::{Echo, Provider, Resume, Turn};

pub struct Config {
    /// Where the documents are kept.
    pub state_dir: PathBuf,
    /// The web UI's files, served at `/`.
    pub web_root: Option<PathBuf>,
    pub provider: Box<dyn Provider>,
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
    let config = Arc::new(config);

    let mut router = Router::new()
        .route(SYNC_PATH, get(sync_socket))
        .route("/health", get(|| async { "ok" }));
    if let Some(root) = web_root {
        router = router.fallback_service(ServeDir::new(root));
    }
    let router = router.with_state(AppState {
        store: store.clone(),
        shutdown: shutdown.clone(),
    });

    let mut tasks = JoinSet::new();
    tasks.spawn(sessions::supervise(store, config, shutdown.clone()));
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

async fn sync_socket(State(state): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(move |ws| sync::serve(ws, state.store, state.shutdown))
}
