# fools-bar

## Development

```sh
nix develop          # nightly toolchain, cargo-deny, cargo-nextest, treefmt
nix fmt              # format Rust, Nix, TOML and YAML
nix flake check      # build, clippy, docs, nextest, audit, deny, formatting
nix run              # TUI (fools-bar)
nix run .#server     # service (fools-bar-server)
```

The nightly toolchain tracks `rust-overlay` in `flake.lock`; `nix flake update rust-overlay` bumps it.
