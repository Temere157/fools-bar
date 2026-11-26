# fools-bar

<!-- lynk filesystem.map-entry crates/ -->
- `server`: the service, run with
  `nix run .#`[`server`](lynk:nix.app (nix/server.nix)).
- `tui`: the terminal client, run with
  `nix run`, its app being the
  [`default`](lynk:nix.app (nix/tui.nix)).
<!-- /lynk -->

Building, checking and documenting it is described in
[CONTRIBUTING.md](CONTRIBUTING.md).
