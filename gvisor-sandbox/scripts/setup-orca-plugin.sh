#!/usr/bin/env bash
#
# setup-orca-plugin.sh — Validate and install the gVisor sandbox Orca plugin
# (integrations/orca-plugin by default) into a running Orca IDE via its CLI.
#
# CLI lookup order:
#   1. $ORCA_CLI_COMMAND (if executable)
#   2. ${ORCA_CONFIG_DIR:-~/.config/orca}/linux-orca-cli-shim/orca
#   3. orca-ide on PATH
#   4. orca on PATH, macOS only (on Linux bare `orca` may be the GNOME screen reader)
#
# Install needs Orca RUNNING. If Orca's CLI reports approval is needed (exit 3), this
# script prints Orca's output and exits 0. It never approves a plugin itself.
#
# Environment variables:
#   ORCA_CLI_COMMAND    Explicit Orca CLI path (highest priority)
#   ORCA_CONFIG_DIR     Orca config root (default: ~/.config/orca)
#
# Flags:
#   --plugin-dir <dir>      Plugin directory (default: <repo>/integrations/orca-plugin)
#   --skip-if-not-running   Print why and exit 0 when the plugin is absent, Orca's CLI is
#                           missing, or Orca is not running (finish later with make orca-plugin)
#   --dry-run               Print planned CLI commands; install nothing
#   --help, -h              Show usage
#
# Exit codes: 0 installed, approval pending, or skipped; 1 error; other non-zero values
# are passed through from the Orca CLI.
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
setup-orca-plugin.sh — Validate and install the gVisor sandbox Orca plugin

Usage:
  scripts/setup-orca-plugin.sh [--plugin-dir <dir>] [--skip-if-not-running] [--dry-run] [--help]

Options:
  --plugin-dir <dir>      Plugin directory (default: integrations/orca-plugin in this repo)
  --skip-if-not-running   Exit 0 with a message when the plugin, the Orca CLI, or a running
                          Orca is missing (finish later with: make orca-plugin)
  --dry-run               Print the planned Orca CLI commands without running install
  --help, -h              Show usage

Environment:
  ORCA_CLI_COMMAND    Explicit Orca CLI path (default lookup: Linux shim, then orca-ide)
  ORCA_CONFIG_DIR     Orca config directory (default: ~/.config/orca)
EOF
}

# find_orca_cli — print the Orca CLI path, or return 1 when none is usable.
find_orca_cli() {
  local shim="${ORCA_CONFIG_DIR:-$HOME/.config/orca}/linux-orca-cli-shim/orca"
  if [ -n "${ORCA_CLI_COMMAND:-}" ]; then
    if [ -x "$ORCA_CLI_COMMAND" ]; then
      echo "$ORCA_CLI_COMMAND"
      return 0
    fi
    warn "ORCA_CLI_COMMAND is set but not executable: ${ORCA_CLI_COMMAND}"
  fi
  if [ -x "$shim" ]; then
    echo "$shim"
    return 0
  fi
  if command -v orca-ide >/dev/null 2>&1; then
    command -v orca-ide
    return 0
  fi
  if [ "$(uname -s)" = "Darwin" ] && command -v orca >/dev/null 2>&1; then
    command -v orca
    return 0
  fi
  return 1
}

# orca_state <cli> — print running | app-closed | runtime-unreachable | unknown.
orca_state() {
  local cli="$1" status_json=""
  status_json="$("$cli" status --json 2>/dev/null || true)"
  printf '%s' "$status_json" | python3 -I -c '
import json, sys
try:
    data = json.load(sys.stdin)
    result = data.get("result") or {}
    app_running = (result.get("app") or {}).get("running") is True
    reachable = (result.get("runtime") or {}).get("reachable") is True
except Exception:
    print("unknown")
    sys.exit(0)
if not app_running:
    print("app-closed")
elif not reachable:
    print("runtime-unreachable")
else:
    print("running")
' 2>/dev/null || echo unknown
}

main() {
  local repo_root plugin_dir skip_if_not_running=0 dry_run=0
  local cli="" state="" rc=0

  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  plugin_dir="${repo_root}/integrations/orca-plugin"

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --plugin-dir)
        [ "$#" -ge 2 ] || err "setup-orca-plugin: --plugin-dir requires a directory"
        plugin_dir="$2"; shift 2 ;;
      --skip-if-not-running) skip_if_not_running=1; shift ;;
      --dry-run)             dry_run=1; shift ;;
      --help|-h)             usage; exit 0 ;;
      *) err "setup-orca-plugin: unknown flag '$1' (try --help)" ;;
    esac
  done

  if [ ! -f "${plugin_dir}/orca-plugin.json" ]; then
    if [ "$skip_if_not_running" = "1" ]; then
      info "Orca plugin: plugin not present, skipped (no orca-plugin.json in ${plugin_dir})"
      exit 0
    fi
    err "setup-orca-plugin: no orca-plugin.json in ${plugin_dir}" || exit 1
  fi

  if ! cli="$(find_orca_cli)"; then
    if [ "$skip_if_not_running" = "1" ]; then
      info "Orca plugin install skipped: Orca CLI not found (looked for ORCA_CLI_COMMAND, the Linux CLI shim, and orca-ide)."
      info "Finish later with: make orca-plugin"
      exit 0
    fi
    err "setup-orca-plugin: Orca CLI not found (set ORCA_CLI_COMMAND or install the Orca CLI shim)" || exit 1
  fi

  state="$(orca_state "$cli")"
  if [ "$state" != "running" ]; then
    local reason
    case "$state" in
      app-closed)          reason="Orca is not running" ;;
      runtime-unreachable) reason="Orca is running but its runtime is not reachable" ;;
      *)                   reason="could not read Orca status from ${cli}" ;;
    esac
    if [ "$skip_if_not_running" = "1" ]; then
      info "Orca plugin install skipped: ${reason}."
      info "Start Orca IDE, then finish with: make orca-plugin"
      exit 0
    fi
    err "setup-orca-plugin: ${reason}. Start Orca IDE and run: make orca-plugin" || exit 1
  fi

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would run: ${cli} plugin validate ${plugin_dir}"
    info "[dry-run] Would run: ${cli} plugin install ${plugin_dir}"
    info "[dry-run] Install needs approval on first use; this script never approves."
    exit 0
  fi

  info "Validating Orca plugin: ${plugin_dir}"
  rc=0
  "$cli" plugin validate "$plugin_dir" || rc=$?
  if [ "$rc" -ne 0 ]; then
    err "setup-orca-plugin: plugin validate failed (exit ${rc})" || true
    exit "$rc"
  fi

  info "Installing Orca plugin: ${plugin_dir}"
  rc=0
  "$cli" plugin install "$plugin_dir" || rc=$?
  case "$rc" in
    0)
      ok "Orca plugin installed from ${plugin_dir}"
      ;;
    3)
      warn "Orca needs your approval before it loads this plugin (output above)."
      info "Review the output above, then run the approval command it prints yourself."
      info "This script does not approve plugins."
      exit 0
      ;;
    *)
      err "setup-orca-plugin: plugin install failed (exit ${rc})" || true
      exit "$rc"
      ;;
  esac
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
