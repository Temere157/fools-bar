//! The terminal client, run with `nix run`, its app being the [`default`](lynk:nix.app (nix/tui.nix)).

use std::path::PathBuf;

use clap::Parser;

#[derive(Parser)]
struct Args {
    /// The server instance to connect to, found at `$XDG_RUNTIME_DIR/fools-bar/<instance>.sock` or else `/run/fools-bar/<instance>.sock`.
    #[arg(long, env = "FOOLS_BAR_INSTANCE", default_value = "default")]
    instance: String,

    /// The socket to connect to, instead of looking for the instance's.
    #[arg(long, env = "FOOLS_BAR_SOCKET")]
    socket: Option<PathBuf>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let sockets = match args.socket {
        Some(socket) => vec![socket],
        None => fools_bar_tui::socket_candidates(
            &args.instance,
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .as_deref(),
        ),
    };
    let mut terminal = ratatui::init();
    let result = fools_bar_tui::run(&mut terminal, &sockets).await;
    ratatui::restore();
    result
}
