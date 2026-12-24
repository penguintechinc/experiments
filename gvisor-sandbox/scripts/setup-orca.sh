#!/usr/bin/env bash
#
# setup-orca.sh — Wire gshell sandbox wrappers (gshell-wrap-{claude,codex,agy,opencode})
# into Orca IDE's per-provider agentCmdOverrides in profile-state.db using python3 sqlite3.
#
# Safety guarantees:
# - Never modifies profile-state.db while Orca is running (checks orcad.lock / SingletonLock).
# - Always creates a timestamped .pre-gshell.<epoch>.bak backup before editing.
# - Preserves existing non-empty agentCmdOverrides unless --force is passed.
# - Recomputes profile_state_documents.content_hash (SHA256) and increments revision.
#
# Environment variables:
#   ORCA_CONFIG_DIR     Orca config root (default: ~/.config/orca on Linux,
#                       ~/Library/Application Support/Orca on macOS)
#   ORCA_PROFILE        Profile name (default: local-default)
#   GSHELL_INSTALL_DIR  Directory containing gshell-wrap-* (default: ~/.local/bin)
#
# Flags:
#   --db <path>           Explicit path to profile-state.db
#   --install-dir <path>  Directory containing gshell-wrap-* (overrides GSHELL_INSTALL_DIR)
#   --agents <csv>        Comma-separated agents to wire (default: claude,codex,agy,opencode)
#   --force               Overwrite existing non-empty agentCmdOverrides entries
#   --skip-if-running     Warn and exit 0 instead of 1 when Orca IDE is running
#   --uninstall           Remove gshell-wrap-* entries from agentCmdOverrides
#   --dry-run             Print planned actions without modifying profile-state.db
#   --help                Show usage
#
# Bash 3.2 compatible.

set -euo pipefail

GREEN='\033[0;32m'; CYAN='\033[0;36m'; YELLOW='\033[1;33m'; RED='\033[0;31m'; NC='\033[0m'
ok()   { printf '%b[OK]%b    %s\n' "$GREEN" "$NC" "$*" >&2; }
info() { printf '%b[INFO]%b  %s\n' "$CYAN" "$NC" "$*" >&2; }
warn() { printf '%b[WARN]%b  %s\n' "$YELLOW" "$NC" "$*" >&2; }
err()  { printf '%b[ERR]%b   %s\n' "$RED" "$NC" "$*" >&2; return 1; }

usage() {
  cat <<EOF
setup-orca.sh — Configure Orca IDE to use gshell agent sandbox wrappers

Usage:
  scripts/setup-orca.sh [--db <path>] [--install-dir <path>] [--agents <csv>] [--force] [--skip-if-running] [--uninstall] [--dry-run] [--help]

Environment:
  ORCA_CONFIG_DIR     Orca config directory (auto-detected by OS)
  ORCA_PROFILE        Orca profile directory name (default: local-default)
  GSHELL_INSTALL_DIR  Directory containing gshell-wrap-* (default: ~/.local/bin)
EOF
}

default_orca_config_dir() {
  case "$(uname -s | tr '[:upper:]' '[:lower:]')" in
    darwin) echo "$HOME/Library/Application Support/Orca" ;;
    *)      echo "$HOME/.config/orca" ;;
  esac
}

# is_orca_running <orca_config_dir> — return 0 if Orca appears to be running, 1 otherwise.
is_orca_running() {
  local cfg_dir="$1" lock_pid="" target=""
  if [ -L "${cfg_dir}/SingletonLock" ]; then
    if target="$(readlink "${cfg_dir}/SingletonLock" 2>/dev/null)"; then
      lock_pid="${target##*-}"
      if [ -n "$lock_pid" ] && kill -0 "$lock_pid" 2>/dev/null; then
        return 0
      fi
    fi
  fi
  if [ -f "${cfg_dir}/orcad.lock" ]; then
    if lock_pid="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d.get("pid",""))' "${cfg_dir}/orcad.lock" 2>/dev/null)"; then
      if [ -n "$lock_pid" ] && kill -0 "$lock_pid" 2>/dev/null; then
        return 0
      fi
    fi
  fi
  return 1
}

