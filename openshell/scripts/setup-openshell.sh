#!/usr/bin/env bash
#
# setup-openshell.sh — install pinned NVIDIA OpenShell (CLI, gateway, and VM driver)
# and verify/configure host VMM prerequisites (KVM/QEMU/libkrun on Linux, Hypervisor.framework
# on Apple Silicon macOS) for sandboxed AI agents.
#
# Version and per-platform sha256 are constants below (source:
# https://github.com/ai-openshell/openshell/releases/download/v0.1.12/openshell-checksums-sha256.txt
# and openshell-gateway-checksums-sha256.txt). Downloads go to a NEW empty temp dir, are verified
# with sha256sum -c (or shasum -a 256 -c), and only then are binaries installed to
# $OPENSHELL_INSTALL_DIR (default ~/.local/bin). A mismatch aborts loudly and installs nothing.
#
# Environment variables:
#   OPENSHELL_INSTALL_DIR   Destination bin dir (default: ~/.local/bin)
#   OPENSHELL_CONFIG_DIR    Destination config dir (default: ~/.config/openshell)
#   OPENSHELL_ASSET_DIR     Directory containing pre-downloaded release tarballs (offline/tests);
#                           files are still verified against the pinned sha256s.
#
# Flags:
#   --skip-vmm-deps         Skip installing/configuring host VMM packages (KVM/QEMU/libkrun)
#   --skip-service          Skip installing/starting systemd (Linux) or launchd (macOS) service
#   --skip-aliases          Skip adding os-claude/os-codex/os-agy shell aliases
#   --force-config          Overwrite existing agent-policy.yaml / gateway.toml in OPENSHELL_CONFIG_DIR
#   --dry-run               Print planned actions without downloading or modifying the host
#   --help                  Show usage
#
# Bash 3.2 compatible.

set -euo pipefail

OPENSHELL_VERSION="0.1.12"
OPENSHELL_REPO="ai-openshell/openshell"
OPENSHELL_BASE_URL="https://github.com/${OPENSHELL_REPO}/releases/download/v${OPENSHELL_VERSION}"

# Pinned SHA256 checksums for v0.1.12 release tarballs.
# CLI (openshell)
SHA256_CLI_LINUX_AMD64="c7a405a031cd2900d04a6489980a01653b6adac003b821dba0d5cc0e46240b5d"
SHA256_CLI_LINUX_ARM64="8eb74835466f39ca82d053462441680704b858410eacc42a9d5d9b735ea9f6bd"
SHA256_CLI_DARWIN_ARM64="d0d13a5a7b8e7b6d9d2a51ea626325c5fbb4f061b01b822d45310346c2677041"

# Gateway (openshell-gateway)
SHA256_GATEWAY_LINUX_AMD64="7bc66d05fce1f374f5d1b3a03b85ffb3feeb89a90c3caec60fed597b7577b6b5"
SHA256_GATEWAY_LINUX_ARM64="bff0f1361bcf15a30f87785aff6ae8882ed9a087662b0a57edb7fd008fdc1599"
SHA256_GATEWAY_DARWIN_ARM64="5b38d9f77a8ed0eee448dea8d2266dae0f4bbc880f6769e7604bf595c93ef6cc"

# VMM Compute Driver (openshell-driver-vm — libkrun/KVM & QEMU microVMs)
SHA256_VM_LINUX_AMD64="df6795e74153642dfcb41b4ea385029c9eff74f82f0acfc24cdd0f340a72fa46"
SHA256_VM_LINUX_ARM64="be0f8bf2e8372c045631424a1254cd7f22259cb6dc2a7f4c768cd0dd2ddf9e13"
SHA256_VM_DARWIN_ARM64="f1c11371e44e00e1597b40b822dfb88ef1939ec04836a08e0e515d2700f22788"

GREEN='\033[0;32m'; CYAN='\033[0;36m'; YELLOW='\033[1;33m'; RED='\033[0;31m'; NC='\033[0m'
ok()   { printf '%b[OK]%b    %s\n' "$GREEN" "$NC" "$*" >&2; }
info() { printf '%b[INFO]%b  %s\n' "$CYAN" "$NC" "$*" >&2; }
warn() { printf '%b[WARN]%b  %s\n' "$YELLOW" "$NC" "$*" >&2; }
err()  { printf '%b[ERR]%b   %s\n' "$RED" "$NC" "$*" >&2; return 1; }

usage() {
  cat <<EOF
setup-openshell.sh — Install NVIDIA OpenShell v${OPENSHELL_VERSION} and configure VMMs for agents

Usage:
  scripts/setup-openshell.sh [--skip-vmm-deps] [--skip-service] [--skip-aliases] [--force-config] [--dry-run] [--help]

Environment:
  OPENSHELL_INSTALL_DIR   Install directory for binaries (default: ~/.local/bin)
  OPENSHELL_CONFIG_DIR    Install directory for agent policy (default: ~/.config/openshell)
  OPENSHELL_ASSET_DIR     Use local tarballs from this dir instead of downloading (still sha256-verified)
EOF
}

