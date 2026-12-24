#!/usr/bin/env bash
#
# warn-running-sandboxes.sh — Warn how many gshell sandboxes will lose network access
# when the gshelld daemon is stopped or restarted. Warning only: never prompts, never
# changes state, always exits 0.
#
# Shared by setup-gshell.sh (setup_service_linux) and the Makefile service-stop/restart targets.
#
# Flags:
#   --gshell <path>   gshell binary to query with `gshell ps --json` (required)
#   --help, -h        Show usage
#
# Bash 3.2 compatible.

set -euo pipefail

GREEN='\033[0;32m'; CYAN='\033[0;36m'; YELLOW='\033[1;33m'; RED='\033[0;31m'; NC='\033[0m'
ok()   { printf '%b[OK]%b    %s\n' "$GREEN" "$NC" "$*" >&2; }
info() { printf '%b[INFO]%b  %s\n' "$CYAN" "$NC" "$*" >&2; }
warn() { printf '%b[WARN]%b  %s\n' "$YELLOW" "$NC" "$*" >&2; }
err()  { printf '%b[ERR]%b   %s\n' "$RED" "$NC" "$*" >&2; return 1; }

usage() {
  cat <<'EOF'
warn-running-sandboxes.sh — Warn how many running sandboxes will lose network access

Usage:
  scripts/warn-running-sandboxes.sh --gshell <path>

Options:
  --gshell <path>   gshell binary used for `gshell ps --json`
  --help, -h        Show usage
EOF
}

# count_running_sandboxes <gshell> — print the number of sandboxes with status "running".
# Returns 1 when the binary is missing, the daemon does not answer, or the output is not a list.
count_running_sandboxes() {
  local gshell="$1" out=""
  [ -x "$gshell" ] || return 1
  out="$("$gshell" ps --json 2>/dev/null)" || return 1
  printf '%s' "$out" | python3 -I -c '
import json, sys
try:
    data = json.load(sys.stdin)
except Exception:
    sys.exit(1)
if not isinstance(data, list):
    sys.exit(1)
print(sum(1 for s in data if isinstance(s, dict) and s.get("status") == "running"))
'
}

main() {
  local gshell="" count=""

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --gshell)
        [ "$#" -ge 2 ] || err "warn-running-sandboxes: --gshell requires a path"
        gshell="$2"; shift 2 ;;
      --help|-h) usage; exit 0 ;;
      *) err "warn-running-sandboxes: unknown flag '$1' (try --help)" ;;
    esac
  done

  [ -n "$gshell" ] || err "warn-running-sandboxes: --gshell <path> is required" || exit 1

  count="$(count_running_sandboxes "$gshell" 2>/dev/null || true)"
  case "$count" in
    ''|*[!0-9]*)
      warn "Could not determine how many sandboxes are running. Any running sandbox will lose network access when the daemon restarts and must be restarted."
      ;;
    0)
      info "No running sandboxes."
      ;;
    1)
      warn "1 running sandbox will lose network access and must be restarted."
      ;;
    *)
      warn "${count} running sandboxes will lose network access and must be restarted."
      ;;
  esac
  exit 0
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
