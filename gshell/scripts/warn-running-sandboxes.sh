#!/usr/bin/env bash
#
# warn-running-sandboxes.sh — Report how many gshell sandboxes are running when
# the gshelld daemon is stopped or restarted. Warning/info only: never prompts,
# never changes state, always exits 0.
#
# Shared by setup-gshell.sh (setup_service_linux) and the Makefile service-stop/restart targets.
#
# Flags:
#   --gshell <path>         gshell binary to query with `gshell ps --json` (required)
#   --mode <stop|restart>   Message mode (default: stop)
#   --help, -h              Show usage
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
warn-running-sandboxes.sh — Report running sandboxes before stopping or restarting gshelld

Usage:
  scripts/warn-running-sandboxes.sh --gshell <path> [--mode <stop|restart>]

Options:
  --gshell <path>         gshell binary used for `gshell ps --json`
  --mode <stop|restart>   stop warns about network loss while stopped (default);
                          restart notes live proxy socket recovery
  --help, -h              Show usage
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
  local gshell="" mode="stop" count=""

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --gshell)
        [ "$#" -ge 2 ] || err "warn-running-sandboxes: --gshell requires a path"
        gshell="$2"; shift 2 ;;
      --mode)
        [ "$#" -ge 2 ] || err "warn-running-sandboxes: --mode requires stop or restart"
        mode="$2"; shift 2 ;;
      --help|-h) usage; exit 0 ;;
      *) err "warn-running-sandboxes: unknown flag '$1' (try --help)" ;;
    esac
  done

  [ -n "$gshell" ] || err "warn-running-sandboxes: --gshell <path> is required" || exit 1
  case "$mode" in
    stop|restart) ;;
    *) err "warn-running-sandboxes: invalid --mode '$mode' (expected stop or restart)" || exit 1 ;;
  esac

  count="$(count_running_sandboxes "$gshell" 2>/dev/null || true)"
  if [ "$mode" = "restart" ]; then
    case "$count" in
      ''|*[!0-9]*)
        warn "Could not determine how many sandboxes are running; gshelld restores live proxy sockets on restart (older pre-reconnect sandboxes may need a restart)."
        ;;
      0)
        info "No running sandboxes."
        ;;
      1)
        info "1 running sandbox detected; gshelld will restore live proxy sockets on restart (older pre-reconnect sandboxes may need a restart)."
        ;;
      *)
        info "${count} running sandboxes detected; gshelld will restore live proxy sockets on restart (older pre-reconnect sandboxes may need a restart)."
        ;;
    esac
  else
    case "$count" in
      ''|*[!0-9]*)
        warn "Could not determine how many sandboxes are running. Any running sandbox will lose network access while gshelld is stopped."
        ;;
      0)
        info "No running sandboxes."
        ;;
      1)
        warn "1 running sandbox will lose network access while gshelld is stopped."
        ;;
      *)
        warn "${count} running sandboxes will lose network access while gshelld is stopped."
        ;;
    esac
  fi
  exit 0
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