# detect_platform — map uname output to canonical os-arch (linux-amd64, linux-arm64, darwin-arm64).
detect_platform() {
  local os arch
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  arch="$(uname -m)"
  case "$arch" in
    x86_64|amd64) arch="amd64" ;;
    aarch64|arm64) arch="arm64" ;;
  esac
  echo "${os}-${arch}"
}

# asset_name <component> <platform> — print the release tarball filename for component + platform.
asset_name() {
  local comp="$1" platform="$2"
  case "${comp}:${platform}" in
    cli:linux-amd64)       echo "openshell-x86_64-unknown-linux-musl.tar.gz" ;;
    cli:linux-arm64)       echo "openshell-aarch64-unknown-linux-musl.tar.gz" ;;
    cli:darwin-arm64)      echo "openshell-aarch64-apple-darwin.tar.gz" ;;
    gateway:linux-amd64)   echo "openshell-gateway-x86_64-unknown-linux-gnu.tar.gz" ;;
    gateway:linux-arm64)   echo "openshell-gateway-aarch64-unknown-linux-gnu.tar.gz" ;;
    gateway:darwin-arm64)  echo "openshell-gateway-aarch64-apple-darwin.tar.gz" ;;
    driver-vm:linux-amd64) echo "openshell-driver-vm-x86_64-unknown-linux-gnu.tar.gz" ;;
    driver-vm:linux-arm64) echo "openshell-driver-vm-aarch64-unknown-linux-gnu.tar.gz" ;;
    driver-vm:darwin-arm64) echo "openshell-driver-vm-aarch64-apple-darwin.tar.gz" ;;
    *) err "setup-openshell: unsupported component/platform '${comp}:${platform}'" ;;
  esac
}

# binary_name <component> — print the expected executable name inside the tarball.
binary_name() {
  case "$1" in
    cli)       echo "openshell" ;;
    gateway)   echo "openshell-gateway" ;;
    driver-vm) echo "openshell-driver-vm" ;;
    *) err "setup-openshell: unknown component '$1'" ;;
  esac
}

# pinned_sha <component> <platform> — print pinned sha256 or fail for unsupported platform.
pinned_sha() {
  local comp="$1" platform="$2"
  case "${comp}:${platform}" in
    cli:linux-amd64)        echo "$SHA256_CLI_LINUX_AMD64" ;;
    cli:linux-arm64)        echo "$SHA256_CLI_LINUX_ARM64" ;;
    cli:darwin-arm64)       echo "$SHA256_CLI_DARWIN_ARM64" ;;
    gateway:linux-amd64)    echo "$SHA256_GATEWAY_LINUX_AMD64" ;;
    gateway:linux-arm64)    echo "$SHA256_GATEWAY_LINUX_ARM64" ;;
    gateway:darwin-arm64)   echo "$SHA256_GATEWAY_DARWIN_ARM64" ;;
    driver-vm:linux-amd64)  echo "$SHA256_VM_LINUX_AMD64" ;;
    driver-vm:linux-arm64)  echo "$SHA256_VM_LINUX_ARM64" ;;
    driver-vm:darwin-arm64) echo "$SHA256_VM_DARWIN_ARM64" ;;
    *) err "setup-openshell: unsupported platform '${platform}' for '${comp}'" ;;
  esac
}

# verify_sha256 <file> <expected_sha> — portable sha256 check (Linux sha256sum or macOS shasum).
verify_sha256() {
  local file="$1" sha="$2"
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s  %s\n' "$sha" "$file" | sha256sum -c - >&2
  elif command -v shasum >/dev/null 2>&1; then
    printf '%s  %s\n' "$sha" "$file" | shasum -a 256 -c - >&2
  else
    err "setup-openshell: neither sha256sum nor shasum found"
  fi
}

# verify_and_install <tarball> <sha256> <binary_name> <dest_dir> — verify sha256, extract, install.
verify_and_install() {
  local tarball="$1" sha="$2" bin="$3" dest="$4" work found
  work="$(mktemp -d)"
  # shellcheck disable=SC2064
  trap "rm -rf '$work'" RETURN

  if ! verify_sha256 "$tarball" "$sha"; then
    err "setup-openshell: CHECKSUM MISMATCH for $tarball — nothing installed" || return 1
  fi

  tar -xzf "$tarball" -C "$work"
  found="$(find "$work" -maxdepth 3 -type f -name "$bin" | head -n 1)"
  if [ -z "$found" ]; then
    err "setup-openshell: binary '$bin' missing in tarball $tarball" || return 1
  fi

  mkdir -p "$dest"
  install -m 0755 "$found" "$dest/$bin"
  ok "Installed $dest/$bin (v${OPENSHELL_VERSION}, sha256 verified)"
}

