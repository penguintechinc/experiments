#!/usr/bin/env bash
#
# setup-hermes.sh — Wire Nous Research Hermes Agent (hermes / hermes-agent) to run
# all operations inside gshell sandboxes on Linux and macOS.
#
# Actions:
#   1. Refresh bundled marketplace (when run from repo) and install harness-hermes plugin.
#   2. Detect the real Hermes executable and back up unmanaged launchers to *.pre-gshell.
#   3. Install Hermes-aware wrappers (gshell-wrap-hermes, ghermes, gshell-wrap-hermes-agent,
#      ghermes-agent) with recursion guard, persistent ~/.hermes dirs & safe workspace guard,
#      reusable --persist gVisor sandbox on Linux, persistent pip/uv/npm caches, Orca env/mounts,
#      Git env, and keychain secret injection.
#   4. Install transparent hermes / hermes-agent shims in --install-dir (unless --no-shim).
#   5. Ensure terminal.backend: local and terminal.container_persistent: true in
#      $HERMES_HOME/config.yaml (unless --skip-config).
#   6. Sync MCP servers into $HERMES_HOME/config.yaml (unless --skip-mcp).
#   7. Add shell aliases block to ~/.bashrc (and ~/.zshrc if present) (unless --skip-aliases).
#   8. Audit existing gateway services and optionally install a sandboxed gateway service
#      (--install-service).
#
# Bash 3.2 compatible.

set -euo pipefail

GREEN='\033[0;32m'; CYAN='\033[0;36m'; YELLOW='\033[1;33m'; RED='\033[0;31m'; NC='\033[0m'
ok()   { printf '%b[OK]%b    %s\n' "$GREEN" "$NC" "$*" >&2; }
info() { printf '%b[INFO]%b  %s\n' "$CYAN" "$NC" "$*" >&2; }
warn() { printf '%b[WARN]%b  %s\n' "$YELLOW" "$NC" "$*" >&2; }
err()  { printf '%b[ERR]%b   %s\n' "$RED" "$NC" "$*" >&2; return 1; }

HERMES_KEYS="OPENROUTER_API_KEY,ANTHROPIC_API_KEY,OPENAI_API_KEY,GEMINI_API_KEY,NOUS_API_KEY,GITHUB_TOKEN"
SHIM_MARKER="# gshell-hermes-shim"
ALIAS_START="# >>> gshell-hermes aliases >>>"
ALIAS_END="# <<< gshell-hermes aliases <<<"
LINUX_SERVICE_NAME="penguintech-hermes-gateway.service"
MACOS_PLIST_LABEL="io.penguintech.hermes-gateway"

usage() {
  cat <<'EOF'
setup-hermes.sh — Configure Hermes Agent to run all operations inside gshell sandboxes

Usage:
  scripts/setup-hermes.sh [options]

Options:
  --install-dir <path>   Destination bin directory (default: ~/.local/bin)
  --config-dir <path>    gshell config directory (default: ~/.config/gshell)
  --hermes-home <path>   Hermes home directory (default: $HERMES_HOME or ~/.hermes)
  --hermes-bin <path>    Explicit path to the real Hermes executable
  --no-shim              Do not replace <install-dir>/hermes{,-agent} with shims
  --skip-config          Do not update terminal.backend in config.yaml
  --skip-mcp             Do not run `gshell mcp sync --agents hermes`
  --skip-aliases         Do not update shell aliases in ~/.bashrc / ~/.zshrc
  --install-service      Install a sandboxed Hermes gateway systemd/launchd service
  --force                Force overwrite of existing custom MCP entries / managed assets
  --uninstall            Restore backups and remove wrappers, aliases, service, and plugin
  --dry-run              Print planned actions without modifying files
  --help, -h             Show usage
EOF
}

sh_sq() {
  printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
}

atomic_install() {
  local mode="$1" src="$2" dst="$3" parent tmp
  parent="$(dirname "$dst")"
  mkdir -p "$parent"
  tmp="$(mktemp "${parent}/.$(basename "$dst").tmp.XXXXXX")"
  if ! cp "$src" "$tmp" || ! chmod "$mode" "$tmp" || ! mv -f "$tmp" "$dst"; then
    rm -f "$tmp"
    err "setup-hermes: failed atomic install to ${dst}" || return 1
  fi
}

write_atomic_content() {
  local mode="$1" dst="$2" parent tmp
  parent="$(dirname "$dst")"
  mkdir -p "$parent"
  tmp="$(mktemp "${parent}/.$(basename "$dst").tmp.XXXXXX")"
  if ! cat > "$tmp" || ! chmod "$mode" "$tmp" || ! mv -f "$tmp" "$dst"; then
    rm -f "$tmp"
    err "setup-hermes: failed writing ${dst}" || return 1
  fi
}

is_managed_shim() {
  local path="$1"
  [ -f "$path" ] && grep -qF "$SHIM_MARKER" "$path" 2>/dev/null
}

is_managed_wrapper() {
  local path="$1"
  [ -f "$path" ] && grep -qF "gshell-wrap-hermes" "$path" 2>/dev/null
}

resolve_gshell_bin() {
  local install_dir="$1"
  if [ -n "${GSHELL_BIN:-}" ]; then
    if [ -x "$GSHELL_BIN" ]; then
      printf '%s\n' "$GSHELL_BIN"
      return 0
    fi
    err "setup-hermes: GSHELL_BIN is not executable: ${GSHELL_BIN}" || return 1
  fi
  if [ -x "${install_dir}/gshell" ]; then
    printf '%s\n' "${install_dir}/gshell"
    return 0
  fi
  if command -v gshell >/dev/null 2>&1; then
    command -v gshell
    return 0
  fi
  err "setup-hermes: gshell binary not found in ${install_dir} or PATH; run 'make -C gshell install' or 'scripts/setup-gshell.sh' first"
}

extract_exec_target() {
  local launcher="$1"
  [ -f "$launcher" ] || return 0
  python3 - "$launcher" <<'PY'
import shlex, sys
path = sys.argv[1]
try:
    with open(path, "r", encoding="utf-8", errors="replace") as fh:
        lines = [ln.strip() for ln in fh.readlines()[:10]]
except OSError:
    sys.exit(0)
if not lines or not lines[0].startswith("#!"):
    sys.exit(0)
for ln in lines[1:]:
    if not ln or ln.startswith("#"):
        continue
    if ln.startswith("exec "):
        try:
            toks = shlex.split(ln[5:])
        except ValueError:
            break
        if toks:
            print(toks[0])
        break
PY
}

detect_real_hermes_bin() {
  local explicit="$1" hermes_home="$2" install_dir="$3"
  local cand exec_target old_ifs="$IFS" dir install_canon dir_canon

  if [ -n "$explicit" ]; then
    if [ -x "$explicit" ]; then
      printf '%s\n' "$explicit"
      return 0
    fi
    err "setup-hermes: --hermes-bin is not executable: ${explicit}" || return 1
  fi

  for cand in \
    "${hermes_home}/hermes-agent/.hermes/bin/hermes" \
    "${hermes_home}/hermes-agent/venv/bin/hermes" \
    "${hermes_home}/hermes-agent/.venv/bin/hermes"; do
    if [ -x "$cand" ] && ! is_managed_shim "$cand"; then
      printf '%s\n' "$cand"
      return 0
    fi
  done

  if [ -f "${install_dir}/hermes.pre-gshell" ]; then
    exec_target="$(extract_exec_target "${install_dir}/hermes.pre-gshell")"
    if [ -n "$exec_target" ] && [ -x "$exec_target" ] \
      && ! is_managed_shim "$exec_target" \
      && ! is_managed_wrapper "$exec_target"; then
      printf '%s\n' "$exec_target"
      return 0
    fi
    if [ -x "${install_dir}/hermes.pre-gshell" ] \
      && ! is_managed_shim "${install_dir}/hermes.pre-gshell" \
      && ! is_managed_wrapper "${install_dir}/hermes.pre-gshell"; then
      printf '%s\n' "${install_dir}/hermes.pre-gshell"
      return 0
    fi
  fi

  install_canon=""
  if [ -d "$install_dir" ]; then
    install_canon="$(cd "$install_dir" 2>/dev/null && pwd -P)"
  fi
  IFS=':'
  for dir in ${PATH:-}; do
    IFS="$old_ifs"
    [ -n "$dir" ] || { IFS=':'; continue; }
    dir_canon=""
    if [ -d "$dir" ]; then
      dir_canon="$(cd "$dir" 2>/dev/null && pwd -P)"
    fi
    if [ -n "$install_canon" ] && [ "$dir_canon" = "$install_canon" ]; then
      IFS=':'
      continue
    fi
    cand="${dir}/hermes"
    if [ -x "$cand" ] && ! is_managed_shim "$cand" && ! is_managed_wrapper "$cand"; then
      printf '%s\n' "$cand"
      return 0
    fi
    IFS=':'
  done
  IFS="$old_ifs"
  printf '\n'
}

