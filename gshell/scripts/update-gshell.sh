#!/usr/bin/env bash
#
# update-gshell.sh — One-command post-update refresh for gshell + gVisor + Orca IDE.
#
# Steps:
#   1. Refresh release binaries, configs, wrappers, g<agent> shims, and gshelld via setup-gshell.sh
#      (auto-skips gVisor download when runsc/sentrydarwin is already installed).
#   2. On Linux, check `gshell doctor --json` for Ubuntu AppArmor unprivileged userns restrictions
#      and install the targeted profile via `sudo scripts/install-apparmor-ubuntu.sh` if needed.
#   3. Run `test/live-sandbox-test.sh` for each selected agent (default: claude,codex,agy).
#   4. Update Orca IDE `agentCmdOverrides` via `setup-orca.sh --force --skip-if-running`.
#   5. Install the Orca plugin via `setup-orca-plugin.sh --skip-if-not-running` (needs Orca running).
#      Step 4 needs Orca closed and step 5 needs it running, so one run usually skips one of them;
#      the final line says which, and the command to finish it.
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
update-gshell.sh — Refresh gshell, check AppArmor, verify agents live, and wire Orca IDE

Usage:
  scripts/update-gshell.sh [options]

Options:
  --profile <name>     Org profile passed to setup-gshell.sh (default: penguintech)
  --agents <csv>       Comma-separated agents to verify and wire (default: claude,codex,agy,opencode)
  --install-dir <dir>  Binary install directory (default: ~/.local/bin)
  --config-dir <dir>   Config directory (default: ~/.config/gshell)
  --skip-apparmor      Skip Ubuntu AppArmor userns check/install
  --skip-live          Skip test/live-sandbox-test.sh runs
  --skip-orca          Skip scripts/setup-orca.sh wiring
  --skip-orca-plugin   Skip the Orca plugin install (scripts/setup-orca-plugin.sh)
  --dry-run            Print planned steps without modifying the host
  --help, -h           Show usage
EOF
}

parse_agents_csv() {
  local raw="$1" old_ifs="$IFS" item norm out=""
  [ -n "$raw" ] || err "update-gshell: --agents requires a non-empty list" || return 1
  IFS=','
  for item in $raw; do
    IFS="$old_ifs"
    item="$(printf '%s' "$item" | tr '[:upper:]' '[:lower:]' | tr -d '[:space:]')"
    case "$item" in
      claude|codex|agy|opencode) norm="$item" ;;
      antigravity) norm="agy" ;;
      *) err "update-gshell: unknown agent '$item' (expected claude, codex, agy, antigravity, or opencode)" || return 1 ;;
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

main() {
  local repo_root profile install_dir config_dir agents_csv
  local skip_apparmor=0 skip_live=0 skip_orca=0 skip_orca_plugin=0 dry_run=0
  local agent_list host_os orca_skipped=0 plugin_skipped=0 plugin_missing=0 orca_log plugin_log

  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  profile="${GSHELL_PROFILE:-penguintech}"
  agents_csv="${GSHELL_UPDATE_AGENTS:-claude,codex,agy,opencode}"
  install_dir="${GSHELL_INSTALL_DIR:-$HOME/.local/bin}"
  config_dir="${GSHELL_CONFIG_DIR:-$HOME/.config/gshell}"
  host_os="$(uname -s)"

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --profile)
        [ "$#" -ge 2 ] || err "update-gshell: --profile requires a value"
        profile="$2"; shift 2 ;;
      --agents)
        [ "$#" -ge 2 ] || err "update-gshell: --agents requires a value"
        agents_csv="$2"; shift 2 ;;
      --install-dir)
        [ "$#" -ge 2 ] || err "update-gshell: --install-dir requires a path"
        install_dir="$2"; shift 2 ;;
      --config-dir)
        [ "$#" -ge 2 ] || err "update-gshell: --config-dir requires a path"
        config_dir="$2"; shift 2 ;;
      --skip-apparmor) skip_apparmor=1; shift ;;
      --skip-live)     skip_live=1; shift ;;
      --skip-orca)     skip_orca=1; shift ;;
      --skip-orca-plugin) skip_orca_plugin=1; shift ;;
      --dry-run)       dry_run=1; shift ;;
      --help|-h)       usage; exit 0 ;;
      *) err "update-gshell: unknown flag '$1' (try --help)" ;;
    esac
  done

  agent_list="$(parse_agents_csv "$agents_csv")"
  export GSHELL_INSTALL_DIR="$install_dir"
  export GSHELL_CONFIG_DIR="$config_dir"

  # 1. Refresh binaries, configs, wrappers, shims, and daemon via setup-gshell.sh.
  local setup_args=(
    --profile "$profile"
    --force-config
    --skip-rootfs
    --skip-searxng
  )
  if [ "$host_os" = "Linux" ] && [ -x "${install_dir}/runsc" ]; then
    setup_args+=(--skip-gvisor)
  elif [ "$host_os" = "Darwin" ] && [ -x "${install_dir}/sentrydarwin" ]; then
    setup_args+=(--skip-gvisor)
  fi
  # The plugin step runs once, at the end of this script (step 5), not inside setup-gshell.sh.
  setup_args+=(--skip-orca-plugin)
  if [ "$dry_run" = "1" ]; then
    setup_args+=(--dry-run)
    info "[dry-run] Would run: bash ${repo_root}/scripts/setup-gshell.sh ${setup_args[*]}"
  else
    info "Step 1/5: Refreshing gshell via setup-gshell.sh..."
    bash "${repo_root}/scripts/setup-gshell.sh" "${setup_args[@]}"
  fi

  # 2. On Linux, check and install the scoped Ubuntu AppArmor userns profile if needed.
  if [ "$skip_apparmor" = "0" ] && [ "$host_os" = "Linux" ]; then
    local need_apparmor=0 doc_json=""
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would check '${install_dir}/gshell doctor --json' for userns_ok/apparmor_restricts_userns"
      info "[dry-run] If blocked, would run: sudo bash ${repo_root}/scripts/install-apparmor-ubuntu.sh --install-dir ${install_dir}"
    elif [ -x "${install_dir}/gshell" ]; then
      doc_json="$("${install_dir}/gshell" doctor --json 2>/dev/null || true)"
      if [ -n "$doc_json" ] && python3 - "$doc_json" <<'PY'
