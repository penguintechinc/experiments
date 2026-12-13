#!/usr/bin/env bash
#
# setup-orca.sh — Optional setup for Orca IDE + wiring OpenShell sandbox wrappers
# (openshell-wrap-{claude,codex,agy,opencode}) into Orca's per-provider agentCmdOverrides.
#
# Safety guarantees:
# - Never modifies profile-state.db while Orca is running (checks orcad.lock / SingletonLock).
# - Always creates a timestamped backup of profile-state.db before editing.
# - Preserves any existing non-empty agentCmdOverrides unless --force is passed.
# - Recomputes profile_state_documents.content_hash (SHA256) and increments revision.
#
# Environment variables:
#   ORCA_CONFIG_DIR        Orca config root (default: ~/.config/orca on Linux,
#                          ~/Library/Application Support/Orca on macOS)
#   ORCA_PROFILE           Profile name (default: local-default)
#   OPENSHELL_INSTALL_DIR  Directory containing openshell-wrap-* (default: ~/.local/bin)
#
# Flags:
#   --force     Overwrite existing non-empty agentCmdOverrides entries
#   --dry-run   Print planned actions without modifying profile-state.db
#   --help      Show usage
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
setup-orca.sh — Configure Orca IDE to use OpenShell agent sandbox wrappers

Usage:
  scripts/setup-orca.sh [--force] [--dry-run] [--help]

Environment:
  ORCA_CONFIG_DIR        Orca config directory (auto-detected by OS)
  ORCA_PROFILE           Orca profile directory name (default: local-default)
  OPENSHELL_INSTALL_DIR  Directory containing openshell-wrap-* (default: ~/.local/bin)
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
  local cfg_dir="$1" lock_pid=""
  if [ -L "${cfg_dir}/SingletonLock" ]; then
    local target
    target="$(readlink "${cfg_dir}/SingletonLock" 2>/dev/null || true)"
    lock_pid="${target##*-}"
    if [ -n "$lock_pid" ] && kill -0 "$lock_pid" 2>/dev/null; then
      return 0
    fi
  fi
  if [ -f "${cfg_dir}/orcad.lock" ]; then
    lock_pid="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d.get("pid",""))' "${cfg_dir}/orcad.lock" 2>/dev/null || true)"
    if [ -n "$lock_pid" ] && kill -0 "$lock_pid" 2>/dev/null; then
      return 0
    fi
  fi
  return 1
}

