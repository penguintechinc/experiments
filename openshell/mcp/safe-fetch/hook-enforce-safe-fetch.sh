#!/usr/bin/env bash
#
# hook-enforce-safe-fetch.sh — PreToolUse hook that blocks raw curl/wget/httpie
# commands targeting external arbitrary URLs and directs the agent to use the
# `safe_fetch` MCP tool instead.
#
# Allowed exceptions (exit 0):
# - Loopback / local service calls (127.0.0.1, localhost, [::1])
# - Approved PenguinTech & GitHub endpoints (*.penguintech.cloud, github.com, api.github.com, *.githubusercontent.com)
#
# Reads Claude/Agy/Codex PreToolUse JSON payload from stdin.
# Bash 3.2 compatible.

set -euo pipefail

payload="$(cat)"
cmd="$(printf '%s' "$payload" | python3 -c '
import json, sys
try:
    d = json.load(sys.stdin)
except Exception:
    sys.exit(0)
ti = d.get("tool_input") or {}
print(ti.get("command") or ti.get("CommandLine") or "")
' 2>/dev/null || true)"

[ -n "$cmd" ] || exit 0

# Only inspect commands invoking curl, wget, or httpie (http/https).
if ! printf '%s' "$cmd" | grep -qE '(^|[;&|[:space:]])(curl|wget|http)([[:space:]]|$)'; then
  exit 0
fi

# Extract http(s):// URLs from the command.
urls="$(printf '%s' "$cmd" | grep -oE 'https?://[^[:space:]"'\''`]+' || true)"
[ -n "$urls" ] || exit 0

while IFS= read -r u; do
  [ -n "$u" ] || continue
  host="$(printf '%s' "$u" | sed -E 's|^https?://([^/:]+).*|\1|' | tr '[:upper:]' '[:lower:]')"
  case "$host" in
    localhost|127.0.0.1|"[::1]"|*.penguintech.cloud|github.com|api.github.com|*.githubusercontent.com)
      continue
      ;;
    *)
      printf 'BLOCKED: Use the safe_fetch MCP tool instead of raw curl/wget for external URL "%s" (host "%s").\n' "$u" "$host" >&2
      exit 2
      ;;
  esac
done <<EOF
$urls
EOF

exit 0