import json, sys
try:
    d = json.loads(sys.argv[1])
except Exception:
    sys.exit(1)
sys.exit(0 if d.get("userns_ok") is False and d.get("apparmor_restricts_userns") is True else 1)
PY
      then
        need_apparmor=1
      fi
      if [ "$need_apparmor" = "1" ]; then
        warn "Ubuntu AppArmor is restricting unprivileged user namespaces for ${install_dir}."
        if [ -t 0 ] && command -v sudo >/dev/null 2>&1; then
          info "Step 2/5: Installing scoped AppArmor profile (requires sudo)..."
          sudo bash "${repo_root}/scripts/install-apparmor-ubuntu.sh" --install-dir "$install_dir"
        else
          err "AppArmor blocks rootless userns for ${install_dir}. Run interactively: sudo ${repo_root}/scripts/install-apparmor-ubuntu.sh --install-dir ${install_dir}"
        fi
      else
        ok "Step 2/5: Rootless user namespaces available (no AppArmor update needed)."
      fi
    fi
  else
    info "Step 2/5: Skipping AppArmor check."
  fi

  # 3. Verify each selected agent live under gVisor.
  if [ "$skip_live" = "0" ]; then
    local a
    for a in $agent_list; do
      if [ "$dry_run" = "1" ]; then
        info "[dry-run] Would run: bash ${repo_root}/test/live-sandbox-test.sh --agent ${a}"
      else
        info "Step 3/5: Verifying agent '${a}' live..."
        bash "${repo_root}/test/live-sandbox-test.sh" --agent "$a"
      fi
    done
  else
    info "Step 3/5: Skipping live sandbox checks (--skip-live)."
  fi

  # 4. Update Orca IDE agentCmdOverrides (cleanly skips if Orca is open).
  if [ "$skip_orca" = "0" ]; then
    local orca_args=(
      --install-dir "$install_dir"
      --agents "$agents_csv"
      --force
      --skip-if-running
    )
    if [ "$dry_run" = "1" ]; then
      orca_args+=(--dry-run)
      info "[dry-run] Would run: bash ${repo_root}/scripts/setup-orca.sh ${orca_args[*]}"
    else
      info "Step 4/5: Wiring Orca IDE for agents (${agent_list})..."
      orca_log="$(mktemp)"
      bash "${repo_root}/scripts/setup-orca.sh" "${orca_args[@]}" 2>&1 | tee "$orca_log"
      if grep -q "Skipping Orca DB edit" "$orca_log"; then
        orca_skipped=1
      fi
      rm -f "$orca_log"
    fi
  else
    info "Step 4/5: Skipping Orca IDE wiring (--skip-orca)."
  fi

  # 5. Install the Orca plugin last. It needs Orca running, so it skips cleanly otherwise.
  if [ "$skip_orca_plugin" = "0" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would run: bash ${repo_root}/scripts/setup-orca-plugin.sh --skip-if-not-running"
    else
      info "Step 5/5: Installing Orca plugin (skipped if Orca is not running)..."
      plugin_log="$(mktemp)"
      if ! bash "${repo_root}/scripts/setup-orca-plugin.sh" --skip-if-not-running 2>&1 | tee "$plugin_log"; then
        warn "Orca plugin install failed; the gshell update itself is complete. Retry with: make orca-plugin"
      fi
      if grep -q "Orca plugin install skipped" "$plugin_log"; then
        plugin_skipped=1
      fi
      if grep -q "plugin not present, skipped" "$plugin_log"; then
        plugin_missing=1
      fi
      rm -f "$plugin_log"
    fi
  else
    info "Step 5/5: Skipping Orca plugin install (--skip-orca-plugin)."
  fi

  ok "gshell update complete."
  if [ "$orca_skipped" = "1" ]; then
    warn "Skipped Orca agent wiring because Orca is running: quit Orca, then run: make orca"
  fi
  if [ "$plugin_skipped" = "1" ]; then
    warn "Skipped Orca plugin install (see the message above): start Orca, then run: make orca-plugin"
  fi
  if [ "$plugin_missing" = "1" ]; then
    warn "Orca plugin is not built yet (nothing in integrations/orca-plugin); no plugin was installed."
  fi
  if [ "$dry_run" = "0" ] && [ -x "${install_dir}/gshell" ]; then
    local outdated_count=""
    outdated_count="$("${install_dir}/gshell" upgrade --dry-run --json 2>/dev/null | python3 -I -c '
import json, sys
try:
    d = json.load(sys.stdin)
except Exception:
    sys.exit(1)
n = d.get("outdated_count")
print(n if isinstance(n, int) else "")
' 2>/dev/null || true)"
    if [ -n "$outdated_count" ] && [ "$outdated_count" -gt 0 ] 2>/dev/null; then
      info "${outdated_count} running sandbox(es) are using an older gshell-guest build. Click 'Upgrade outdated' in Orca's gVisor Sandboxes panel, or run: gshell upgrade --restart-sessions (or 'gshell upgrade' to inspect)."
    fi
  fi
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