backup_original_launcher() {
  local src="$1" bak="$2" dry_run="$3"
  if [ ! -e "$src" ] && [ ! -L "$src" ]; then
    return 0
  fi
  if is_managed_shim "$src"; then
    return 0
  fi
  if [ -e "$bak" ] || [ -L "$bak" ]; then
    info "Existing backup preserved: ${bak}"
    return 0
  fi
  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would back up ${src} -> ${bak}"
    return 0
  fi
  cp -P "$src" "$bak"
  ok "Backed up original launcher: ${src} -> ${bak}"
}

sync_marketplace_and_install_plugin() {
  local repo_root="$1" config_dir="$2" install_dir="$3" gshell_bin="$4" dry_run="$5"
  local mkt_src=""
  if [ -f "${repo_root}/.gshell-plugin/marketplace.json" ] && [ -d "${repo_root}/plugins/harness-hermes" ]; then
    mkt_src="$repo_root"
  fi

  if [ "$dry_run" = "1" ]; then
    if [ -n "$mkt_src" ]; then
      info "[dry-run] Would refresh bundled marketplace ${mkt_src} -> ${config_dir}/marketplace"
    fi
    info "[dry-run] Would run: ${gshell_bin} plugin install harness-hermes --bin-dir ${install_dir}"
    return 0
  fi

  mkdir -p "${config_dir}/tools.d" "${config_dir}/policy.d" "${config_dir}/harnesses.d" "${config_dir}/plugins"
  if [ -n "$mkt_src" ]; then
    mkdir -p "${config_dir}/marketplace"
    rm -rf "${config_dir}/marketplace/.gshell-plugin" "${config_dir}/marketplace/plugins"
    cp -R "${mkt_src}/.gshell-plugin" "${config_dir}/marketplace/.gshell-plugin"
    cp -R "${mkt_src}/plugins" "${config_dir}/marketplace/plugins"
    ok "Refreshed bundled plugin marketplace: ${config_dir}/marketplace"
  fi

  if [ -n "$mkt_src" ]; then
    GSHELL_CONFIG_DIR="$config_dir" GSHELL_BUILTIN_MARKETPLACE_DIR="$mkt_src" \
      "$gshell_bin" plugin install harness-hermes --bin-dir "$install_dir" >/dev/null
  else
    GSHELL_CONFIG_DIR="$config_dir" \
      "$gshell_bin" plugin install harness-hermes --bin-dir "$install_dir" >/dev/null
  fi
  ok "Installed harness-hermes plugin into ${config_dir}"
}

write_hermes_wrapper() {
  local install_dir="$1" config_dir="$2" pinned_real_bin="$3" dry_run="$4"
  local wrap_dst="${install_dir}/gshell-wrap-hermes"
  local shim_dst="${install_dir}/ghermes"
  local sq_install sq_config sq_pinned
  sq_install="$(sh_sq "$install_dir")"
  sq_config="$(sh_sq "$config_dir")"
  sq_pinned="$(sh_sq "$pinned_real_bin")"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would install Hermes wrapper ${wrap_dst} and symlink ${shim_dst} -> gshell-wrap-hermes"
    return 0
  fi

  write_atomic_content 0755 "$wrap_dst" <<EOF
#!/usr/bin/env bash
# Wrapper to run Nous Research Hermes Agent inside a gshell sandbox (all operations isolated).
set -euo pipefail

_INSTALL_DIR=${sq_install}
_CONFIG_DIR=${sq_config}
_PINNED_REAL_HERMES=${sq_pinned}
KEYCHAIN_ENV="\${GSHELL_KEYCHAIN_ENV:-\${_INSTALL_DIR}/gshell-keychain-env}"
GSHELL_BIN="\${GSHELL_BIN:-\${_INSTALL_DIR}/gshell}"
POLICY="\${GSHELL_POLICY:-\${_CONFIG_DIR}/agent-policy.yaml}"

_is_shim_file() {
  [ -f "\$1" ] && grep -qF '${SHIM_MARKER}' "\$1" 2>/dev/null
}

_resolve_real_hermes() {
  local _hh="\$1" _cand="" _dir="" _dir_c="" _inst_c="" _old_ifs="\$IFS"
  if [ -n "\${GSHELL_HERMES_REAL_BIN:-}" ] && [ -x "\$GSHELL_HERMES_REAL_BIN" ] && ! _is_shim_file "\$GSHELL_HERMES_REAL_BIN"; then
    printf '%s\n' "\$GSHELL_HERMES_REAL_BIN"
    return 0
  fi
  for _cand in \
    "\${_hh}/hermes-agent/.hermes/bin/hermes" \
    "\${_hh}/hermes-agent/venv/bin/hermes" \
    "\${_hh}/hermes-agent/.venv/bin/hermes" \
    "\${HOME}/.hermes/hermes-agent/.hermes/bin/hermes" \
    "\${HOME}/.hermes/hermes-agent/venv/bin/hermes" \
    "\${HOME}/.hermes/hermes-agent/.venv/bin/hermes"; do
    if [ -x "\$_cand" ] && ! _is_shim_file "\$_cand"; then
      printf '%s\n' "\$_cand"
      return 0
    fi
  done
  if [ -n "\$_PINNED_REAL_HERMES" ] && [ -x "\$_PINNED_REAL_HERMES" ] && ! _is_shim_file "\$_PINNED_REAL_HERMES"; then
    printf '%s\n' "\$_PINNED_REAL_HERMES"
    return 0
  fi
  if [ -d "\$_INSTALL_DIR" ]; then
    _inst_c="\$(cd "\$_INSTALL_DIR" 2>/dev/null && pwd -P)"
  fi
  IFS=':'
  for _dir in \${PATH:-}; do
    IFS="\$_old_ifs"
    [ -n "\$_dir" ] || { IFS=':'; continue; }
    _dir_c=""
    if [ -d "\$_dir" ]; then
      _dir_c="\$(cd "\$_dir" 2>/dev/null && pwd -P)"
    fi
    if [ -n "\$_inst_c" ] && [ "\$_dir_c" = "\$_inst_c" ]; then
      IFS=':'
      continue
    fi
    _cand="\${_dir}/hermes"
    if [ -x "\$_cand" ] && ! _is_shim_file "\$_cand"; then
      printf '%s\n' "\$_cand"
      return 0
    fi
    IFS=':'
  done
  IFS="\$_old_ifs"
  printf '\n'
}

_hermes_home="\${HERMES_HOME:-\$HOME/.hermes}"
_real_hermes="\$(_resolve_real_hermes "\$_hermes_home")"

# Recursion guard: already inside a gshell sandbox -> invoke real Hermes directly.
if [ "\${GSHELL_SANDBOX:-0}" = "1" ] || [ -n "\${GSHELL_SANDBOX_ID:-}" ]; then
  if [ -z "\$_real_hermes" ]; then
    echo "gshell-wrap-hermes: real hermes binary not found inside sandbox" >&2
    exit 127
  fi
  exec "\$_real_hermes" "\$@"
fi

if [ ! -d "\$_hermes_home" ]; then
  mkdir -p "\$_hermes_home"
  chmod 0700 "\$_hermes_home"
fi
for _hsub in workspace sessions memories skills cron profiles logs sandbox-state/pip sandbox-state/uv sandbox-state/npm sandbox-state/cache; do
  if [ ! -d "\${_hermes_home}/\${_hsub}" ]; then
    mkdir -p "\${_hermes_home}/\${_hsub}"
    chmod 0700 "\${_hermes_home}/\${_hsub}"
  fi
done

_default_hh="\$HOME/.hermes"
_hh_canon="\$(cd "\$_hermes_home" 2>/dev/null && pwd -P)"
_def_canon=""
if [ -d "\$_default_hh" ]; then
  _def_canon="\$(cd "\$_default_hh" 2>/dev/null && pwd -P)"
fi
_home_canon=""
if [ -n "\${HOME:-}" ] && [ -d "\$HOME" ]; then
  _home_canon="\$(cd "\$HOME" 2>/dev/null && pwd -P)"
fi

_extra_args=()
_agent_dot=".hermes"
if [ -n "\$_def_canon" ] && [ "\$_hh_canon" = "\$_def_canon" ]; then
  _agent_dot=".hermes"
elif [ -z "\$_def_canon" ] && [ "\$_hermes_home" = "\$_default_hh" ]; then
  _agent_dot=".hermes"
else
  _agent_dot="\${_hh_canon}:/root/.hermes"
  if [ -d "\${_default_hh}/hermes-agent" ] && [ ! -d "\${_hh_canon}/hermes-agent" ]; then
    _ha_canon="\$(cd "\${_default_hh}/hermes-agent" 2>/dev/null && pwd -P)"
    case "\$_ha_canon" in
      *:*) ;;
      *) _extra_args+=(--mount "\${_ha_canon}:\${_ha_canon}:ro") ;;
    esac
  fi