# parse_agents_csv <csv> — validate and deduplicate selected agent names.
parse_agents_csv() {
  local raw="$1" old_ifs="$IFS" item norm out=""
  [ -n "$raw" ] || err "setup-orca: --agents requires a non-empty list" || return 1
  IFS=','
  for item in $raw; do
    IFS="$old_ifs"
    item="$(printf '%s' "$item" | tr '[:upper:]' '[:lower:]' | tr -d '[:space:]')"
    case "$item" in
      claude|codex|agy|opencode) norm="$item" ;;
      antigravity) norm="agy" ;;
      opencode2) norm="opencode" ;;
      *) err "setup-orca: unknown agent '$item' (expected claude, codex, agy, antigravity, opencode, or opencode2)" || return 1 ;;
    esac
    case " $out " in
      *" $norm "*) ;;
      *) out="${out:+${out} }${norm}" ;;
    esac
    IFS=','
  done
  IFS="$old_ifs"
  echo "$out"
}

# configure_orca_db <db_path> <bin_dir> <force> <uninstall> <dry_run> [agents_csv]
configure_orca_db() {
  local db="$1" bin_dir="$2" force="$3" uninstall="$4" dry_run="$5"
  local agents_csv="${6:-claude,codex,agy,opencode}" backup agent_list
  agent_list="$(parse_agents_csv "$agents_csv")" || return 1
  [ -f "$db" ] || err "setup-orca: profile database not found at ${db} (launch Orca once to initialize it)" || return 1

  if [ "$dry_run" = "1" ]; then
    if [ "$uninstall" = "1" ]; then
      info "[dry-run] Would back up ${db} and remove gshell-wrap-* entries (${agent_list}) from agentCmdOverrides in domain='settings'"
    else
      info "[dry-run] Would back up ${db} and set agentCmdOverrides in domain='settings':"
      local a
      for a in $agent_list; do
        case "$a" in
          agy) info "[dry-run]   antigravity -> ${bin_dir}/gshell-wrap-agy" ;;
          *)   info "[dry-run]   ${a} -> ${bin_dir}/gshell-wrap-${a}" ;;
        esac
      done
    fi
    return 0
  fi

  backup="${db}.pre-gshell.$(date +%s).bak"
  cp -p "$db" "$backup"
  ok "Backed up profile database: ${backup}"

  python3 - "$db" "$bin_dir" "$force" "$uninstall" "$agent_list" <<'PY'
import hashlib
import json
import os
import sqlite3
import sys
import time

db_path, bin_dir, force_str, uninstall_str, agent_list_str = (
    sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]
)
force = force_str == "1"
uninstall = uninstall_str == "1"

all_desired = {
    "claude": f"{bin_dir}/gshell-wrap-claude",
    "codex": f"{bin_dir}/gshell-wrap-codex",
    "antigravity": f"{bin_dir}/gshell-wrap-agy",
    "opencode2": f"{bin_dir}/gshell-wrap-opencode",
    "opencode": f"{bin_dir}/gshell-wrap-opencode",
}
key_map = {
    "claude": ("claude",),
    "codex": ("codex",),
    "agy": ("antigravity",),
    "opencode": ("opencode2", "opencode"),
}
desired = {}
for a in agent_list_str.split():
    for k in key_map.get(a, ()):
        desired[k] = all_desired[k]

conn = sqlite3.connect(db_path, timeout=5.0)
try:
    cur = conn.cursor()
    cur.execute("BEGIN IMMEDIATE")
    row = cur.execute(
        "SELECT payload, revision FROM profile_state_documents WHERE domain = 'settings'"
    ).fetchone()
    if row is None:
        conn.rollback()
        sys.stderr.write("setup-orca: no 'settings' row in profile_state_documents\n")
        sys.exit(1)

    payload_str, revision = row
    data = json.loads(payload_str)
    overrides = data.get("agentCmdOverrides")
    if not isinstance(overrides, dict):
        overrides = {}

    changed = False
    if uninstall:
        for agent, expected_path in desired.items():
            existing = overrides.get(agent)
            if not isinstance(existing, str):
                continue
            if existing == expected_path or os.path.basename(existing).startswith("gshell-wrap-"):
                del overrides[agent]
                changed = True
                sys.stderr.write(f"[OK]    Removed agentCmdOverrides.{agent} (was {existing})\n")
            else:
                sys.stderr.write(f"[OK]    Preserved non-gshell agentCmdOverrides.{agent} = {existing}\n")
    else:
        for agent, path in desired.items():
            existing = overrides.get(agent)
            if existing and not force:
                if os.path.basename(existing).startswith("openshell-wrap-"):
                    sys.stderr.write(
                        f"[OK]    Preserved existing agentCmdOverrides.{agent} = {existing} (currently OpenShell — pass --force to switch to gshell)\n"
                    )
                else:
                    sys.stderr.write(
                        f"[OK]    Preserved existing agentCmdOverrides.{agent} = {existing} (pass --force to overwrite)\n"
                    )
                continue
            if existing != path:
                overrides[agent] = path
                changed = True
                sys.stderr.write(f"[OK]    Set agentCmdOverrides.{agent} = {path}\n")

    if not changed:
        conn.rollback()
        sys.stderr.write("[OK]    Orca agentCmdOverrides already up to date.\n")
        sys.exit(0)

    data["agentCmdOverrides"] = overrides
    new_payload = json.dumps(data, separators=(",", ":"))
    new_hash = hashlib.sha256(new_payload.encode("utf-8")).hexdigest()
    now_ms = int(time.time() * 1000)

    cur.execute(
        """
        UPDATE profile_state_documents
           SET payload = ?,
               revision = ?,
               updated_at = ?,
               content_hash = ?
         WHERE domain = 'settings'
        """,
        (new_payload, int(revision) + 1, now_ms, new_hash),
    )
    conn.commit()
