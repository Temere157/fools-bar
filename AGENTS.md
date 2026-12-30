# Agents

@CONTRIBUTING.md

The [design docs](docs/design/README.md) describe the project's goals and the decisions behind them.
Before making a change, read the docs relevant to that change.

A feature lands with the feature tests that cover it, and a UI change lands with its updated snapshots, as [testing](docs/design/testing.md) describes.

## Testing in a cloud container

Cloud containers set up for this project already have Nix, configured with the flake's binary caches, so the devshell and the checks are fetched rather than built from source.
Run the tests inside the devshell, which supplies bubblewrap and the sandbox environment that the tests running commands in sandboxes need:

```sh
nix develop -c cargo nextest run --workspace
```

The container allows unprivileged user namespaces, so those tests can run; outside the devshell, or without user namespaces, they fail.
Entering the devshell the first time takes under a minute, and the first test run spends a few minutes compiling.
`nix fmt` and `nix flake check` work the same way, and a warning that the flake's configuration is untrusted is harmless because the system configuration already trusts its caches.
Never pass `--offline` to Nix here, since it also turns off the binary caches and the devshell then fails to build.