# configure_orca_db <db_path> <bin_dir> <force> <dry_run>
configure_orca_db() {
  local db="$1" bin_dir="$2" force="$3" dry_run="$4" backup
  [ -f "$db" ] || err "setup-orca: profile database not found at ${db} (launch Orca once to initialize it)" || return 1

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would back up ${db} and set agentCmdOverrides in domain='settings':"
    info "[dry-run]   claude      -> ${bin_dir}/openshell-wrap-claude"
    info "[dry-run]   codex       -> ${bin_dir}/openshell-wrap-codex"
    info "[dry-run]   antigravity -> ${bin_dir}/openshell-wrap-agy"
    info "[dry-run]   opencode    -> ${bin_dir}/openshell-wrap-opencode"
    return 0
  fi

  backup="${db}.pre-openshell.$(date +%s).bak"
  cp -p "$db" "$backup"
  ok "Backed up profile database: ${backup}"

  python3 - "$db" "$bin_dir" "$force" <<'PY'
import hashlib
import json
import sqlite3
import sys
import time

db_path, bin_dir, force_str = sys.argv[1], sys.argv[2], sys.argv[3]
force = force_str == "1"

desired = {
    "claude": f"{bin_dir}/openshell-wrap-claude",
    "codex": f"{bin_dir}/openshell-wrap-codex",
    "antigravity": f"{bin_dir}/openshell-wrap-agy",
    "opencode": f"{bin_dir}/openshell-wrap-opencode",
}

conn = sqlite3.connect(db_path, timeout=5.0)
try:
    cur = conn.cursor()
    row = cur.execute(
        "SELECT payload, revision FROM profile_state_documents WHERE domain = 'settings'"
    ).fetchone()
    if row is None:
        sys.stderr.write("setup-orca: no 'settings' row in profile_state_documents\n")
        sys.exit(1)

    payload_str, revision = row
    data = json.loads(payload_str)
    overrides = data.get("agentCmdOverrides")
    if not isinstance(overrides, dict):
        overrides = {}

    changed = False
    for agent, path in desired.items():
        existing = overrides.get(agent)
        if existing and not force:
            sys.stderr.write(f"[OK]    Preserved existing agentCmdOverrides.{agent} = {existing} (pass --force to overwrite)\n")
            continue
        if existing != path:
            overrides[agent] = path
            changed = True
            sys.stderr.write(f"[OK]    Set agentCmdOverrides.{agent} = {path}\n")

    if not changed:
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

# install_orca_latest <dry_run> — download & install latest Orca IDE release from stablyai/orca.
install_orca_latest() {
  local dry_run="$1" os arch tag ver asset url tmp_dir pkg
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  arch="$(uname -m)"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would fetch latest stablyai/orca release for ${os}/${arch} and install it"
    return 0
  fi

  info "Fetching latest stablyai/orca release metadata..."
  tag="$(curl -fsSL https://api.github.com/repos/stablyai/orca/releases/latest \
    | python3 -c 'import json,sys; print(json.load(sys.stdin)["tag_name"])')"
  ver="${tag#v}"
  [ -n "$ver" ] || err "setup-orca: could not determine latest stablyai/orca release version" || return 1

  tmp_dir="$(mktemp -d)"
  # shellcheck disable=SC2064
  trap "rm -rf '$tmp_dir'" RETURN

  case "$os" in
    linux)
      if command -v dpkg >/dev/null 2>&1; then
        case "$arch" in
          x86_64|amd64)  asset="orca-ide_${ver}_amd64.deb" ;;
          aarch64|arm64) asset="orca-ide_${ver}_arm64.deb" ;;
          *) err "setup-orca: unsupported Linux arch '${arch}'" || return 1 ;;
        esac
        url="https://github.com/stablyai/orca/releases/download/${tag}/${asset}"
        pkg="${tmp_dir}/${asset}"
        info "Downloading ${asset}..."
        curl -fLsS --retry 3 --max-redirs 5 -o "$pkg" "$url"
        if [ -t 0 ] && command -v sudo >/dev/null 2>&1; then
          sudo apt-get install -y "$pkg"
          ok "Installed Orca IDE ${tag} (${asset})"
        else
          err "setup-orca: sudo required to install ${pkg}; run interactively or install manually from ${url}" || return 1
        fi
      elif command -v dnf >/dev/null 2>&1; then
        case "$arch" in
          x86_64|amd64)  asset="orca-ide-${ver}.x86_64.rpm" ;;
          aarch64|arm64) asset="orca-ide-${ver}.aarch64.rpm" ;;
          *) err "setup-orca: unsupported Linux arch '${arch}'" || return 1 ;;
        esac
        url="https://github.com/stablyai/orca/releases/download/${tag}/${asset}"
        pkg="${tmp_dir}/${asset}"
        info "Downloading ${asset}..."
        curl -fLsS --retry 3 --max-redirs 5 -o "$pkg" "$url"
        if [ -t 0 ] && command -v sudo >/dev/null 2>&1; then
          sudo dnf install -y "$pkg"
          ok "Installed Orca IDE ${tag} (${asset})"
        else
          err "setup-orca: sudo required to install ${pkg}; run interactively or install manually from ${url}" || return 1
        fi
      else
        err "setup-orca: unsupported Linux package manager; download Orca from https://github.com/stablyai/orca/releases/tag/${tag}" || return 1
      fi
      ;;
    darwin)
      if command -v brew >/dev/null 2>&1; then
        info "Installing Orca IDE via Homebrew..."
        brew install --cask stablyai/tap/orca
        ok "Installed Orca IDE via Homebrew"
      else
        case "$arch" in
          arm64|aarch64) asset="Orca-${ver}-arm64-mac.zip" ;;
          x86_64|amd64)  asset="Orca-${ver}-mac.zip" ;;
          *) err "setup-orca: unsupported macOS arch '${arch}'" || return 1 ;;
        esac
        url="https://github.com/stablyai/orca/releases/download/${tag}/${asset}"
        pkg="${tmp_dir}/${asset}"
        info "Downloading ${asset}..."
        curl -fLsS --retry 3 --max-redirs 5 -o "$pkg" "$url"
        unzip -q "$pkg" -d /Applications
        ok "Installed Orca IDE ${tag} to /Applications/Orca.app"
      fi
      ;;
    *)
      err "setup-orca: unsupported OS '${os}'" || return 1
      ;;
  esac
}

main() {
  local force=0 dry_run=0 cfg_dir profile bin_dir db_path
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --force)   force=1 ;;
      --dry-run) dry_run=1 ;;
      --help|-h) usage; exit 0 ;;
      *) err "setup-orca: unknown flag '$1' (try --help)" ;;
    esac
    shift
  done

  cfg_dir="${ORCA_CONFIG_DIR:-$(default_orca_config_dir)}"
  profile="${ORCA_PROFILE:-local-default}"
  bin_dir="${OPENSHELL_INSTALL_DIR:-$HOME/.local/bin}"
  db_path="${cfg_dir}/profiles/${profile}/profile-state.db"

  info "Configuring Orca IDE (profile: ${profile})"

  # 1. Check Orca installation (install latest from stablyai/orca if missing)
  if command -v orca >/dev/null 2>&1 || [ -d /opt/Orca ] || [ -d /Applications/Orca.app ]; then
    ok "Orca IDE installation detected"
  else
    warn "Orca IDE not detected — installing latest release from stablyai/orca..."
    install_orca_latest "$dry_run"
  fi

  # 2. Check OpenShell wrappers
  local missing=0 agent
  for agent in claude codex agy opencode; do
    if [ ! -x "${bin_dir}/openshell-wrap-${agent}" ]; then
      warn "Missing ${bin_dir}/openshell-wrap-${agent}"
      missing=1
    fi
  done
  if [ "$missing" = "1" ]; then
    err "Run 'make openshell' first to install the OpenShell agent wrappers into ${bin_dir}."
  fi

  # 3. Refuse to touch profile-state.db while Orca is running
  if is_orca_running "$cfg_dir"; then
    warn "Orca IDE is currently running — refusing to edit ${db_path} while WAL is active."
    info "Either quit Orca IDE and re-run 'make orca', or paste these in Orca Settings -> Agents:"
    info "  Claude:      ${bin_dir}/openshell-wrap-claude"
    info "  Codex:       ${bin_dir}/openshell-wrap-codex"
    info "  Antigravity: ${bin_dir}/openshell-wrap-agy"
    info "  OpenCode:    ${bin_dir}/openshell-wrap-opencode"
    return 1
  fi

  # 4. Update profile-state.db atomically with backup
  configure_orca_db "$db_path" "$bin_dir" "$force" "$dry_run"
  ok "Orca IDE OpenShell integration complete."
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