# setup_vmm_linux — verify/install KVM, QEMU, and libkrun prerequisites for agent microVMs on Linux.
setup_vmm_linux() {
  local dry_run="$1" arch qemu_bin
  arch="$(uname -m)"
  case "$arch" in
    x86_64|amd64) qemu_bin="qemu-system-x86_64" ;;
    aarch64|arm64) qemu_bin="qemu-system-aarch64" ;;
    *) qemu_bin="qemu-system-${arch}" ;;
  esac

  info "Checking Linux VMM prerequisites (KVM, QEMU, libkrun)..."

  # 1. KVM hardware virtualization
  if [ -e /dev/kvm ]; then
    if [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
      ok "/dev/kvm is present and accessible"
    else
      warn "/dev/kvm exists but is not read/write for user '${USER:-$(id -un)}'"
      if [ "$dry_run" = "1" ]; then
        info "[dry-run] Would add user to 'kvm' group: sudo usermod -aG kvm ${USER:-$(id -un)}"
      elif [ -t 0 ] && command -v sudo >/dev/null 2>&1; then
        info "Adding ${USER:-$(id -un)} to kvm group..."
        sudo usermod -aG kvm "${USER:-$(id -un)}"
        ok "Added ${USER:-$(id -un)} to kvm group (log out and back in or run 'newgrp kvm')"
      else
        warn "Run manually to grant KVM access: sudo usermod -aG kvm ${USER:-$(id -un)}"
      fi
    fi
  else
    warn "/dev/kvm not found — hardware-accelerated microVMs require KVM (enable virtualization in BIOS/host)"
  fi

  # 2. QEMU (used by openshell-driver-vm for GPU/VFIO-backed sandboxes)
  if command -v "$qemu_bin" >/dev/null 2>&1; then
    ok "QEMU found: $(command -v "$qemu_bin")"
  else
    warn "$qemu_bin not found (required for GPU-backed / QEMU VMM sandboxes)"
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install QEMU system emulator via system package manager"
    elif [ -t 0 ] && command -v sudo >/dev/null 2>&1; then
      if command -v apt-get >/dev/null 2>&1; then
        info "Installing qemu-system and qemu-utils via apt-get..."
        sudo apt-get update -qq && sudo apt-get install -y -qq qemu-system qemu-utils
        ok "Installed QEMU"
      elif command -v dnf >/dev/null 2>&1; then
        info "Installing qemu-kvm and qemu-img via dnf..."
        sudo dnf install -y -q qemu-kvm qemu-img
        ok "Installed QEMU"
      else
        warn "Install QEMU manually for your distribution"
      fi
    else
      warn "Non-interactive shell: install QEMU manually (e.g. sudo apt-get install -y qemu-system qemu-utils)"
    fi
  fi

  # 3. Optional GPU / NVIDIA Container Toolkit check
  if command -v nvidia-smi >/dev/null 2>&1; then
    ok "NVIDIA GPU driver detected (nvidia-smi available)"
    if command -v nvidia-ctk >/dev/null 2>&1; then
      ok "NVIDIA Container Toolkit detected (nvidia-ctk available)"
    else
      warn "NVIDIA GPU detected without nvidia-ctk — install nvidia-container-toolkit for GPU-accelerated agent sandboxes"
    fi
  fi
}

# setup_vmm_darwin — verify Apple Hypervisor.framework on Apple Silicon macOS.
setup_vmm_darwin() {
  info "Checking macOS VMM prerequisites (Hypervisor.framework)..."
  if [ "$(sysctl -n kern.hv_support 2>/dev/null || echo 0)" = "1" ]; then
    ok "Apple Hypervisor.framework is supported (used by openshell-driver-vm via libkrun)"
  else
    warn "kern.hv_support != 1 — hardware virtualization may not be available on this host"
  fi
}

# install_default_config <repo_root> <config_dir> <dest_bin_dir> <force_config> <dry_run>
install_default_config() {
  local repo_root="$1" config_dir="$2" dest="$3" force_cfg="$4" dry_run="$5"
  local cfg_name cfg_src cfg_dst
  local helper_src="${repo_root}/scripts/openshell-keychain-env.sh"
  local helper_dst="${dest}/openshell-keychain-env"
  local cleanup_src="${repo_root}/scripts/openshell-cleanup.sh"
  local cleanup_dst="${dest}/openshell-cleanup"

  for cfg_name in agent-policy.yaml gateway.toml; do
    cfg_src="${repo_root}/config/openshell/${cfg_name}"
    cfg_dst="${config_dir}/${cfg_name}"
    if [ -f "$cfg_src" ]; then
      if [ "$dry_run" = "1" ]; then
        info "[dry-run] Would install default config ${cfg_src} -> ${cfg_dst}"
      elif [ -f "$cfg_dst" ] && [ "$force_cfg" != "1" ]; then
        ok "Existing ${cfg_name} preserved at ${cfg_dst} (pass --force-config to overwrite)"
      else
        mkdir -p "$config_dir"
        install -m 0644 "$cfg_src" "$cfg_dst"
        ok "Installed default config: ${cfg_dst}"
      fi
    fi
  done

  if [ -f "$helper_src" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install keychain helper ${helper_src} -> ${helper_dst}"
    else
      mkdir -p "$dest"
      install -m 0755 "$helper_src" "$helper_dst"
      ok "Installed keychain proxy helper: ${helper_dst}"
    fi
  fi

  if [ -f "$cleanup_src" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install cleanup script ${cleanup_src} -> ${cleanup_dst}"
    else
      mkdir -p "$dest"
      install -m 0755 "$cleanup_src" "$cleanup_dst"
      ok "Installed sandbox cleanup script: ${cleanup_dst}"
    fi
  fi

  local agent agent_dot exec_cmd wrap_dst
  for agent in claude codex agy opencode; do
    case "$agent" in
      claude)   agent_dot=".claude" ;;
      codex)    agent_dot=".codex" ;;
      agy)      agent_dot=".gemini" ;;
      opencode) agent_dot=".config/opencode" ;;
    esac
    exec_cmd="eval \"\$(gnome-keyring-daemon --start --components=secrets 2>/dev/null || true)\" && cd /workspace/project && exec ${agent} \"\$@\""
    wrap_dst="${dest}/openshell-wrap-${agent}"
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install agent wrapper ${wrap_dst}"
    else
      mkdir -p "$dest"
      cat > "$wrap_dst" <<EOF
