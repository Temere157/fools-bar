# fools-bar

<!-- lynk filesystem.map-entry crates/ -->
- `comment-fmt`: places each sentence of a comment on its own line and is run by `nix fmt`.
- `openai`: a client for the OpenAI-compatible chat completions API served by llama.cpp.
- `protocol`: the documents shared by the server and its clients, and the messages that keep them in sync.
- `server`: the service.
  Run it with `nix run .#`[`server`](lynk:nix.app (nix/server.nix)).
- `tools`: the tool information shared by the server and both clients: the structure of each tool's details and how its calls are rendered.
- `tui`: the terminal client, run with `nix run`.
  Its app is [`default`](lynk:nix.app (nix/tui.nix)).
- `web`: the web UI, served by the server.
<!-- /lynk -->

[CONTRIBUTING.md](CONTRIBUTING.md) describes how to build, check, and document the project.