fi

# Safe \$HOME workdir guard: never mount raw \$HOME or /; route to persistent workspace.
_cwd_canon="\$(pwd -P)"
_eff_workdir="\$_cwd_canon"
if [ "\$_cwd_canon" = "/" ] || { [ -n "\$_home_canon" ] && [ "\$_cwd_canon" = "\$_home_canon" ]; }; then
  _eff_workdir="\${_hh_canon}/workspace"
  _extra_args+=(--workdir "\${_eff_workdir}")
fi

# Persist Hermes home, local terminal backend, and pip/uv/npm caches across runs.
_extra_args+=(
  --env "HERMES_HOME=/root/.hermes"
  --env "TERMINAL_ENV=local"
  --env "UV_CACHE_DIR=/root/.hermes/sandbox-state/uv"
  --env "PIP_CACHE_DIR=/root/.hermes/sandbox-state/pip"
  --env "NPM_CONFIG_CACHE=/root/.hermes/sandbox-state/npm"
)

# Reusable long-lived persistent gVisor sandbox (default ON on Linux; opt out with GSHELL_HERMES_PERSISTENT=0).
_os_lc="\$(uname -s | tr '[:upper:]' '[:lower:]')"
_persist_enabled=0
if [ "\$_os_lc" = "linux" ]; then
  _persist_enabled=1
fi
case "\${GSHELL_HERMES_PERSISTENT:-}" in
  0|[Ff][Aa][Ll][Ss][Ee]|[Nn][Oo]) _persist_enabled=0 ;;
  1|[Tt][Rr][Uu][Ee]|[Yy][Ee][Ss]) _persist_enabled=1 ;;
esac
if [ "\$_persist_enabled" = "1" ]; then
  if [ -n "\${GSHELL_HERMES_SESSION:-}" ]; then
    _session_key="\$GSHELL_HERMES_SESSION"
  else
    _prof="\$(printf '%s' "\${HERMES_PROFILE:-default}" | tr '[:upper:]' '[:lower:]' | tr -cs 'a-z0-9_-' '-' | sed 's/^-*//;s/-*$//')"
    [ -n "\$_prof" ] || _prof="default"
    if command -v sha256sum >/dev/null 2>&1; then
      _ws_hash="\$(printf '%s\0%s' "\$_eff_workdir" "\$_hh_canon" | sha256sum | cut -c1-8)"
    elif command -v shasum >/dev/null 2>&1; then
      _ws_hash="\$(printf '%s\0%s' "\$_eff_workdir" "\$_hh_canon" | shasum -a 256 | cut -c1-8)"
    else
      _ws_hash="\$(python3 -c 'import hashlib,sys; print(hashlib.sha256((sys.argv[1]+"\0"+sys.argv[2]).encode()).hexdigest()[:8])' "\$_eff_workdir" "\$_hh_canon")"
    fi
    _session_key="hermes-\${_prof}-\${_ws_hash}"
  fi
  _extra_args+=(--persist "\${_session_key}")
fi

case "\${GSHELL_MIRROR_WORKDIR:-1}" in
  0|[Ff][Aa][Ll][Ss][Ee]) ;;
  *) _extra_args+=(--mirror-workdir) ;;
esac

if [ -n "\${ORCA_CONFIG_DIR:-}" ]; then
  _orca_cfg="\$ORCA_CONFIG_DIR"
elif [ "\$(uname -s | tr '[:upper:]' '[:lower:]')" = "darwin" ]; then
  _orca_cfg="\$HOME/Library/Application Support/Orca"
else
  _orca_cfg="\$HOME/.config/orca"
fi
_scratch_root=""
if [ -d "\${_orca_cfg}/chat-scratch" ]; then
  _scratch_root="\$(cd "\${_orca_cfg}/chat-scratch" 2>/dev/null && pwd -P)"
fi
_visuals_root=""
if [ -d "\${_orca_cfg}/chat-visuals" ]; then
  _visuals_root="\$(cd "\${_orca_cfg}/chat-visuals" 2>/dev/null && pwd -P)"
fi
_orca_cfg_canon=""
if [ -d "\${_orca_cfg}" ]; then
  _orca_cfg_canon="\$(cd "\${_orca_cfg}" 2>/dev/null && pwd -P)"
fi
if [ -d "\${_orca_cfg}/linux-orca-cli-shim" ]; then
  _orca_shim="\$(cd "\${_orca_cfg}/linux-orca-cli-shim" 2>/dev/null && pwd -P)"
  case "\$_orca_shim" in
    *:*) ;;
    *) _extra_args+=(--mount "\${_orca_shim}:\${_orca_shim}:ro") ;;
  esac
fi
if [ -d /opt/Orca ]; then
  _orca_app="\$(cd /opt/Orca 2>/dev/null && pwd -P)"
  case "\$_orca_app" in
    *:*) ;;
    *) _extra_args+=(--mount "\${_orca_app}:\${_orca_app}:ro") ;;
  esac
fi
for _orca_sub in claude-hook-plugin claude-agent-view; do
  if [ -d "\${_orca_cfg}/\${_orca_sub}" ]; then
    _orca_sub_dir="\$(cd "\${_orca_cfg}/\${_orca_sub}" 2>/dev/null && pwd -P)"
    case "\$_orca_sub_dir" in
      *:*) ;;
      *) _extra_args+=(--mount "\${_orca_sub_dir}:\${_orca_sub_dir}:ro") ;;
    esac
  fi
