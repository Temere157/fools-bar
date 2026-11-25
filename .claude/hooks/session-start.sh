#!/bin/bash
# Prepares the Nix devshell in Claude Code cloud sessions.
#
# Cloud sessions can't reach the GitHub API, which Nix uses to fetch `github:`
# flake inputs, but they can clone public repositories over git. So each
# locked `github:` input is fetched with git at the same revision first; the
# result has the same narHash, so Nix then finds it in the store instead of
# going to the API.
#
# Only plain `github:` inputs on github.com are handled; other input types
# (gitlab, sourcehut, tarball, a custom `host`) are left to Nix's own fetchers.
# A failed prefetch stops the hook, so the error shows instead of a later,
# less obvious 403 from `nix develop`. When every input is already in the
# store (a resumed or cached container), the prefetch is skipped.
set -euo pipefail

if [ "${CLAUDE_CODE_REMOTE:-}" != "true" ]; then
  exit 0
fi

# Runs in the background so the session starts without waiting for the
# devshell; commands that need it may race the hook on a fresh container.
echo '{"async": true, "asyncTimeout": 600000}'

cd "$CLAUDE_PROJECT_DIR"

if ! nix flake archive --offline --no-write-lock-file >/dev/null 2>&1; then
  nix eval --raw --impure --expr '
    let
      lock = builtins.fromJSON (builtins.readFile ./flake.lock);
      github = builtins.filter (
        node: (node.locked.type or null) == "github" && !(node.locked ? host)
      ) (builtins.attrValues lock.nodes);
    in
    builtins.concatStringsSep "" (map (node: "${node.locked.owner} ${node.locked.repo} ${node.locked.rev}\n") github)
  ' | while read -r owner repo rev; do
    echo "Prefetching $owner/$repo@$rev over git" >&2
    nix flake prefetch "git+https://github.com/$owner/$repo?rev=$rev&shallow=1" </dev/null >/dev/null
  done
fi

# Builds the devshell (nightly toolchain, cargo tools, treefmt), then exports
# its PATH so commands in this session run as if inside `nix develop`. Only
# PATH is exported rather than diffing the whole environment (which is full of
# Nix build variables); add more here if the devshell starts depending on them.
exports=$(mktemp)
trap 'rm -f "$exports"' EXIT
nix develop --command bash -c '
  set -euo pipefail
  printf "export PATH=%q\n" "$PATH" >"$1"
' _ "$exports"

if [ -n "${CLAUDE_ENV_FILE:-}" ]; then
  cat "$exports" >>"$CLAUDE_ENV_FILE"
fi