#!/usr/bin/env bash
# Wrapper for IDE / custom-command launchers (e.g. Orca) to run ${agent} inside an OpenShell microVM:
# - Active project dir (\$PWD) mounted read-write at /workspace/project
# - ~/${agent_dot} mounted read-write at /sandbox/${agent_dot} (VM \$HOME=/sandbox)
# - Bind mount #3: if \$PWD is a git worktree, mounts parent .git dir at /workspace/.git-common
#   with GIT_DIR/GIT_WORK_TREE (using baked /sandbox/.agents from the VM image); otherwise mounts
#   host ~/.agents read-only at /sandbox/.agents
# - Telemetry/stats disabled via env vars
# - Private, VM-local dbus-run-session + gnome-keyring backed by ~/${agent_dot}/xdg-data/keyrings
set -euo pipefail
_img="\${OPENSHELL_SANDBOX_IMAGE:-}"
if [ -z "\$_img" ] && [ -f "\${XDG_DATA_HOME:-\$HOME/.local/share}/openshell/agent-rootfs.tar.gz" ]; then
  _img="\${XDG_DATA_HOME:-\$HOME/.local/share}/openshell/agent-rootfs.tar.gz"
fi
if [ -d "\$HOME/${agent_dot}" ]; then
  _kdir="\$HOME/${agent_dot}/xdg-data/keyrings"
  if [ ! -f "\$_kdir/login.keyring" ]; then
    mkdir -p "\$_kdir" && chmod 0700 "\$_kdir"
    printf 'login' > "\$_kdir/default"
    printf '[keyring]\ndisplay-name=login\nctime=0\nmtime=0\nlock-on-idle=false\nlock-after=false\n' > "\$_kdir/login.keyring"
    chmod 0600 "\$_kdir/default" "\$_kdir/login.keyring"
  fi
fi
_pwd="\$(pwd -P)"
_mounts="{\\"type\\":\\"bind\\",\\"source\\":\\"\${_pwd}\\",\\"target\\":\\"/workspace/project\\",\\"read_only\\":false}"
if [ -d "\$HOME/${agent_dot}" ]; then
  _mounts="\${_mounts},{\\"type\\":\\"bind\\",\\"source\\":\\"\$HOME/${agent_dot}\\",\\"target\\":\\"/sandbox/${agent_dot}\\",\\"read_only\\":false}"