done
for _orca_var in \
  ORCA_CLI_COMMAND \
  ORCA_CLI_BIN_DIR \
  ORCA_APP_VERSION \
  ORCA_WORKTREE_ID \
  ORCA_WORKSPACE_ID \
  ORCA_WORKSPACE_ROOT \
  ORCA_PROJECT_GROUP_ID \
  ORCA_WORKTREE_PATH \
  ORCA_ROOT_PATH \
  ORCA_REPO_PATH \
  ORCA_CHAT_SCRATCH_DIR \
  ORCA_CHAT_VISUALS_DIR \
  ORCA_CLAUDE_HOOK_PLUGIN_DIR \
  ORCA_CLAUDE_AGENT_VIEW_PLUGIN_DIR \
  ORCA_TAB_ID \
  ORCA_PANE_KEY \
  ORCA_AGENT_PANE \
  ORCA_IMAGE_PROTOCOL \
  TERM_PROGRAM; do
  if [ -n "\${!_orca_var:-}" ]; then
    _extra_args+=(--env-from "\$_orca_var")
  fi
done

if [ -n "\${HOME:-}" ] && [ -d "\$HOME" ]; then
  _home_canon="\$(cd "\$HOME" 2>/dev/null && pwd -P)"
fi
_mounted_dirs=" "
_add_dir_mount() {
  local _raw="\$1" _mode="\${2:-rw}" _cand="" _allow=0 _rel=""
  [ -n "\$_raw" ] || return 0
  if [ -f "\$_raw" ] && [ ! -d "\$_raw" ]; then
    _raw="\$(dirname "\$_raw")"
  fi
  if [ -d "\$_raw" ]; then
    _cand="\$(cd "\$_raw" 2>/dev/null && pwd -P)"
  fi
  [ -n "\$_cand" ] || return 0
  case "\$_cand" in
    *:*) return 0 ;;
  esac
  if [ -n "\$_scratch_root" ] && [ "\$_cand" != "\$_scratch_root" ]; then
    case "\$_cand" in
      "\${_scratch_root}/"*) _allow=1 ;;
    esac
  fi
  if [ "\$_allow" = "0" ] && [ -n "\$_visuals_root" ] && [ "\$_cand" != "\$_visuals_root" ]; then
    case "\$_cand" in
      "\${_visuals_root}/"*) _allow=1 ;;
    esac
  fi
  if [ "\$_allow" = "0" ] && [ "\$_mode" = "ro" ] && [ -n "\$_orca_cfg_canon" ] && [ "\$_cand" != "\$_orca_cfg_canon" ]; then
    case "\$_cand" in
      "\${_orca_cfg_canon}/"*) _allow=1 ;;
    esac
  fi
  if [ "\$_allow" = "0" ] && [ -n "\$_home_canon" ]; then
    case "\$_cand" in
      "\${_home_canon}/"*)
        _rel="\${_cand#"\${_home_canon}/"}"
        case "\$_rel" in
          .*|"") ;;
          *) _allow=1 ;;
        esac
        ;;
    esac
  fi
  [ "\$_allow" = "1" ] || return 0
  case "\$_mounted_dirs" in
    *" \${_cand} "*) ;;
    *)
      _mounted_dirs="\${_mounted_dirs}\${_cand} "
      _extra_args+=(--mount "\${_cand}:\${_cand}:\${_mode}")
      ;;
  esac
}
for _orca_ws_var in ORCA_WORKSPACE_ID ORCA_WORKTREE_ID; do
  _orca_ws_val="\${!_orca_ws_var:-}"
  case "\$_orca_ws_val" in
    *::/*) _add_dir_mount "\${_orca_ws_val#*::}" rw ;;
  esac
done
for _orca_path_var in \
  ORCA_WORKSPACE_ROOT \
  ORCA_WORKTREE_PATH \
  ORCA_ROOT_PATH \
  ORCA_REPO_PATH \
  ORCA_CHAT_SCRATCH_DIR \
  ORCA_CHAT_VISUALS_DIR; do
  _add_dir_mount "\${!_orca_path_var:-}" rw
done
for _orca_plug_var in ORCA_CLAUDE_HOOK_PLUGIN_DIR ORCA_CLAUDE_AGENT_VIEW_PLUGIN_DIR; do
  _add_dir_mount "\${!_orca_plug_var:-}" ro
done
if [ "\$#" -gt 0 ]; then
  _expect_dir_mode=""
  for _arg in "\$@"; do
    if [ -n "\$_expect_dir_mode" ]; then
      _add_dir_mount "\$_arg" "\$_expect_dir_mode"
      _expect_dir_mode=""
      continue
    fi
    case "\$_arg" in
      --) break ;;
      --add-dir|-add-dir) _expect_dir_mode="rw" ;;
      --add-dir=*|-add-dir=*) _add_dir_mount "\${_arg#*=}" rw ;;
      --plugin-dir|--mcp-config|--settings|--system-prompt-file|--append-system-prompt-file) _expect_dir_mode="ro" ;;
      --plugin-dir=*|--mcp-config=*|--settings=*|--system-prompt-file=*|--append-system-prompt-file=*) _add_dir_mount "\${_arg#*=}" ro ;;
    esac
  done
fi

_is_orca_bot=0
if [ -n "\${ORCA_BOT_TOOLS_TOKEN:-}" ]; then
  _is_orca_bot=1
else
  _check_bot_session_file() {
    local _base="\$1" _sid="\$2" _sf=""
    [ -n "\$_base" ] && [ -n "\$_sid" ] || return 1
    case "\$_sid" in
      */*|*\\*|*..*) return 1 ;;
    esac
    _sf="\${_base}/orca-sessions/\${_sid}.json"
    [ -f "\$_sf" ] || return 1
    grep -Eq '"orcaBot"[[:space:]]*:[[:space:]]*("1"|true)' "\$_sf" 2>/dev/null
  }
  _hermes_base="\${HERMES_HOME:-\${HOME:+\${HOME}/.hermes}}"
  _agy_base="\${ANTIGRAVITY_APP_DATA_DIR:-\${HOME:+\${HOME}/.gemini/antigravity-cli}}"
  if _check_bot_session_file "\$_hermes_base" "\${HERMES_SESSION_ID:-}" \
    || _check_bot_session_file "\$_hermes_base" "\${HERMES_SESSION_CHAT_ID:-}" \
    || _check_bot_session_file "\$_agy_base" "\${ANTIGRAVITY_CONVERSATION_ID:-}"; then
    _is_orca_bot=1
  fi
fi
if [ "\$_is_orca_bot" = "1" ]; then
  _extra_args+=(--orca-bot)
  for _bot_var in \
    ORCA_AGENT_SESSION_ID \
    ORCA_STRUCTURED_SESSION \
    ORCA_SHARED_TOOL_PROCESS_PROVIDER \
    ORCA_ACP_DIRECT_MCP_AGENT \
    ORCA_RUNTIME_SOURCE_ID \
    ORCA_RUNTIME_SOURCE_INCARNATION \
    ORCA_RUNTIME_SOURCE_PROFILE_PATH \
    CLAUDE_CODE_PLUGIN_DIRS \
    ORCA_CLAUDE_INJECTED_CONFIG_DIR \
    ORCA_CLAUDE_CONFIG_DIR \
    ORCA_CODEX_HOME \
    ORCA_OPENCODE_CONFIG_DIR; do
    if [ -n "\${!_bot_var:-}" ]; then
      _extra_args+=(--env-from "\$_bot_var")
    fi
  done
  if [ -n "\${ORCA_SHARED_TOOL_PROCESS_PROVIDER:-}" ] && [ -n "\${ORCA_AGENT_SESSION_TOOL_TOKEN:-}" ]; then
    _extra_args+=(--env-from ORCA_AGENT_SESSION_TOOL_TOKEN)
  fi
  for _bot_dir_var in \
    ORCA_CLAUDE_INJECTED_CONFIG_DIR \
    ORCA_CLAUDE_CONFIG_DIR \
    ORCA_CODEX_HOME \
    ORCA_OPENCODE_CONFIG_DIR; do
    _add_dir_mount "\${!_bot_dir_var:-}" ro
  done
  if [ -n "\${CLAUDE_CODE_PLUGIN_DIRS:-}" ]; then
    _old_ifs="\$IFS"
    IFS=':'
    for _pdir in \$CLAUDE_CODE_PLUGIN_DIRS; do
      _add_dir_mount "\$_pdir" ro
    done
    IFS="\$_old_ifs"
  fi
  if [ -d "\${_orca_cfg}/skills" ]; then
    _add_dir_mount "\${_orca_cfg}/skills" ro
  fi
