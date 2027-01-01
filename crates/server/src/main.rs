//! The service, run with `nix run .#`[`server`](lynk:nix.app (nix/server.nix)).
//!
//! It only runs under socket activation: systemd, or a stand-in such as `systemd-socket-activate`, hands it its listeners and sets the directories it keeps state in, so that several instances can run side by side without sharing anything.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use config_file::{ConfigFile, ProviderConfig};
use fools_bar_server::{ModelRef, ProviderEntry, Providers, Slots};

use anyhow::{Context, bail};
use clap::Parser;
use fools_bar_server::{Config, Echo, Listener, OpenAi, Provider, SandboxConfig, SystemClock};
use listenfd::ListenFd;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;

mod config_file;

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

    /// The `bwrap` program sandboxes are made with; the package's wrapper sets it.
    ///
    /// Without it, or without `--sandbox-environment`, agents can't run commands.
    #[arg(long, env = "FOOLS_BAR_BWRAP")]
    bwrap: Option<PathBuf>,

    /// The base environment of the tools in every sandbox, a directory in the Nix store with a `bin`; the package's wrapper sets it.
    #[arg(long, env = "FOOLS_BAR_SANDBOX_ENVIRONMENT")]
    sandbox_environment: Option<PathBuf>,

    /// The `git` program the server runs on its mirrors of sessions' repositories, outside any sandbox; the package's wrapper sets it.
    #[arg(long, env = "FOOLS_BAR_GIT")]
    git: Option<PathBuf>,

    /// The configuration file, beside which the `agents` directory holds the agent templates.
    ///
    /// Without it, `config.toml` is read from the directory systemd sets from the unit's `ConfigurationDirectory=`, if there is one there; otherwise every setting has its default.
    #[arg(long, env = "FOOLS_BAR_CONFIG")]
    config: Option<PathBuf>,

    /// Where systemd's `ConfigurationDirectory=` put the configuration; the first, if it lists several.
    #[arg(
        long,
        env = "CONFIGURATION_DIRECTORY",
        value_delimiter = ':',
        hide = true
    )]
    configuration_directory: Vec<PathBuf>,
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
    let Some(state_dir) = args.state_directory.first().cloned() else {
        bail!(
            "STATE_DIRECTORY isn't set: run it from a unit with StateDirectory=, or set it by hand"
        );
    };
    let mut config_file = config_file(&args)?;
    config_file
        .commits
        .check()
        .context("in the configuration's [commits]")?;
    let commits = config_file.commits.clone();
    let fetch = config_file.fetch.clone();
    let mcp = std::mem::take(&mut config_file.mcp)
        .resolve()
        .context("in the configuration's [mcp]")?;
    let providers = providers(config_file)?;
    let agents_dir = agents_dir(&args);
    let listeners = listeners()?;
    let sandbox = match (args.bwrap, args.sandbox_environment, args.git) {
        (Some(bwrap), Some(environment), Some(git)) => Some(SandboxConfig {
            bwrap,
            environment,
            git,
            commits,
        }),
        _ => {
            tracing::warn!("no sandbox is set up, so agents can't run commands");
            None
        }
    };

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
        providers,
        agents_dir,
        sandbox,
        fetch,
        mcp,
        clock: Box::new(SystemClock),
    };
    fools_bar_server::run(config, listeners, shutdown).await
}

/// Reads the configuration file, if there is one.
fn config_file(args: &Args) -> anyhow::Result<ConfigFile> {
    let path = match (&args.config, args.configuration_directory.first()) {
        (Some(path), _) => path.clone(),
        (None, Some(dir)) if dir.join("config.toml").exists() => dir.join("config.toml"),
        (None, _) => return Ok(ConfigFile::default()),
    };
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("reading the configuration from {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("in the configuration {}", path.display()))
}

/// The directory of agent templates: `agents` beside the configuration file, or in the configuration directory if no file was given.
fn agents_dir(args: &Args) -> Option<PathBuf> {
    match (&args.config, args.configuration_directory.first()) {
        (Some(path), _) => Some(path.parent()?.join("agents")),
        (None, Some(dir)) => Some(dir.join("agents")),
        (None, None) => None,
    }
}

fn providers(config: ConfigFile) -> anyhow::Result<Providers> {
    let providers = config
        .providers
        .into_iter()
        .map(|(name, provider)| {
            let entry =
                entry(&name, provider).with_context(|| format!("setting up provider {name}"))?;
            Ok((name, entry))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    Providers::new(
        providers,
        ModelRef {
            provider: config.default.provider,
            model: config.default.model,
        },
    )
}

fn entry(name: &str, config: ProviderConfig) -> anyhow::Result<ProviderEntry> {
    let (provider, models, (slots, share_after_secs), context): (Box<dyn Provider>, _, _, _) =
        match config {
            ProviderConfig::Echo(echo) => (
                Box::new(Echo {
                    delay: Duration::from_millis(echo.delay_ms),
                    word_delay: Duration::from_millis(echo.word_delay_ms),
                    continues: echo.continues,
                    reasons: echo.reasons,
                }),
                echo.models,
                (echo.slots, echo.share_after_secs),
                echo.context,
            ),
            ProviderConfig::Openai(openai) => (
                Box::new({
                    let provider = OpenAi::new(
                        &openai.url,
                        api_key(name, openai.api_key_file.as_deref())?,
                        openai.prefill,
                    )?;
                    match openai.counts {
                        Some(counts) => provider.counting(counts.into()),
                        None => provider,
                    }
                }),
                openai.models,
                (openai.slots, openai.share_after_secs),
                openai.context,
            ),
        };
    let share_after = Duration::from_secs(share_after_secs.unwrap_or(300));
    let slots = match slots {
        None if share_after_secs.is_some() => bail!("share_after_secs needs slots set too"),
        Some(0) => bail!("slots must be at least 1"),
        Some(count) => Some(Slots::new(count, share_after)),
        None => None,
    };
    Ok(ProviderEntry {
        provider,
        models,
        slots,
        context,
    })
}

/// Provider `name`'s API key, from `file` or else from the systemd credential `<name>-api-key`, if either is there.
fn api_key(name: &str, file: Option<&Path>) -> anyhow::Result<Option<String>> {
    let path = match file {
        Some(file) => file.to_owned(),
        None => match std::env::var_os("CREDENTIALS_DIRECTORY") {
            Some(dir) => Path::new(&dir).join(format!("{name}-api-key")),
            None => return Ok(None),
        },
    };
    match std::fs::read_to_string(&path) {
        Ok(key) => Ok(Some(key.trim().to_owned())),
        Err(e) if file.is_none() && e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading the API key from {}", path.display())),
    }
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