fi
_git_dir_vm=""
if [ -f "\${_pwd}/.git" ]; then
  _wt_gitdir="\$(sed -n 's/^gitdir:[[:space:]]*//p' "\${_pwd}/.git" | head -n 1)"
  case "\$_wt_gitdir" in
    */worktrees/*)
      _git_common="\${_wt_gitdir%/worktrees/*}"
      _git_rel="\${_wt_gitdir#"\${_git_common}"/}"
      if [ -d "\$_git_common" ]; then
        _mounts="\${_mounts},{\\"type\\":\\"bind\\",\\"source\\":\\"\${_git_common}\\",\\"target\\":\\"/workspace/.git-common\\",\\"read_only\\":false}"
        _git_dir_vm="/workspace/.git-common/\${_git_rel}"
      fi
      ;;
  esac
fi
if [ -z "\$_git_dir_vm" ] && [ -d "\$HOME/.agents" ]; then
  _mounts="\${_mounts},{\\"type\\":\\"bind\\",\\"source\\":\\"\$HOME/.agents\\",\\"target\\":\\"/sandbox/.agents\\",\\"read_only\\":true}"
fi
_drv="{\\"vm\\":{\\"mounts\\":[\${_mounts}]}}"
_git_name="\$(git config user.name 2>/dev/null || true)"
_git_email="\$(git config user.email 2>/dev/null || true)"
# Resolve GitHub token on the host (never logged, never passed on argv; injected via --env-from GH_TOKEN):
#   1. Already exported GH_TOKEN / GITHUB_TOKEN
#   2. Dedicated sandbox token from host keychain (service=penguintech-openshell, account=GITHUB_TOKEN) or 0600 keys.env
#   3. Fallback to host gh CLI keyring (gh auth token)
_gh_token="\${GH_TOKEN:-\${GITHUB_TOKEN:-}}"
if [ -z "\$_gh_token" ] && command -v secret-tool >/dev/null 2>&1; then
  _gh_token="\$(secret-tool lookup service "\${OPENSHELL_KEYCHAIN_SERVICE:-penguintech-openshell}" account GITHUB_TOKEN 2>/dev/null || true)"
elif [ -z "\$_gh_token" ] && command -v security >/dev/null 2>&1; then
  _gh_token="\$(security find-generic-password -s "\${OPENSHELL_KEYCHAIN_SERVICE:-penguintech-openshell}" -a GITHUB_TOKEN -w 2>/dev/null || true)"
fi
if [ -z "\$_gh_token" ] && [ -f "\${OPENSHELL_KEYS_FILE:-\$HOME/.config/openshell/keys.env}" ]; then
  _gh_line="\$(grep -E '^GITHUB_TOKEN=' "\${OPENSHELL_KEYS_FILE:-\$HOME/.config/openshell/keys.env}" 2>/dev/null | tail -n 1 || true)"
  _gh_token="\${_gh_line#*=}"
fi
if [ -z "\$_gh_token" ] && command -v gh >/dev/null 2>&1; then
  _gh_token="\$(gh auth token 2>/dev/null || true)"
fi
cmd=("\${OPENSHELL_BIN:-${dest}/openshell}" sandbox create)
[ -n "\$_img" ] && cmd+=(--from "\$_img")
cmd+=(
  --policy "\${OPENSHELL_POLICY:-${config_dir}/agent-policy.yaml}"
  --driver-config-json "\$_drv"
  --env DO_NOT_TRACK=1
  --env DISABLE_TELEMETRY=1
  --env DISABLE_ERROR_REPORTING=1
  --env CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
  --env "XDG_CONFIG_HOME=/sandbox/${agent_dot}/xdg-config"
  --env "XDG_DATA_HOME=/sandbox/${agent_dot}/xdg-data"
  --env "XDG_CACHE_HOME=/sandbox/${agent_dot}/xdg-cache"
  --env "XDG_STATE_HOME=/sandbox/${agent_dot}/xdg-state"
)
if [ -n "\$_git_dir_vm" ]; then
  cmd+=(--env "GIT_DIR=\${_git_dir_vm}" --env "GIT_WORK_TREE=/workspace/project")
fi
if [ -n "\$_git_name" ]; then
  cmd+=(--env "GIT_AUTHOR_NAME=\${_git_name}" --env "GIT_COMMITTER_NAME=\${_git_name}")
fi
if [ -n "\$_git_email" ]; then
  cmd+=(--env "GIT_AUTHOR_EMAIL=\${_git_email}" --env "GIT_COMMITTER_EMAIL=\${_git_email}")
fi
if [ -n "\$_gh_token" ]; then
  export GH_TOKEN="\$_gh_token"
  cmd+=(--env-from GH_TOKEN)
fi
cmd+=(-- dbus-run-session -- sh -c '${exec_cmd}' -- "\$@")
exec "\${cmd[@]}"
EOF
      chmod 0755 "$wrap_dst"
      ok "Installed IDE agent wrapper: ${wrap_dst}"
    fi
  done

  local mcp_src="${repo_root}/mcp/safe-fetch/safe_fetch.py"
  local mcp_dst="${dest}/openshell-safe-fetch-mcp"
  if [ -f "$mcp_src" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install safe-fetch MCP server ${mcp_src} -> ${mcp_dst}"
    else
      mkdir -p "$dest"
      install -m 0755 "$mcp_src" "$mcp_dst"
      ok "Installed safe-fetch MCP server: ${mcp_dst}"
    fi
  fi

  # Check host system keychain CLI availability
  case "$(uname -s | tr '[:upper:]' '[:lower:]')" in
    darwin)
      if command -v security >/dev/null 2>&1; then
        ok "macOS Keychain CLI (security) available"
      else
        warn "macOS security CLI not found"
      fi
      ;;
    linux)
      if command -v secret-tool >/dev/null 2>&1; then
        ok "Linux system keychain CLI (secret-tool) available"
      else
        warn "secret-tool not found — install libsecret-tools for system keychain secret injection (e.g. sudo apt-get install -y libsecret-tools)"
      fi
      ;;
  esac
}

# setup_keys_and_keychain <config_dir> <dest_bin_dir> <dry_run>
# Creates a 0600 local keys.env backup (capturing any currently exported API keys without
# printing them) and syncs them into the host system keychain.
setup_keys_and_keychain() {
  local config_dir="$1" dest="$2" dry_run="$3"
  local keys_file="${config_dir}/keys.env"
  local helper="${dest}/openshell-keychain-env"
  local key val

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would ensure 0600 ${keys_file} and sync keys to system keychain"
    return 0
  fi

  mkdir -p "$config_dir"
  if [ ! -f "$keys_file" ]; then
    (
      umask 077
      {
        echo "# PenguinTech OpenShell local API keys backup (chmod 0600 — never commit)"
        echo "# Populated keys are synced to the system keychain (service: penguintech-openshell)."
        for key in ANTHROPIC_API_KEY OPENAI_API_KEY GEMINI_API_KEY GITHUB_TOKEN; do
          val="${!key:-}"
          if [ -n "$val" ]; then
            printf '%s=%s\n' "$key" "$val"
          else
            printf '# %s=\n' "$key"
          fi
        done
      } > "$keys_file"
    )
    chmod 0600 "$keys_file"
    ok "Created 0600 local keys file: ${keys_file}"
  else
    chmod 0600 "$keys_file"
    ok "Existing 0600 local keys file preserved: ${keys_file}"
  fi

  if [ -x "$helper" ]; then
    "$helper" --sync-to-keychain --keys-file "$keys_file" || warn "Keychain sync skipped (no active keychain session)"
  fi

  local tls_dir="${OPENSHELL_LOCAL_TLS_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/openshell/tls}"
  if [ -f "${tls_dir}/jwt/signing.pem" ]; then
    ok "Sandbox launch signing PKI already present at ${tls_dir}"
  elif [ -x "${dest}/openshell-gateway" ]; then
    mkdir -p "$tls_dir"
    "${dest}/openshell-gateway" generate-certs --output-dir "$tls_dir" >/dev/null 2>&1
    ok "Generated sandbox launch signing PKI at ${tls_dir}"
  fi
}

# configure_agy_settings <dry_run> — trust /workspace/project, set solarized-dark, disable nested sandbox in agy.
configure_agy_settings() {
  local dry_run="$1" settings_path="${HOME}/.gemini/antigravity-cli/settings.json"
  [ -f "$settings_path" ] || return 0
  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would ensure /workspace/project trusted, colorScheme=solarized-dark, enableTerminalSandbox=false in ${settings_path}"
    return 0
  fi
  python3 - "$settings_path" <<'PY'
import json, sys

path = sys.argv[1]
try:
    with open(path, "r", encoding="utf-8") as f:
        data = json.load(f)
except Exception:
    sys.exit(0)

changed = False
tw = data.get("trustedWorkspaces")
if not isinstance(tw, list):
    tw = []
if "/workspace/project" not in tw:
    tw.append("/workspace/project")
    data["trustedWorkspaces"] = tw
    changed = True
if data.get("colorScheme") != "solarized dark":
    data["colorScheme"] = "solarized dark"
    changed = True
if data.get("enableTerminalSandbox") is not False:
    data["enableTerminalSandbox"] = False
    changed = True

if changed:
    with open(path, "w", encoding="utf-8") as f:
        json.dump(data, f, indent=2)
        f.write("\n")
PY
  ok "Configured agy settings (trusted /workspace/project, solarized-dark, nested sandbox off)"
}

# setup_searxng <repo_root> <config_dir> <dry_run>
# Starts a loopback-only SearXNG container (DuckDuckGo + JSON API) for safe_search MCP.
SEARXNG_IMAGE="docker.io/searxng/searxng@sha256:649ac027b32c7175cd21f7dfb52d2aac208a4366d8fdb5df9861320b8c377581"
setup_searxng() {
  local repo_root="$1" config_dir="$2" dry_run="$3" rt searx_dir settings_dst secret
  searx_dir="${config_dir}/searxng"
  settings_dst="${searx_dir}/settings.yml"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would configure SearXNG (DuckDuckGo + JSON) at ${settings_dst} on 127.0.0.1:18888"
    return 0
  fi

  if command -v nerdctl >/dev/null 2>&1; then
    rt="nerdctl"
  elif command -v docker >/dev/null 2>&1; then
    rt="docker"
  else
    warn "Neither nerdctl nor docker found — skipping local SearXNG setup"
    return 0
  fi

  mkdir -p "$searx_dir"
  if [ ! -f "$settings_dst" ] && [ -f "${repo_root}/config/openshell/searxng-settings.yml" ]; then
    secret="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
    sed "s|__SEARXNG_SECRET_KEY__|${secret}|" "${repo_root}/config/openshell/searxng-settings.yml" > "$settings_dst"
    chmod 0600 "$settings_dst"
    ok "Installed SearXNG config (DuckDuckGo + JSON): ${settings_dst}"
  fi

  if "$rt" ps --format '{{.Names}}' 2>/dev/null | grep -qx 'penguintech-searxng' \
      || curl -sf http://127.0.0.1:18888/ >/dev/null 2>&1; then
    ok "SearXNG container (penguintech-searxng) already running on 127.0.0.1:18888"
  else
    "$rt" rm -f penguintech-searxng >/dev/null 2>&1 || true
    info "Starting local SearXNG container on 127.0.0.1:18888..."
    "$rt" run -d --name penguintech-searxng --restart unless-stopped \
      -p 127.0.0.1:18888:8080 \
      -v "${settings_dst}:/etc/searxng/settings.yml:ro" \
      "$SEARXNG_IMAGE" >/dev/null
    ok "Started penguintech-searxng on 127.0.0.1:18888"
  fi
}

# setup_service_linux <config_dir> <dest_bin_dir> <dry_run>
setup_service_linux() {
  local config_dir="$1" dest="$2" dry_run="$3"
  local unit_dir="${OPENSHELL_SYSTEMD_DIR:-$HOME/.config/systemd/user}"
  local unit_file="${unit_dir}/openshell-gateway.service"
  local cleanup_svc="${unit_dir}/openshell-cleanup.service"
  local cleanup_timer="${unit_dir}/openshell-cleanup.timer"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would install systemd user unit ${unit_file} and enable openshell-gateway.service"
    info "[dry-run] Would install systemd user timer ${cleanup_timer} and enable openshell-cleanup.timer"
    return 0
  fi

  mkdir -p "$unit_dir"
  cat > "$unit_file" <<EOF
[Unit]
Description=NVIDIA OpenShell Gateway (PenguinTech Agent VMM)
After=network-online.target

[Service]
Type=simple
ExecStart=${dest}/openshell-keychain-env -- ${dest}/openshell-gateway --config ${config_dir}/gateway.toml --disable-tls
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
EOF
  ok "Installed systemd user unit: ${unit_file}"

  cat > "$cleanup_svc" <<EOF
[Unit]
Description=NVIDIA OpenShell Sandbox Cleanup (errored/idle >24h)
After=openshell-gateway.service

[Service]
Type=oneshot
Environment=OPENSHELL_BIN=${dest}/openshell
ExecStart=${dest}/openshell-cleanup
EOF

  cat > "$cleanup_timer" <<EOF
[Unit]
Description=Run OpenShell sandbox cleanup daily

[Timer]
OnCalendar=daily
Persistent=true

[Install]
WantedBy=timers.target
EOF
  ok "Installed systemd user timer: ${cleanup_timer}"

  if command -v systemctl >/dev/null 2>&1 && systemctl --user status >/dev/null 2>&1; then
    systemctl --user daemon-reload
    systemctl --user enable --now openshell-gateway.service
    systemctl --user enable --now openshell-cleanup.timer
    ok "Enabled and started openshell-gateway.service and openshell-cleanup.timer (systemd --user)"
  else
    warn "systemd --user session not active; start manually: systemctl --user enable --now openshell-gateway.service openshell-cleanup.timer"
  fi
}

# setup_service_darwin <config_dir> <dest_bin_dir> <dry_run>
setup_service_darwin() {
  local config_dir="$1" dest="$2" dry_run="$3"
  local agents_dir="${OPENSHELL_LAUNCHD_DIR:-$HOME/Library/LaunchAgents}"
  local plist_file="${agents_dir}/io.penguintech.openshell-gateway.plist"
  local cleanup_plist="${agents_dir}/io.penguintech.openshell-cleanup.plist"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would install launchd agent ${plist_file} and load it"
    info "[dry-run] Would install launchd cleanup agent ${cleanup_plist} and load it"
    return 0
  fi

  mkdir -p "$agents_dir"
  cat > "$plist_file" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>io.penguintech.openshell-gateway</string>
  <key>ProgramArguments</key>
  <array>
    <string>${dest}/openshell-keychain-env</string>
    <string>--</string>
    <string>${dest}/openshell-gateway</string>
    <string>--config</string>
    <string>${config_dir}/gateway.toml</string>
    <string>--disable-tls</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
</dict>
</plist>
EOF
  ok "Installed launchd agent: ${plist_file}"

  cat > "$cleanup_plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>io.penguintech.openshell-cleanup</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>OPENSHELL_BIN</key>
    <string>${dest}/openshell</string>
  </dict>
  <key>ProgramArguments</key>
  <array>
    <string>${dest}/openshell-cleanup</string>
  </array>
  <key>StartInterval</key>
  <integer>86400</integer>
  <key>RunAtLoad</key>
  <false/>
</dict>
</plist>
EOF
  ok "Installed launchd cleanup agent: ${cleanup_plist}"

  if command -v launchctl >/dev/null 2>&1; then
    launchctl unload "$plist_file" >/dev/null 2>&1 || true
    launchctl load -w "$plist_file"
    launchctl unload "$cleanup_plist" >/dev/null 2>&1 || true
    launchctl load -w "$cleanup_plist"
    ok "Loaded io.penguintech.openshell-gateway and io.penguintech.openshell-cleanup (launchd)"
  fi
}

# register_local_gateway <dest_bin_dir> <dry_run>
register_local_gateway() {
  local dest="$1" dry_run="$2" _
  local cli="${dest}/openshell"
  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would register local gateway http://127.0.0.1:17670"
    return 0
  fi
  [ -x "$cli" ] || return 0

  for _ in 1 2 3 4 5; do
    if "$cli" --gateway-endpoint http://127.0.0.1:17670 status >/dev/null 2>&1; then
      break
    fi
    sleep 1
  done

  if "$cli" gateway list 2>/dev/null | grep -q "127.0.0.1:17670"; then
    ok "Local gateway http://127.0.0.1:17670 already registered"
  elif "$cli" gateway add http://127.0.0.1:17670 --local >/dev/null 2>&1; then
    ok "Registered local gateway http://127.0.0.1:17670"
  else
    warn "Could not register local gateway yet (ensure openshell-gateway is running, then run: openshell gateway add http://127.0.0.1:17670 --local)"
  fi
}

# setup_shell_aliases <dest_bin_dir> <config_dir> <dry_run>
setup_shell_aliases() {
  local dest="$1" config_dir="$2" dry_run="$3" rc tmp_rc
  local marker_start="# >>> penguintech-openshell >>>"
  local marker_end="# <<< penguintech-openshell <<<"
  local targets=()

  if [ -n "${OPENSHELL_RC_FILE:-}" ]; then
    targets=("$OPENSHELL_RC_FILE")
  else
    [ -f "$HOME/.bashrc" ] && targets+=("$HOME/.bashrc")
    [ -f "$HOME/.zshrc" ] && targets+=("$HOME/.zshrc")
    [ "${#targets[@]}" -eq 0 ] && targets+=("$HOME/.bashrc")
  fi

  for rc in "${targets[@]}"; do
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would add/update os-claude/os-codex/os-agy aliases in ${rc}"
      continue
    fi
    if [ -f "$rc" ] && grep -qF "$marker_start" "$rc"; then
      tmp_rc="$(mktemp)"
      awk -v s="$marker_start" -v e="$marker_end" '
        $0 == s { skip = 1; next }
        $0 == e { skip = 0; next }
        !skip { print }
      ' "$rc" > "$tmp_rc"
      mv "$tmp_rc" "$rc"
    fi
    {
      echo "$marker_start"
      echo "export PATH=\"${dest}:\$PATH\""
      echo "alias os-claude='openshell sandbox create --policy ${config_dir}/agent-policy.yaml -- claude'"
      echo "alias os-codex='openshell sandbox create --policy ${config_dir}/agent-policy.yaml -- codex'"
      echo "alias os-agy='openshell sandbox create --policy ${config_dir}/agent-policy.yaml -- agy'"
      echo "alias os-opencode='openshell sandbox create --policy ${config_dir}/agent-policy.yaml -- opencode'"
      echo "$marker_end"
    } >> "$rc"
    ok "Updated os-claude, os-codex, os-agy, os-opencode aliases in ${rc}"
  done
}

main() {
  local skip_vmm=0 skip_service=0 skip_aliases=0 force_cfg=0 dry_run=0 platform dest config_dir repo_root comp asset sha bin tarball
  DL_DIR=""
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --skip-vmm-deps) skip_vmm=1 ;;
      --skip-service)  skip_service=1 ;;
      --skip-aliases)  skip_aliases=1 ;;
      --force-config)  force_cfg=1 ;;
      --dry-run)       dry_run=1 ;;
      --help|-h)       usage; exit 0 ;;
      *) err "setup-openshell: unknown flag '$1' (try --help)" ;;
    esac
    shift
  done

  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  platform="$(detect_platform)"
  dest="${OPENSHELL_INSTALL_DIR:-$HOME/.local/bin}"
  config_dir="${OPENSHELL_CONFIG_DIR:-$HOME/.config/openshell}"

  # Validate platform early via pinned_sha before doing any work.
  pinned_sha cli "$platform" >/dev/null

  info "Setting up NVIDIA OpenShell v${OPENSHELL_VERSION} + VMM driver for platform '${platform}'"
  info "Install directory: ${dest}"
  info "Config directory:  ${config_dir}"

  if [ "$dry_run" = "1" ]; then
    for comp in cli gateway driver-vm; do
      asset="$(asset_name "$comp" "$platform")"
      sha="$(pinned_sha "$comp" "$platform")"
      info "[dry-run] Would fetch ${OPENSHELL_BASE_URL}/${asset} (sha256: ${sha}) -> ${dest}/$(binary_name "$comp")"
    done
  else
    DL_DIR="$(mktemp -d)"
    trap 'rm -rf "${DL_DIR:-}"' EXIT
    for comp in cli gateway driver-vm; do
      asset="$(asset_name "$comp" "$platform")"
      sha="$(pinned_sha "$comp" "$platform")"
      bin="$(binary_name "$comp")"
      if [ -n "${OPENSHELL_ASSET_DIR:-}" ]; then
        tarball="${OPENSHELL_ASSET_DIR}/${asset}"
        [ -f "$tarball" ] || err "setup-openshell: missing offline asset '$tarball'"
      else
        tarball="${DL_DIR}/${asset}"
        info "Downloading ${asset}..."
        curl -fLsS --retry 3 --max-redirs 5 -o "$tarball" "${OPENSHELL_BASE_URL}/${asset}"
      fi
      verify_and_install "$tarball" "$sha" "$bin" "$dest"
    done
  fi

  install_default_config "$repo_root" "$config_dir" "$dest" "$force_cfg" "$dry_run"
  setup_keys_and_keychain "$config_dir" "$dest" "$dry_run"
  configure_agy_settings "$dry_run"

  if [ "$skip_vmm" = "0" ]; then
    case "$platform" in
      linux-*)  setup_vmm_linux "$dry_run" ;;
      darwin-*) setup_vmm_darwin ;;
    esac
  else
    info "Skipping host VMM prerequisite setup (--skip-vmm-deps)"
  fi

  if [ "$skip_service" = "0" ]; then
    case "$platform" in
      linux-*)  setup_service_linux "$config_dir" "$dest" "$dry_run" ;;
      darwin-*) setup_service_darwin "$config_dir" "$dest" "$dry_run" ;;
    esac
    register_local_gateway "$dest" "$dry_run"
    setup_searxng "$repo_root" "$config_dir" "$dry_run"
  else
    info "Skipping background service setup (--skip-service)"
  fi

  if [ "$skip_aliases" = "0" ]; then
    setup_shell_aliases "$dest" "$config_dir" "$dry_run"
  else
    info "Skipping shell aliases (--skip-aliases)"
  fi

  echo ""
  ok "NVIDIA OpenShell + VMM setup complete."
  info "Reload your shell (or run 'source ~/.bashrc'), then launch agent sandboxes with:"
  info "  os-claude | os-codex | os-agy"
  info "  openshell status"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
