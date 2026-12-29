# Contributing

`nix develop` enters the devshell: the nightly [`toolchain`](lynk:nix.attribute (nix/rust.nix)) plus the tools each flake module below adds.
The toolchain tracks `rust-overlay` in `flake.lock`; `nix flake update rust-overlay` bumps it.

`nix fmt` formats the files of every language treefmt is set up for:

<!-- lynk nix.map-attribute nix/formatting.nix treefmt.programs -->
- `nixfmt`: Nix.
- `rustfmt`: Rust, with the devshell's toolchain.
- `taplo`: TOML.
- `yamlfmt`: YAML.
<!-- /lynk -->

Prose goes one sentence per line.
[mdslw](https://github.com/razziel89/mdslw) enforces it in Markdown, and through [`comment-fmt`](crates/comment-fmt/src/main.rs) in the comments of every other language, doc comments included; [.mdslw.toml](.mdslw.toml) configures both.
Multiline string literals holding prose follow the rule too where their exact layout doesn't matter, such as messages, but by hand, since they needn't be Markdown and nothing checks them.

`nix flake check` builds every check the modules define, which is also all that CI runs.

## Flake modules

The flake is split by area, each module adding its packages, checks and devshell tools:

<!-- lynk filesystem.map-entry nix/ -->
- `audit.nix`: checks dependencies against the RustSec advisory database, pinned as the [`inputs.advisory-db`](lynk:nix.attribute (flake.nix)) input so the check runs offline.
- `browser-test.py`: the browser test the `web.nix` check runs.
- `deny.nix`: checks dependency bans, licenses and sources against [deny.toml](deny.toml).
- `formatting.nix`: `nix fmt` and the check that everything is formatted.
- `lynk.nix`: checks the links in the documentation and code comments, as [Documentation](#documentation) describes.
- `mdslw.nix`: builds mdslw and `comment-fmt` and adds both to `nix fmt`.
- `nextest.nix`: runs the tests.
- `rust.nix`: the toolchain and crane setup shared with the other modules, plus the clippy and rustdoc [`checks`](lynk:nix.attribute (nix/rust.nix)).
- `server.nix`: builds the service, with its systemd units and the web UI, and runs it with `nix run .#`[`server`](lynk:nix.app (nix/server.nix)).
- `tui.nix`: builds the terminal client and runs it with `nix run`, its app being the [`default`](lynk:nix.app (nix/tui.nix)).
- `web.nix`: builds the web UI for the browser, and checks it in headless Chromium against the server.
<!-- /lynk -->

## Running it

The server runs only under socket activation, reading where to keep its state from `STATE_DIRECTORY`, as [sessions](docs/design/sessions.md#running-the-server) explains.
During development either of these runs an instance named `dev`, and `nix run . -- --instance dev` opens the terminal client on it:

- In the foreground, with no units installed:

  ```sh
  mkdir -p $XDG_RUNTIME_DIR/fools-bar
  systemd-socket-activate --listen $XDG_RUNTIME_DIR/fools-bar/dev.sock \
    --setenv=STATE_DIRECTORY=$HOME/.local/state/fools-bar/dev \
    $(nix build --print-out-paths .#server)/bin/fools-bar-server
  ```

  `--listen 127.0.0.1:8080` instead serves the web UI at <http://127.0.0.1:8080/>.

- As transient user units, sandboxed like the installed ones; `systemctl --user stop fools-bar-dev.socket fools-bar-dev.service` stops them:

  ```sh
  systemd-run --user --unit=fools-bar-dev \
    --socket-property=ListenStream=$XDG_RUNTIME_DIR/fools-bar/dev.sock \
    --property=StateDirectory=fools-bar/dev \
    $(nix build --print-out-paths .#server)/bin/fools-bar-server
  ```

Agents' commands run in sandboxes made with bubblewrap, which the server's package and the devshell point it at, so a server run from either can run them.
bubblewrap needs unprivileged user namespaces, which some distributions restrict, such as Ubuntu through AppArmor, where it needs a profile allowing them.
Typing `/repository <url> [branch]` in a session, in either client, adds a repository for the next command to clone into its sandbox, and opening `/sessions/<session>/repositories/<name>.patch` pulls out the branch checked out there as a patch; an agent with the `export` tool hands a branch on as `/sessions/<session>/exports/<id>.patch`, which agents with `import` can bring into their own sessions.

Replies come from the echo provider unless a configuration file, given with `--config`, sets up others and chooses the default model, here one served by `llama-server` on its usual port:

```toml
default = { provider = "llama", model = "qwen3" }

[providers.llama]
kind = "openai"
url = "http://127.0.0.1:8080/v1"
```

The [settings](crates/server/src/config_file.rs) each have a default; the echo provider's slow its replies down or make cut-off replies start over.
Agents are defined in Markdown files in an `agents` directory beside the configuration file, as the [templates](crates/server/src/agents.rs) module describes; without any, sessions get a `default` agent with no instructions.
Git ignores a `config` directory at the root of the checkout, so a development configuration, with its agents, can be kept there and passed to either command above as `--config $PWD/config/config.toml`.

To install it, the server's package holds template units for [user](systemd/user/fools-bar@.service) and [system](systemd/system/fools-bar@.service) services, under `lib/systemd/user` and `lib/systemd/system`.
Enable the socket of an instance, and its service too for sessions to carry on at boot or login rather than at the first connection, for example `systemctl --user enable --now fools-bar@default.socket fools-bar@default.service`.
A system instance's socket is only open to root until a drop-in sets `SocketUser=` to the user it serves.
An instance reads its configuration from `config.toml` in its configuration directory, `~/.config/fools-bar/<instance>` or `/etc/fools-bar/<instance>`.
A drop-in on the service passes a provider's API key as a credential named for it, here the `llama` provider's:

```ini
[Service]
LoadCredential=llama-api-key:/etc/fools-bar/llama-api-key
```

## Documentation

Prose describes ideas, rules and reasons; it doesn't name or list parts of the code (crates, files, checks, commands, "see `foo`", "its three crates").
Where it must, it uses a link [lynk](lynk:lynk.self) checks, so renaming, moving, adding or removing the target fails [`lynk lint`](lynk:lynk.lint) (part of `nix flake check`) until the text is updated; a map keeps a list complete.
Prefer a plain path link such as [deny.toml](deny.toml) in Markdown, and a `lynk:` link only where none can name the target.
lynk's README defines the [link syntax](https://github.com/vE5li/lynk#link-syntax) and [selectors](https://github.com/vE5li/lynk#selectors).

lynk reads Markdown and Rust comments only, so comments in other files describe just the file they're in.
The flake's [`nixConfig`](lynk:nix.attribute (flake.nix)) offers lynk's binary cache.

When changing something:

- [`lynk context`](lynk:lynk.context) with a few words finds the related docs and comments, linked or not.
- [`lynk backlinks`](lynk:lynk.backlinks) lists what links to a target (`lynk backlinks filesystem.file deny.toml`); update those in the same change.
  [`lynk resolve`](lynk:lynk.resolve) follows a link.
- `git diff HEAD | lynk affected` lists the links to changed lines; reread them before committing.

Decisions and plans the code can't explain go in the [design docs](docs/design/README.md), which are kept up to date with it.

## Commits

A commit groups one logical change, not a point in time: fixes and review changes are squashed into the commit they belong to and force-pushed, so the history reads as a set of finished changes.