fi

if command -v git >/dev/null 2>&1; then
  if _git_name="\$(git config user.name 2>/dev/null)" && [ -n "\$_git_name" ]; then
    _extra_args+=(--env "GIT_AUTHOR_NAME=\${_git_name}" --env "GIT_COMMITTER_NAME=\${_git_name}")
  fi
  if _git_email="\$(git config user.email 2>/dev/null)" && [ -n "\$_git_email" ]; then
    _extra_args+=(--env "GIT_AUTHOR_EMAIL=\${_git_email}" --env "GIT_COMMITTER_EMAIL=\${_git_email}")
  fi
fi
case "\${GSHELL_FORWARD_GH_TOKEN:-0}" in
  1|[Tt][Rr][Uu][Ee])
    _gh_token="\${GH_TOKEN:-\${GITHUB_TOKEN:-}}"
    if [ -z "\$_gh_token" ] && command -v gh >/dev/null 2>&1; then
      if _gh_out="\$(gh auth token 2>/dev/null)" && [ -n "\$_gh_out" ]; then
        _gh_token="\$_gh_out"
      fi
    fi
    if [ -n "\$_gh_token" ]; then
      export GH_TOKEN="\$_gh_token"
      _extra_args+=(--env-from GH_TOKEN)
    fi
    ;;
esac
case "\${GSHELL_DEBUG:-0}" in
  1|[Tt][Rr][Uu][Ee]) _extra_args+=(--debug) ;;
esac

_guest_cmd="\${_real_hermes:-hermes}"
if [ -x "\$KEYCHAIN_ENV" ]; then
  exec "\$KEYCHAIN_ENV" --keys "${HERMES_KEYS}" -- "\$GSHELL_BIN" run --policy "\$POLICY" --agent hermes --agent-dot "\$_agent_dot" \${_extra_args[@]+"\${_extra_args[@]}"} -- "\$_guest_cmd" "\$@"
fi
exec "\$GSHELL_BIN" run --policy "\$POLICY" --agent hermes --agent-dot "\$_agent_dot" \${_extra_args[@]+"\${_extra_args[@]}"} -- "\$_guest_cmd" "\$@"
EOF
  ln -sfn "gshell-wrap-hermes" "$shim_dst"
  ok "Installed Hermes wrapper: ${wrap_dst} (symlink: ${shim_dst})"
}

write_hermes_agent_wrapper() {
  local install_dir="$1" pinned_real_bin="$2" dry_run="$3"
  local wrap_dst="${install_dir}/gshell-wrap-hermes-agent"
  local shim_dst="${install_dir}/ghermes-agent"
  local sq_install sq_pinned
  sq_install="$(sh_sq "$install_dir")"
  sq_pinned="$(sh_sq "$pinned_real_bin")"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would install hermes-agent wrapper ${wrap_dst} and symlink ${shim_dst} -> gshell-wrap-hermes-agent"
    return 0
  fi

  write_atomic_content 0755 "$wrap_dst" <<EOF
#!/usr/bin/env bash
# Wrapper for hermes-agent (--run-module run_agent) running inside gshell.
set -euo pipefail

_INSTALL_DIR=${sq_install}
_PINNED_REAL_HERMES=${sq_pinned}
_is_shim_file() {
  [ -f "\$1" ] && grep -qF '${SHIM_MARKER}' "\$1" 2>/dev/null
}

if [ "\${GSHELL_SANDBOX:-0}" = "1" ] || [ -n "\${GSHELL_SANDBOX_ID:-}" ]; then
  _hh="\${HERMES_HOME:-\$HOME/.hermes}"
  _real=""
  for _cand in \
    "\${GSHELL_HERMES_REAL_BIN:-}" \
    "\${_hh}/hermes-agent/.hermes/bin/hermes" \
    "\${_hh}/hermes-agent/venv/bin/hermes" \
    "\${_hh}/hermes-agent/.venv/bin/hermes" \
    "\${HOME}/.hermes/hermes-agent/.hermes/bin/hermes" \
    "\$_PINNED_REAL_HERMES"; do
    if [ -n "\$_cand" ] && [ -x "\$_cand" ] && ! _is_shim_file "\$_cand"; then
      _real="\$_cand"
      break
    fi
  done
  if [ -n "\$_real" ]; then
    exec "\$_real" --run-module run_agent "\$@"
  fi
  if [ -x "\${_INSTALL_DIR}/hermes-agent.pre-gshell" ] && ! _is_shim_file "\${_INSTALL_DIR}/hermes-agent.pre-gshell"; then
    exec "\${_INSTALL_DIR}/hermes-agent.pre-gshell" "\$@"
  fi
  echo "gshell-wrap-hermes-agent: real hermes binary not found inside sandbox" >&2
  exit 127
fi

exec "\${_INSTALL_DIR}/gshell-wrap-hermes" --run-module run_agent "\$@"
EOF
  ln -sfn "gshell-wrap-hermes-agent" "$shim_dst"
  ok "Installed hermes-agent wrapper: ${wrap_dst} (symlink: ${shim_dst})"
}

write_hermes_shims() {
  local install_dir="$1" pinned_real_bin="$2" dry_run="$3"
  local h_dst="${install_dir}/hermes"
  local ha_dst="${install_dir}/hermes-agent"
  local sq_install sq_pinned
  sq_install="$(sh_sq "$install_dir")"
  sq_pinned="$(sh_sq "$pinned_real_bin")"

  backup_original_launcher "$h_dst" "${install_dir}/hermes.pre-gshell" "$dry_run"
  backup_original_launcher "$ha_dst" "${install_dir}/hermes-agent.pre-gshell" "$dry_run"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would install managed shims ${h_dst} and ${ha_dst}"
    return 0
  fi

  write_atomic_content 0755 "$h_dst" <<EOF
#!/usr/bin/env bash
${SHIM_MARKER}
set -euo pipefail
_INSTALL_DIR=${sq_install}
_PINNED_REAL_HERMES=${sq_pinned}
if [ "\${GSHELL_SANDBOX:-0}" = "1" ] || [ -n "\${GSHELL_SANDBOX_ID:-}" ]; then
  _hh="\${HERMES_HOME:-\$HOME/.hermes}"
  for _cand in \
    "\${GSHELL_HERMES_REAL_BIN:-}" \
    "\${_hh}/hermes-agent/.hermes/bin/hermes" \
    "\${_hh}/hermes-agent/venv/bin/hermes" \
    "\${_hh}/hermes-agent/.venv/bin/hermes" \
    "\${HOME}/.hermes/hermes-agent/.hermes/bin/hermes" \
    "\$_PINNED_REAL_HERMES"; do
    if [ -n "\$_cand" ] && [ -x "\$_cand" ] && ! grep -qF '${SHIM_MARKER}' "\$_cand" 2>/dev/null; then
      exec "\$_cand" "\$@"
    fi
  done
  echo "hermes: real hermes binary not found inside sandbox" >&2
  exit 127
fi
exec "\${_INSTALL_DIR}/gshell-wrap-hermes" "\$@"
EOF

  write_atomic_content 0755 "$ha_dst" <<EOF
#!/usr/bin/env bash
${SHIM_MARKER}
set -euo pipefail
_INSTALL_DIR=${sq_install}
_PINNED_REAL_HERMES=${sq_pinned}
if [ "\${GSHELL_SANDBOX:-0}" = "1" ] || [ -n "\${GSHELL_SANDBOX_ID:-}" ]; then
  _hh="\${HERMES_HOME:-\$HOME/.hermes}"
  for _cand in \
    "\${GSHELL_HERMES_REAL_BIN:-}" \
    "\${_hh}/hermes-agent/.hermes/bin/hermes" \
    "\${_hh}/hermes-agent/venv/bin/hermes" \
    "\${_hh}/hermes-agent/.venv/bin/hermes" \
    "\${HOME}/.hermes/hermes-agent/.hermes/bin/hermes" \
    "\$_PINNED_REAL_HERMES"; do
    if [ -n "\$_cand" ] && [ -x "\$_cand" ] && ! grep -qF '${SHIM_MARKER}' "\$_cand" 2>/dev/null; then
      exec "\$_cand" --run-module run_agent "\$@"
    fi
  done
  echo "hermes-agent: real hermes binary not found inside sandbox" >&2
  exit 127
fi
exec "\${_INSTALL_DIR}/gshell-wrap-hermes-agent" "\$@"
EOF
  ok "Installed transparent Hermes shims: ${h_dst}, ${ha_dst}"
}