finally:
    conn.close()
PY
}

main() {
  local force=0 skip_if_running=0 uninstall=0 dry_run=0 cfg_dir profile bin_dir db_path=""
  local agents_csv="${GSHELL_AGENTS:-claude,codex,agy,opencode}" agent_list
  bin_dir="${GSHELL_INSTALL_DIR:-$HOME/.local/bin}"

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --db)
        [ "$#" -ge 2 ] || err "setup-orca: --db requires a path"
        db_path="$2"; shift 2 ;;
      --install-dir)
        [ "$#" -ge 2 ] || err "setup-orca: --install-dir requires a path"
        bin_dir="$2"; shift 2 ;;
      --agents)
        [ "$#" -ge 2 ] || err "setup-orca: --agents requires a comma-separated list"
        agents_csv="$2"; shift 2 ;;
      --force)           force=1; shift ;;
      --skip-if-running) skip_if_running=1; shift ;;
      --uninstall)       uninstall=1; shift ;;
      --dry-run)   dry_run=1; shift ;;
      --help|-h)   usage; exit 0 ;;
      *) err "setup-orca: unknown flag '$1' (try --help)" ;;
    esac
  done

  agent_list="$(parse_agents_csv "$agents_csv")"
  cfg_dir="${ORCA_CONFIG_DIR:-$(default_orca_config_dir)}"
  profile="${ORCA_PROFILE:-local-default}"
  if [ -z "$db_path" ]; then
    db_path="${cfg_dir}/profiles/${profile}/profile-state.db"
  fi

  info "Configuring Orca IDE for gshell (db: ${db_path}, agents: ${agent_list})"

  if [ "$uninstall" = "0" ]; then
    local missing=0 agent
    for agent in $agent_list; do
      if [ ! -x "${bin_dir}/gshell-wrap-${agent}" ]; then
        warn "Missing ${bin_dir}/gshell-wrap-${agent}"
        missing=1
      fi
    done
    if [ "$missing" = "1" ]; then
      err "Run 'scripts/setup-gshell.sh' first to install the gshell agent wrappers into ${bin_dir}."
    fi
  fi

  if is_orca_running "$cfg_dir"; then
    warn "Orca IDE is currently running — refusing to edit ${db_path} while WAL is active."
    info "Quit Orca IDE and re-run setup-orca.sh, or paste these paths into Orca Settings -> Agents:"
    local a label
    for a in $agent_list; do
      case "$a" in
        claude)   label="Claude" ;;
        codex)    label="Codex" ;;
        agy)      label="Antigravity" ;;
        opencode) label="OpenCode (opencode2)" ;;
        *)        label="$a" ;;
      esac
      info "  ${label}: ${bin_dir}/gshell-wrap-${a}"
    done
    if [ "$skip_if_running" = "1" ]; then
      info "Skipping Orca DB edit (--skip-if-running); re-run 'make orca' after quitting Orca IDE."
      return 0
    fi
    return 1
  fi

  configure_orca_db "$db_path" "$bin_dir" "$force" "$uninstall" "$dry_run" "$agents_csv"
  if [ "$uninstall" = "1" ]; then
    ok "Orca IDE gshell uninstall complete."
  else
    ok "Orca IDE gshell integration complete."
  fi
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
