# fools-bar

<!-- lynk filesystem.map-entry crates/ -->
- `comment-fmt`: puts each sentence of a comment on its own line, run by `nix fmt`.
- `openai`: a client for the OpenAI-compatible chat completions API, as llama.cpp serves it.
- `protocol`: the documents the server and its clients share, and the messages that keep them in sync.
- `server`: the service, run with `nix run .#`[`server`](lynk:nix.app (nix/server.nix)).
- `tui`: the terminal client, run with `nix run`, its app being the [`default`](lynk:nix.app (nix/tui.nix)).
- `web`: the web UI, served by the server.
<!-- /lynk -->

Building, checking and documenting it is described in [CONTRIBUTING.md](CONTRIBUTING.md).