update_hermes_config_terminal() {
  local hermes_home="$1" dry_run="$2"
  local cfg_path="${hermes_home}/config.yaml"
  local status=""

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would ensure persistent dirs under ${hermes_home} and set terminal.backend: local, terminal.container_persistent: true in ${cfg_path}"
    return 0
  fi

  if [ ! -d "$hermes_home" ]; then
    mkdir -p "$hermes_home"
    chmod 0700 "$hermes_home"
  fi
  local sub
  for sub in workspace sessions memories skills cron profiles logs sandbox-state/pip sandbox-state/uv sandbox-state/npm sandbox-state/cache; do
    if [ ! -d "${hermes_home}/${sub}" ]; then
      mkdir -p "${hermes_home}/${sub}"
      chmod 0700 "${hermes_home}/${sub}"
    fi
  done

  if [ ! -f "$cfg_path" ]; then
    write_atomic_content 0600 "$cfg_path" <<'EOF'
terminal:
  backend: local
  container_persistent: true
EOF
    ok "Created ${cfg_path} with terminal.backend: local and terminal.container_persistent: true"
    return 0
  fi

  local tmp_out
  tmp_out="$(mktemp "${hermes_home}/.config.yaml.tmp.XXXXXX")"
  status="$(python3 - "$cfg_path" "$tmp_out" <<'PY'
import re, sys

src, dst = sys.argv[1], sys.argv[2]
with open(src, "r", encoding="utf-8") as fh:
    lines = fh.readlines()

eol = "\n"
for ln in lines:
    if ln.endswith("\r\n"):
        eol = "\r\n"
        break

term_idx = None
for i, ln in enumerate(lines):
    if ln and ln[0] not in (" ", "\t", "#", "\r", "\n"):
        no_eol = ln.rstrip("\r\n")
        if re.match(r"^terminal\s*:(?:\s|$)", no_eol):
            term_idx = i
            break

changed = False
if term_idx is None:
    if lines and not lines[-1].endswith(("\n", "\r")):
        lines[-1] = lines[-1] + eol
    if lines and lines[-1].strip() != "":
        lines.append(eol)
    lines.append(f"terminal:{eol}")
    lines.append(f"  backend: local{eol}")
    lines.append(f"  container_persistent: true{eol}")
    changed = True
else:
    header_no_eol = lines[term_idx].rstrip("\r\n")
    m_inline = re.match(r"^terminal\s*:\s*(\{\s*\}|null|~)\s*(#.*)?$", header_no_eol)
    if m_inline:
        comment = f" {m_inline.group(2)}" if m_inline.group(2) else ""
        lines[term_idx] = f"terminal:{comment}{eol}"
        lines.insert(term_idx + 1, f"  container_persistent: true{eol}")
        lines.insert(term_idx + 1, f"  backend: local{eol}")
        changed = True
    else:
        end_idx = len(lines)
        backend_idx = None
        persist_idx = None
        child_indent = "  "
        for j in range(term_idx + 1, len(lines)):
            ln = lines[j]
            stripped = ln.strip()
            if not stripped or stripped.startswith("#"):
                continue
            if ln[0] not in (" ", "\t"):
                end_idx = j
                break
            ind_len = len(ln) - len(ln.lstrip(" \t"))
            if backend_idx is None and persist_idx is None:
                child_indent = ln[:ind_len]
            if re.match(r"^[ \t]+backend\s*:", ln):
                backend_idx = j
            elif re.match(r"^[ \t]+container_persistent\s*:", ln):
                persist_idx = j
        if backend_idx is not None:
            cur_no_eol = lines[backend_idx].rstrip("\r\n")
            m_b = re.match(r"^([ \t]+backend\s*:\s*)([^#\r\n]*?)([ \t]*#.*)?$", cur_no_eol)
            if m_b:
                cur_val = m_b.group(2).strip().strip('"').strip("'")
                comment = m_b.group(3) or ""
                if cur_val != "local":
                    lines[backend_idx] = f"{m_b.group(1)}local{comment}{eol}"
                    changed = True
        else:
            lines.insert(term_idx + 1, f"{child_indent}backend: local{eol}")
            if persist_idx is not None:
                persist_idx += 1
            changed = True
        if persist_idx is not None:
            cur_no_eol = lines[persist_idx].rstrip("\r\n")
            m_p = re.match(r"^([ \t]+container_persistent\s*:\s*)([^#\r\n]*?)([ \t]*#.*)?$", cur_no_eol)
            if m_p:
                cur_val = m_p.group(2).strip().strip('"').strip("'").lower()
                comment = m_p.group(3) or ""
                if cur_val != "true":
                    lines[persist_idx] = f"{m_p.group(1)}true{comment}{eol}"
                    changed = True
        else:
            insert_at = (backend_idx + 1) if backend_idx is not None else (term_idx + 2)
            lines.insert(insert_at, f"{child_indent}container_persistent: true{eol}")
            changed = True

if changed:
    with open(dst, "w", encoding="utf-8") as fh:
        fh.writelines(lines)
    print("changed")
else:
    print("unchanged")
PY
)"

  if [ "$status" = "changed" ]; then
    local backup
    backup="${cfg_path}.pre-gshell.$(date +%s).bak"
    cp -p "$cfg_path" "$backup"
    ok "Backed up Hermes config: ${backup}"
    mv -f "$tmp_out" "$cfg_path"
    ok "Updated terminal.backend: local and terminal.container_persistent: true in ${cfg_path}"
  else
    rm -f "$tmp_out"
    ok "Hermes config already sets terminal.backend: local and terminal.container_persistent: true (${cfg_path})"
  fi
}

audit_hermes_env_file() {
  local hermes_home="$1"
  local env_path="${hermes_home}/.env"
  [ -f "$env_path" ] || return 0
  # Inspect only TERMINAL_ENV key; never print secret values from .env.
  local mismatch=""
  mismatch="$(python3 - "$env_path" <<'PY'
import sys
with open(sys.argv[1], "r", encoding="utf-8", errors="replace") as fh:
    for raw in fh:
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("TERMINAL_ENV="):
            val = line.split("=", 1)[1].strip().strip('"').strip("'")
            if val and val != "local":
                print("1")
                sys.exit(0)
PY
)"
  if [ "$mismatch" = "1" ]; then
    warn "${env_path} defines TERMINAL_ENV with a non-local value; gshell-wrap-hermes overrides TERMINAL_ENV=local inside the sandbox"
  fi
}

