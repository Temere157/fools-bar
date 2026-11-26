#!/bin/bash
# Tells Claude that session-start.sh is preparing the devshell in the
# background. That hook is async, and Claude Code ignores everything on its
# `{"async": true}` line except the timeout, so the notice has to come from a
# separate, synchronous hook. session-start.sh sends the matching done (or
# failed) message when it finishes.
set -euo pipefail

if [ "${CLAUDE_CODE_REMOTE:-}" != "true" ]; then
  exit 0
fi

cat <<'EOF'
The Nix devshell (nightly Rust toolchain, cargo-nextest, cargo-deny, treefmt, lynk) is being prepared in the background by .claude/hooks/session-start.sh. Until a message says it is ready, `cargo` and `rustc` on PATH are the container's own stable toolchain, not the project's. For commands that need the project's toolchain before then, wait for that message or run them through `nix develop --command`.
EOF
