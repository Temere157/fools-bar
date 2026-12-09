//! The service, run with `nix run .#`[`server`](lynk:nix.app (nix/server.nix)).
//!
//! It only runs under socket activation: systemd, or a stand-in such as `systemd-socket-activate`, hands it its listeners and sets the directories it keeps state in, so that several instances can run side by side without sharing anything.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::Parser;
use fools_bar_server::{Config, Echo, Listener, SystemClock};
use listenfd::ListenFd;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
struct Args {
    /// Where the documents are kept; systemd sets it from the unit's `StateDirectory=`.
    ///
    /// If it lists several directories, the first is used.
    #[arg(long, env = "STATE_DIRECTORY", value_delimiter = ':')]
    state_directory: Vec<PathBuf>,

    /// The web UI's files, served at `/`.
    #[arg(long, env = "FOOLS_BAR_WEB_ROOT")]
    web_root: Option<PathBuf>,

    /// How long the echo provider waits before replying, in milliseconds.
    #[arg(long, default_value_t = 1000)]
    echo_delay_ms: u64,

    /// How long the echo provider waits before each word, in milliseconds.
    #[arg(long, default_value_t = 200)]
    echo_word_delay_ms: u64,

    /// Start cut-off replies over rather than continuing them.
    #[arg(long)]
    echo_restart: bool,
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

#[tokio::main]
async fn run() -> anyhow::Result<()> {
    let args = Args::parse();
    let Some(state_dir) = args.state_directory.into_iter().next() else {
        bail!(
            "STATE_DIRECTORY isn't set: run it from a unit with StateDirectory=, or set it by hand"
        );
    };
    let listeners = listeners()?;

    let shutdown = CancellationToken::new();
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
            tracing::info!("shutting down");
            shutdown.cancel();
        }
    });

    let config = Config {
        state_dir,
        web_root: args.web_root,
        provider: Box::new(Echo {
            delay: Duration::from_millis(args.echo_delay_ms),
            word_delay: Duration::from_millis(args.echo_word_delay_ms),
            continues: !args.echo_restart,
        }),
        clock: Box::new(SystemClock),
    };
    fools_bar_server::run(config, listeners, shutdown).await
}

/// The sockets passed by socket activation, each a Unix or TCP stream listener.
fn listeners() -> anyhow::Result<Vec<Listener>> {
    let mut fds = ListenFd::from_env();
    if fds.len() == 0 {
        bail!(
            "no sockets were passed in LISTEN_FDS: start it through a .socket unit or systemd-socket-activate"
        );
    }
    (0..fds.len())
        .map(|i| {
            let listener = if let Ok(Some(l)) = fds.take_unix_listener(i) {
                l.set_nonblocking(true)?;
                Listener::Unix(tokio::net::UnixListener::from_std(l)?)
            } else {
                let l = fds
                    .take_tcp_listener(i)?
                    .with_context(|| format!("socket {i} was already taken"))?;
                l.set_nonblocking(true)?;
                Listener::Tcp(tokio::net::TcpListener::from_std(l)?)
            };
            Ok(listener)
        })
        .collect::<Result<_, anyhow::Error>>()
        .context("taking the passed sockets")
}