update_shell_aliases() {
  local install_dir="$1" uninstall="$2" dry_run="$3"
  local rc_files=("$HOME/.bashrc")
  if [ -f "$HOME/.zshrc" ]; then
    rc_files+=("$HOME/.zshrc")
  fi
  local rc=""
  for rc in "${rc_files[@]}"; do
    if [ "$uninstall" = "1" ]; then
      if [ ! -f "$rc" ]; then
        continue
      fi
      if [ "$dry_run" = "1" ]; then
        info "[dry-run] Would remove gshell-hermes aliases block from ${rc}"
        continue
      fi
      python3 - "$rc" "$ALIAS_START" "$ALIAS_END" <<'PY'
import sys
path, start, end = sys.argv[1], sys.argv[2], sys.argv[3]
with open(path, "r", encoding="utf-8") as fh:
    lines = fh.readlines()
out = []
skip = False
for ln in lines:
    s = ln.strip()
    if s == start:
        skip = True
        continue
    if s == end:
        skip = False
        continue
    if not skip:
        out.append(ln)
if out != lines:
    with open(path, "w", encoding="utf-8") as fh:
        fh.writelines(out)
PY
      ok "Removed gshell-hermes aliases from ${rc}"
    else
      if [ "$dry_run" = "1" ]; then
        info "[dry-run] Would update gshell-hermes aliases block in ${rc}"
        continue
      fi
      mkdir -p "$(dirname "$rc")"
      [ -f "$rc" ] || : > "$rc"
      python3 - "$rc" "$ALIAS_START" "$ALIAS_END" "$install_dir" <<'PY'
import sys
path, start, end, inst = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
esc = inst.replace("'", "'\\''")
block = [
    f"{start}\n",
    f"alias ghermes='{esc}/gshell-wrap-hermes'\n",
    f"alias gs-hermes='{esc}/gshell-wrap-hermes'\n",
    f"alias ghermes-agent='{esc}/gshell-wrap-hermes-agent'\n",
    f"alias hermes='{esc}/gshell-wrap-hermes'\n",
    f"alias hermes-agent='{esc}/gshell-wrap-hermes-agent'\n",
    f"{end}\n",
]
with open(path, "r", encoding="utf-8") as fh:
    lines = fh.readlines()
out = []
skip = False
for ln in lines:
    s = ln.strip()
    if s == start:
        skip = True
        continue
    if s == end:
        skip = False
        continue
    if not skip:
        out.append(ln)
if out and not out[-1].endswith("\n"):
    out[-1] += "\n"
if out and out[-1].strip() != "":
    out.append("\n")
out.extend(block)
with open(path, "w", encoding="utf-8") as fh:
    fh.writelines(out)
PY
      ok "Updated gshell-hermes aliases in ${rc}"
    fi
  done
}

audit_gateway_services() {
  local install_dir="$1" os="$2"
  local svc="" exec_line=""
  if [ "$os" = "Linux" ]; then
    for svc in \
      "$HOME/.config/systemd/user/hermes-gateway.service" \
      "$HOME/.config/systemd/user/hermes.service"; do
      [ -f "$svc" ] || continue
      exec_line="$(grep -m1 '^ExecStart=' "$svc" 2>/dev/null || printf '')"
      case "$exec_line" in
        *"${install_dir}/hermes"*|*"gshell-wrap-hermes"*) ;;
        "") ;;
        *) warn "Existing service ${svc} may bypass gshell (${exec_line}); consider replacing with --install-service" ;;
      esac
    done
  elif [ "$os" = "Darwin" ]; then
    if [ -d "$HOME/Library/LaunchAgents" ]; then
      for svc in "$HOME/Library/LaunchAgents/"*hermes*.plist; do
        [ -f "$svc" ] || continue
        case "$svc" in
          *"${MACOS_PLIST_LABEL}.plist") continue ;;
        esac
        if ! grep -qF "gshell-wrap-hermes" "$svc" 2>/dev/null && ! grep -qF "${install_dir}/hermes" "$svc" 2>/dev/null; then
          warn "Existing LaunchAgent ${svc} may bypass gshell; consider replacing with --install-service"
        fi
      done
    fi
  fi
}

install_gateway_service() {
  local install_dir="$1" os="$2" hermes_home="$3" dry_run="$4"
  local gw_workdir="${hermes_home}/workspace"
  if [ "$os" = "Linux" ]; then
    local unit_dir="$HOME/.config/systemd/user"
    local unit_path="${unit_dir}/${LINUX_SERVICE_NAME}"
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would write systemd user service ${unit_path} (WorkingDirectory=${gw_workdir})"
      return 0
    fi
    if [ ! -d "$gw_workdir" ]; then
      mkdir -p "$gw_workdir"
      chmod 0700 "$gw_workdir"
    fi
    write_atomic_content 0644 "$unit_path" <<EOF
[Unit]
Description=PenguinTech Sandboxed Hermes Agent Gateway
After=network.target penguintech-gshelld.service
Wants=penguintech-gshelld.service

[Service]
Type=simple
WorkingDirectory=${gw_workdir}
Environment=GSHELL_HERMES_SESSION=hermes-gateway
ExecStart=${install_dir}/gshell-wrap-hermes gateway start
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
EOF
    if command -v systemctl >/dev/null 2>&1 && [ -n "${XDG_RUNTIME_DIR:-}" ] && [ -S "${XDG_RUNTIME_DIR}/bus" ]; then
      systemctl --user daemon-reload
    fi
    ok "Installed sandboxed Hermes gateway systemd user unit: ${unit_path}"
  elif [ "$os" = "Darwin" ]; then
    local la_dir="$HOME/Library/LaunchAgents"
    local plist_path="${la_dir}/${MACOS_PLIST_LABEL}.plist"
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would write LaunchAgent ${plist_path} (WorkingDirectory=${gw_workdir})"
      return 0
    fi
    if [ ! -d "$gw_workdir" ]; then
      mkdir -p "$gw_workdir"
      chmod 0700 "$gw_workdir"
    fi
    write_atomic_content 0644 "$plist_path" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>${MACOS_PLIST_LABEL}</string>
  <key>WorkingDirectory</key>
  <string>${gw_workdir}</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>GSHELL_HERMES_SESSION</key>
    <string>hermes-gateway</string>
  </dict>
  <key>ProgramArguments</key>
  <array>
    <string>${install_dir}/gshell-wrap-hermes</string>
    <string>gateway</string>
    <string>start</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
</dict>
</plist>
EOF
    ok "Installed sandboxed Hermes gateway LaunchAgent: ${plist_path}"
  else
    warn "Gateway service installation is only supported on Linux (systemd) and macOS (launchd)"
  fi
}

remove_gateway_service() {
  local os="$1" dry_run="$2"
  if [ "$os" = "Linux" ]; then
    local unit_path="$HOME/.config/systemd/user/${LINUX_SERVICE_NAME}"
    if [ -f "$unit_path" ]; then
      if [ "$dry_run" = "1" ]; then
        info "[dry-run] Would remove ${unit_path}"
      else
        rm -f "$unit_path"
        if command -v systemctl >/dev/null 2>&1 && [ -n "${XDG_RUNTIME_DIR:-}" ] && [ -S "${XDG_RUNTIME_DIR}/bus" ]; then
          systemctl --user daemon-reload
        fi
        ok "Removed ${unit_path}"
      fi
    fi
  elif [ "$os" = "Darwin" ]; then
    local plist_path="$HOME/Library/LaunchAgents/${MACOS_PLIST_LABEL}.plist"
    if [ -f "$plist_path" ]; then
      if [ "$dry_run" = "1" ]; then
        info "[dry-run] Would remove ${plist_path}"
      else
        rm -f "$plist_path"
        ok "Removed ${plist_path}"
      fi
    fi
  fi
}

