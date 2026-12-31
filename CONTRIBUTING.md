# Contributing

`nix develop` enters the devshell, which provides the nightly [`toolchain`](lynk:nix.attribute (nix/rust.nix)) and the tools added by each of the flake modules below.
The toolchain tracks `rust-overlay` in `flake.lock`; `nix flake update rust-overlay` updates it.

`nix fmt` formats the files of every language that treefmt is configured for:

<!-- lynk nix.map-attribute nix/formatting.nix treefmt.programs -->
- `nixfmt`: Nix.
- `rustfmt`: Rust, with the devshell's toolchain.
- `taplo`: TOML.
- `yamlfmt`: YAML.
<!-- /lynk -->

Prose is written one sentence per line.
[mdslw](https://github.com/razziel89/mdslw) enforces this rule in Markdown and, through [`comment-fmt`](crates/comment-fmt/src/main.rs), in the comments of every other language, including doc comments; [.mdslw.toml](.mdslw.toml) configures both.
Multiline string literals containing prose also follow the rule where their exact layout does not matter, such as messages, but writers must apply it manually because they need not be Markdown and nothing checks them.

`nix flake check` builds every check defined by the modules, which is also all that CI runs.

## Flake modules

The flake is divided by area, with each module adding its packages, checks, and devshell tools:

<!-- lynk filesystem.map-entry nix/ -->
- `audit.nix`: checks dependencies against the RustSec advisory database, pinned as the [`inputs.advisory-db`](lynk:nix.attribute (flake.nix)) input so the check runs offline.
- `browser-test.py`: the browser test run by the `web.nix` check.
- `deny.nix`: checks dependency bans, licenses, and sources against [deny.toml](deny.toml).
- `formatting.nix`: `nix fmt` and the check that everything is formatted.
- `lynk.nix`: checks the links in the documentation and code comments, as [Documentation](#documentation) describes.
- `mdslw.nix`: builds mdslw and `comment-fmt` and adds both to `nix fmt`.
- `nextest.nix`: runs the tests.
- `rust.nix`: the toolchain and crane setup shared with the other modules, plus the clippy and rustdoc [`checks`](lynk:nix.attribute (nix/rust.nix)).
- `server.nix`: builds the service, with its systemd units and the web UI, and runs it with `nix run .#`[`server`](lynk:nix.app (nix/server.nix)).
- `tui.nix`: builds the terminal client and runs it with `nix run`, using the [`default`](lynk:nix.app (nix/tui.nix)) app.
- `web.nix`: builds the web UI for the browser, and checks it in headless Chromium against the server.
<!-- /lynk -->

## Running it

The server runs only under socket activation and reads the location of its state from `STATE_DIRECTORY`, as explained by [sessions](docs/design/sessions.md#running-the-server).
During development, either option below runs an instance named `dev`, and `nix run . -- --instance dev` opens the terminal client on it:

- In the foreground, with no units installed:

  ```sh
  mkdir -p $XDG_RUNTIME_DIR/fools-bar
  systemd-socket-activate --listen $XDG_RUNTIME_DIR/fools-bar/dev.sock \
    --setenv=STATE_DIRECTORY=$HOME/.local/state/fools-bar/dev \
    $(nix build --print-out-paths .#server)/bin/fools-bar-server
  ```

  Using `--listen 127.0.0.1:8080` instead serves the web UI at <http://127.0.0.1:8080/>.

- Using transient user units, which are sandboxed like the installed ones; `systemctl --user stop fools-bar-dev.socket fools-bar-dev.service` stops them:

  ```sh
  systemd-run --user --unit=fools-bar-dev \
    --socket-property=ListenStream=$XDG_RUNTIME_DIR/fools-bar/dev.sock \
    --property=StateDirectory=fools-bar/dev \
    $(nix build --print-out-paths .#server)/bin/fools-bar-server
  ```

The server's package and the devshell point the server at bubblewrap, which creates the sandboxes for agents' commands, so a server started using either method can run them.
Bubblewrap requires unprivileged user namespaces, which some distributions restrict.
Ubuntu, for example, restricts them through AppArmor, so bubblewrap needs a profile that allows them.
Typing `/repository <url> [branch]` in a session in either client adds a repository to be cloned into the next command's sandbox.
Opening `/api/sessions/<session>/repositories/<name>.patch` extracts the branch checked out there as a patch.
An agent with the `export` tool hands a branch on as `/api/sessions/<session>/exports/<id>.patch`, which agents with `import` can bring into their own sessions.

Replies come from the echo provider unless a configuration file supplied with `--config` configures other providers and selects the default model.
Here, that model is served by `llama-server` on its usual port:

```toml
default = { provider = "llama", model = "qwen3" }

[providers.llama]
kind = "openai"
url = "http://127.0.0.1:8080/v1"
```

Each [setting](crates/server/src/config_file.rs) has a default.
The echo provider's settings can slow its replies down or make cut-off replies start over.
Agents are defined in Markdown files in an `agents` directory beside the configuration file, as described by the [templates](crates/server/src/agents.rs) module.
Without any, sessions receive a `default` agent with no instructions.
Git ignores a `config` directory at the root of the checkout, so a development configuration, including its agents, can be kept there and passed to either command above with `--config $PWD/config/config.toml`.

Agents can also call tools from remote MCP servers that the configuration's `[mcp]` table lists, as described by [MCP](docs/design/mcp.md).
A server signed in to with OAuth sends the browser back to the server, so `public_url` gives the address the browser reaches the server at; signing in starts from the MCP servers page in either client, or from the card a waiting session shows.
An authorization server that takes client id metadata documents fetches one from a public HTTPS URL, which the server, being behind an authenticating proxy, can't provide, so it's hosted separately:

1. Copy [the template](docs/mcp-client.json), setting `client_id` to the URL the copy will be served at and the redirect to `public_url` followed by `/api/mcp/callback`.
2. Serve it at that URL as `application/json`, for example by pushing it to a public repository with GitHub Pages turned on, which serves `client.json` at `https://<user>.github.io/<repository>/client.json`.
3. Set `oauth = { metadata_url = "<that URL>" }` on each server that should use it.

An authorization server that takes neither metadata documents nor clients registering themselves needs a client registered by hand, with that same redirect, given as `client_id` and, if it has one, `client_secret`.

To install it, the server's package includes template units for [user](systemd/user/fools-bar@.service) and [system](systemd/system/fools-bar@.service) services under `lib/systemd/user` and `lib/systemd/system`.
Enable an instance's socket, and also its service so that sessions carry on at boot or login rather than at the first connection; for example, `systemctl --user enable --now fools-bar@default.socket fools-bar@default.service`.
A system instance's socket is only open to root until a drop-in sets `SocketUser=` to the user it serves.
An instance reads its configuration from `config.toml` in its configuration directory, `~/.config/fools-bar/<instance>` or `/etc/fools-bar/<instance>`.
A drop-in on the service passes a provider's API key as a credential named for that provider.
Here, the credential is for the `llama` provider:

```ini
[Service]
LoadCredential=llama-api-key:/etc/fools-bar/llama-api-key
```

## Documentation

Prose describes ideas, rules, and reasons rather than naming or listing parts of the code, such as crates, files, checks, commands, "see `foo`", or "its three crates".
Where necessary, prose uses a link that [lynk](lynk:lynk.self) checks.
Renaming, moving, adding, or removing the target causes [`lynk lint`](lynk:lynk.lint) (part of `nix flake check`) to fail until the text is updated; a map keeps a list complete.
Prefer a plain path link, such as [deny.toml](deny.toml), in Markdown, and use a `lynk:` link only when no plain path can name the target.
lynk's README defines the [link syntax](https://github.com/vE5li/lynk#link-syntax) and [selectors](https://github.com/vE5li/lynk#selectors).

Only Markdown and Rust comments are read by lynk, so comments in other files describe just the file they are in.
The flake's [`nixConfig`](lynk:nix.attribute (flake.nix)) offers lynk's binary cache.

When changing something:

- Running [`lynk context`](lynk:lynk.context) with a few words finds related documentation and comments, whether linked or not.
- [`lynk backlinks`](lynk:lynk.backlinks) lists what links to a target (`lynk backlinks filesystem.file deny.toml`).
  Update those links in the same change.
  [`lynk resolve`](lynk:lynk.resolve) follows a link.
- `git diff HEAD | lynk affected` lists links to changed lines.
  Reread them before committing.

Decisions and plans that the code cannot explain belong in the [design docs](docs/design/README.md), which are kept up to date with the code.

## Commits

A commit groups one logical change rather than a point in time.
Fixes and review changes are squashed into the commit they belong to and force-pushed, so the history reads as a set of finished changes.
