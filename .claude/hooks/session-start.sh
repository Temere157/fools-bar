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
# session-start-notice.sh tells Claude that at startup.
echo '{"async": true, "asyncTimeout": 600000}'

# After the async line, Claude Code reads one more JSON object from stdout when
# the hook exits and passes its additionalContext to Claude: that's the done
# (or failed) message. Nothing else may go to stdout.
json_string() {
  local s=$1
  s=${s//\\/\\\\}
  s=${s//\"/\\\"}
  s=${s//$'\n'/\\n}
  s=${s//$'\t'/\\t}
  printf '"%s"' "$(printf '%s' "$s" | tr -d '\000-\010\013-\037')"
}
report() {
  printf '{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":%s}}\n' "$(json_string "$1")"
}

# stderr still goes to Claude Code's debug log, and also to a file so a failure
# can quote it.
log=$(mktemp)
exports=$(mktemp)
exec 2> >(tee "$log" >&2)
on_exit() {
  local status=$?
  if [ "$status" -ne 0 ]; then
    report "The Nix devshell failed to build in .claude/hooks/session-start.sh (exit $status), so PATH still has the container's own toolchain, not the project's. Last lines of its output:
$(tr '\r' '\n' <"$log" | grep -v '^remote: ' | tail -n 20)"
  fi
  rm -f "$log" "$exports"
}
trap on_exit EXIT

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
toolchain=$(nix develop --command bash -c '
  set -euo pipefail
  printf "export PATH=%q\n" "$PATH" >"$1"
  rustc --version
' _ "$exports")

if [ -n "${CLAUDE_ENV_FILE:-}" ]; then
  cat "$exports" >>"$CLAUDE_ENV_FILE"
  report "The Nix devshell is ready: Bash commands from now on run with its PATH ($toolchain, cargo-nextest, cargo-deny, treefmt, lynk)."
else
  report "The Nix devshell built ($toolchain), but CLAUDE_ENV_FILE was not set, so its PATH could not be exported; run project commands through \`nix develop --command\`."
fi