uninstall_hermes() {
  local install_dir="$1" config_dir="$2" os="$3" dry_run="$4"
  local name="" dst="" bak="" gshell_bin=""
  for name in hermes hermes-agent; do
    dst="${install_dir}/${name}"
    bak="${install_dir}/${name}.pre-gshell"
    if is_managed_shim "$dst"; then
      if [ "$dry_run" = "1" ]; then
        if [ -e "$bak" ] || [ -L "$bak" ]; then
          info "[dry-run] Would restore ${bak} -> ${dst}"
        else
          info "[dry-run] Would remove managed shim ${dst}"
        fi
      else
        if [ -e "$bak" ] || [ -L "$bak" ]; then
          mv -f "$bak" "$dst"
          ok "Restored original launcher: ${dst}"
        else
          rm -f "$dst"
          ok "Removed managed shim: ${dst}"
        fi
      fi
    fi
  done

  for name in gshell-wrap-hermes ghermes gshell-wrap-hermes-agent ghermes-agent; do
    dst="${install_dir}/${name}"
    if [ -e "$dst" ] || [ -L "$dst" ]; then
      if [ "$dry_run" = "1" ]; then
        info "[dry-run] Would remove ${dst}"
      else
        rm -f "$dst"
        ok "Removed ${dst}"
      fi
    fi
  done

  update_shell_aliases "$install_dir" 1 "$dry_run"
  remove_gateway_service "$os" "$dry_run"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would uninstall harness-hermes plugin from ${config_dir}"
    return 0
  fi

  if [ -x "${GSHELL_BIN:-${install_dir}/gshell}" ]; then
    gshell_bin="${GSHELL_BIN:-${install_dir}/gshell}"
  elif command -v gshell >/dev/null 2>&1; then
    gshell_bin="$(command -v gshell)"
  fi
  if [ -n "$gshell_bin" ] && [ -f "${config_dir}/harnesses.d/30-plugin-harness-hermes.yaml" ]; then
    GSHELL_CONFIG_DIR="$config_dir" "$gshell_bin" plugin uninstall harness-hermes --bin-dir "$install_dir" >/dev/null
    ok "Uninstalled harness-hermes plugin"
  fi
}

main() {
  local repo_root install_dir config_dir hermes_home hermes_bin="" os
  local no_shim=0 skip_config=0 skip_mcp=0 skip_aliases=0 install_service=0 force=0 uninstall=0 dry_run=0
  local gshell_bin="" real_hermes=""

  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  install_dir="${GSHELL_INSTALL_DIR:-$HOME/.local/bin}"
  config_dir="${GSHELL_CONFIG_DIR:-$HOME/.config/gshell}"
  hermes_home="${HERMES_HOME:-$HOME/.hermes}"
  os="$(uname -s)"

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --install-dir)
        [ "$#" -ge 2 ] || err "setup-hermes: --install-dir requires a path"
        install_dir="$2"; shift 2 ;;
      --config-dir)
        [ "$#" -ge 2 ] || err "setup-hermes: --config-dir requires a path"
        config_dir="$2"; shift 2 ;;
      --hermes-home)
        [ "$#" -ge 2 ] || err "setup-hermes: --hermes-home requires a path"
        hermes_home="$2"; shift 2 ;;
      --hermes-bin)
        [ "$#" -ge 2 ] || err "setup-hermes: --hermes-bin requires a path"
        hermes_bin="$2"; shift 2 ;;
      --no-shim)         no_shim=1; shift ;;
      --skip-config)     skip_config=1; shift ;;
      --skip-mcp)        skip_mcp=1; shift ;;
      --skip-aliases)    skip_aliases=1; shift ;;
      --install-service) install_service=1; shift ;;
      --force)           force=1; shift ;;
      --uninstall)       uninstall=1; shift ;;
      --dry-run)         dry_run=1; shift ;;
      --help|-h)         usage; exit 0 ;;
      *) err "setup-hermes: unknown flag '$1' (try --help)" ;;
    esac
  done

  if [ "$uninstall" = "1" ]; then
    uninstall_hermes "$install_dir" "$config_dir" "$os" "$dry_run"
    ok "Hermes gshell integration uninstalled."
    exit 0
  fi

  gshell_bin="$(resolve_gshell_bin "$install_dir")"
  real_hermes="$(detect_real_hermes_bin "$hermes_bin" "$hermes_home" "$install_dir")"
  if [ -n "$real_hermes" ]; then
    ok "Detected real Hermes executable: ${real_hermes}"
  else
    warn "Real Hermes executable not detected yet; wrappers will resolve it dynamically at launch"
  fi

  sync_marketplace_and_install_plugin "$repo_root" "$config_dir" "$install_dir" "$gshell_bin" "$dry_run"
  write_hermes_wrapper "$install_dir" "$config_dir" "$real_hermes" "$dry_run"
  write_hermes_agent_wrapper "$install_dir" "$real_hermes" "$dry_run"
  if [ "$no_shim" = "0" ]; then
    write_hermes_shims "$install_dir" "$real_hermes" "$dry_run"
  else
    info "Skipping transparent hermes/hermes-agent shims (--no-shim)"
  fi

  if [ "$skip_config" = "0" ]; then
    update_hermes_config_terminal "$hermes_home" "$dry_run"
    audit_hermes_env_file "$hermes_home"
  else
    info "Skipping Hermes config.yaml update (--skip-config)"
  fi

  if [ "$skip_mcp" = "0" ]; then
    local hh_norm def_norm
    hh_norm="${hermes_home%/}"
    def_norm="${HOME%/}/.hermes"
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would run: ${gshell_bin} mcp sync --agents hermes$([ "$force" = "1" ] && printf ' --force' || true)"
    elif [ "$hh_norm" = "$def_norm" ]; then
      local sync_args=(mcp sync --agents hermes)
      if [ "$force" = "1" ]; then
        sync_args+=(--force)
      fi
      GSHELL_CONFIG_DIR="$config_dir" "$gshell_bin" "${sync_args[@]}" >/dev/null
      ok "Synced MCP servers into ${hermes_home}/config.yaml"
    else
      local hh_base hh_parent
      hh_base="$(basename "$hh_norm")"
      hh_parent="$(dirname "$hh_norm")"
      if [ "$hh_base" = ".hermes" ]; then
        local sync_args=(mcp sync --agents hermes)
        if [ "$force" = "1" ]; then
          sync_args+=(--force)
        fi
        HOME="$hh_parent" GSHELL_CONFIG_DIR="$config_dir" "$gshell_bin" "${sync_args[@]}" >/dev/null
        ok "Synced MCP servers into ${hermes_home}/config.yaml"
      else
        info "Custom --hermes-home (${hermes_home}) does not end in /.hermes; run 'gshell mcp sync --agents hermes' with HOME set or merge mcp_servers manually"
      fi
    fi
  else
    info "Skipping MCP sync (--skip-mcp)"
  fi

  if [ "$skip_aliases" = "0" ]; then
    update_shell_aliases "$install_dir" 0 "$dry_run"
  else
    info "Skipping shell alias update (--skip-aliases)"
  fi

  audit_gateway_services "$install_dir" "$os"
  if [ "$install_service" = "1" ]; then
    install_gateway_service "$install_dir" "$os" "$hermes_home" "$dry_run"
  fi

  ok "Hermes Agent is configured to run inside gshell sandboxes."
}

main "$@"
