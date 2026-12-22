#!/usr/bin/env bash
#
# setup-gshell.sh — Install pinned gVisor (runsc on Linux, sentrydarwin on macOS),
# build/install gshell + gshelld + gshell-guest + keychain/MCP helpers, configure
# agent wrappers, systemd/launchd service, SearXNG, shell aliases, and rootfs.
#
# Environment variables:
#   GSHELL_INSTALL_DIR   Destination bin dir (default: ~/.local/bin)
#   GSHELL_CONFIG_DIR    Destination config dir (default: ~/.config/gshell)
#   GSHELL_ASSET_DIR     Directory with pre-downloaded offline assets (still sha256-verified)
#   GSHELL_ROOTFS_OUT    Output rootfs path (default: ~/.local/share/gshell/agent-rootfs.tar.gz)
#
# Flags:
#   --dry-run        Print planned actions without downloading or modifying the host
#   --skip-rootfs    Skip building the agent rootfs via build-gshell-rootfs.sh
#   --skip-searxng   Skip configuring/starting the local SearXNG container
#   --skip-service   Skip installing/starting systemd (Linux) or launchd (macOS) service
#   --skip-aliases   Skip adding gs-claude/gs-codex/gs-agy/gs-opencode shell aliases
#   --skip-gvisor    Skip installing gVisor runsc/sentrydarwin
#   --force-config   Overwrite existing agent-policy.yaml / tools.yaml / daemon.toml
#   --help           Show usage
#
# Bash 3.2 compatible.

set -euo pipefail

GVISOR_LINUX_RELEASE="release-20261222.0"
GVISOR_LINUX_BASE_URL="https://storage.googleapis.com/gvisor/releases/release/20261222.0"
SHA256_GVISOR_LINUX_AMD64="a1cd07aee73c564cb77366a8030dbf2ca2174a7ebe7ef7a42a12559869a2347c"
SHA256_GVISOR_LINUX_ARM64="32b6329c1d9ad2afbc96ea5b7255dc4c9d5eb0016a1cab1438e2c7413a5ee94e"

SENTRYDARWIN_REPO="https://github.com/mrene/gvisor.git"
SENTRYDARWIN_COMMIT="771270e24ac0e0076b9095c56cf96b056290c992"

SEARXNG_IMAGE="docker.io/searxng/searxng@sha256:649ac027b32c7175cd21f7dfb52d2aac208a4366d8fdb5df9861320b8c377581"

GREEN='\033[0;32m'; CYAN='\033[0;36m'; YELLOW='\033[1;33m'; RED='\033[0;31m'; NC='\033[0m'
ok()   { printf '%b[OK]%b    %s\n' "$GREEN" "$NC" "$*" >&2; }
info() { printf '%b[INFO]%b  %s\n' "$CYAN" "$NC" "$*" >&2; }
warn() { printf '%b[WARN]%b  %s\n' "$YELLOW" "$NC" "$*" >&2; }
err()  { printf '%b[ERR]%b   %s\n' "$RED" "$NC" "$*" >&2; return 1; }

usage() {
  cat <<EOF
setup-gshell.sh — Install pinned gVisor (${GVISOR_LINUX_RELEASE} / sentrydarwin) and gshell

Usage:
  scripts/setup-gshell.sh [--dry-run] [--skip-rootfs] [--skip-searxng] [--skip-service] [--skip-aliases] [--skip-gvisor] [--force-config] [--help]

Environment:
  GSHELL_INSTALL_DIR   Destination bin dir (default: ~/.local/bin)
  GSHELL_CONFIG_DIR    Destination config dir (default: ~/.config/gshell)
  GSHELL_ASSET_DIR     Pre-staged offline asset directory (sha256-verified)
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

# gvisor_linux_archive <platform> — print tarball filename for Linux gVisor release.
gvisor_linux_archive() {
  case "$1" in
    linux-amd64) echo "gvisor-x86_64.tar.bz2" ;;
    linux-arm64) echo "gvisor-aarch64.tar.bz2" ;;
    *) err "setup-gshell: unsupported Linux platform '$1'" ;;
  esac
}

# gvisor_linux_url <platform> — print official gVisor release tarball URL.
gvisor_linux_url() {
  local archive
  case "$1" in
    linux-amd64)
      archive="$(gvisor_linux_archive "$1")"
      echo "${GVISOR_LINUX_BASE_URL}/x86_64/${archive}"
      ;;
    linux-arm64)
      archive="$(gvisor_linux_archive "$1")"
      echo "${GVISOR_LINUX_BASE_URL}/aarch64/${archive}"
      ;;
    *) err "setup-gshell: unsupported Linux platform '$1'" ;;
  esac
}

# gvisor_linux_sha <platform> — print pinned SHA256 for Linux gVisor tarball.
gvisor_linux_sha() {
  case "$1" in
    linux-amd64) echo "$SHA256_GVISOR_LINUX_AMD64" ;;
    linux-arm64) echo "$SHA256_GVISOR_LINUX_ARM64" ;;
    *) err "setup-gshell: unsupported Linux platform '$1'" ;;
  esac
}

# verify_sha256 <file> <expected_sha> — portable sha256 verification.
verify_sha256() {
  local file="$1" sha="$2"
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s  %s\n' "$sha" "$file" | sha256sum -c - >&2
  elif command -v shasum >/dev/null 2>&1; then
    printf '%s  %s\n' "$sha" "$file" | shasum -a 256 -c - >&2
  else
    python3 - "$file" "$sha" <<'PY'
import hashlib, sys
path, expected = sys.argv[1], sys.argv[2].lower()
h = hashlib.sha256()
with open(path, "rb") as fh:
    for chunk in iter(lambda: fh.read(65536), b""):
        h.update(chunk)
if h.hexdigest().lower() != expected:
    sys.stderr.write(f"sha256 mismatch for {path}: got {h.hexdigest()}, expected {expected}\n")
    sys.exit(1)
PY
  fi
}

# install_runsc_from_tarbz2 <archive> <sha256> <dest_dir> — verify sha256 and extract runsc via python3 tarfile.
install_runsc_from_tarbz2() {
  local archive="$1" sha="$2" dest="$3" work
  if ! verify_sha256 "$archive" "$sha"; then
    err "setup-gshell: CHECKSUM MISMATCH for ${archive} — runsc not installed" || return 1
  fi

  work="$(mktemp -d)"
  mkdir -p "$dest"
  if ! python3 - "$archive" "$work" <<'PY'
import os
import shutil
import sys
import tarfile

archive_path, work_dir = sys.argv[1], sys.argv[2]
extracted = False
with tarfile.open(archive_path, "r:bz2") as tf:
    for member in tf.getmembers():
        if not member.isfile():
            continue
        clean = member.name.lstrip("./")
        if ".." in clean.split("/") or os.path.isabs(member.name):
            continue
        if os.path.basename(clean) == "runsc":
            src = tf.extractfile(member)
            if src is None:
                continue
            out_path = os.path.join(work_dir, "runsc")
            with open(out_path, "wb") as out_f:
                shutil.copyfileobj(src, out_f)
            extracted = True
            break

if not extracted:
    sys.stderr.write(f"runsc binary not found inside {archive_path}\n")
    sys.exit(1)
PY
  then
    rm -rf "$work"
    err "setup-gshell: failed to extract runsc from ${archive}" || return 1
  fi

  install -m 0755 "${work}/runsc" "${dest}/runsc"
  rm -rf "$work"
  ok "Installed ${dest}/runsc (${GVISOR_LINUX_RELEASE}, sha256 verified)"
}

# setup_gvisor_linux <platform> <dest_dir> <dry_run>
setup_gvisor_linux() {
  local platform="$1" dest="$2" dry_run="$3" archive url sha dl_dir tarball
  archive="$(gvisor_linux_archive "$platform")"
  url="$(gvisor_linux_url "$platform")"
  sha="$(gvisor_linux_sha "$platform")"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would fetch ${url} (sha256: ${sha}) and extract runsc (0755, no sudo) -> ${dest}/runsc"
    return 0
  fi

  dl_dir="$(mktemp -d)"
  if [ -n "${GSHELL_ASSET_DIR:-}" ]; then
    tarball="${GSHELL_ASSET_DIR}/${archive}"
    if [ ! -f "$tarball" ]; then
      rm -rf "$dl_dir"
      err "setup-gshell: missing offline gVisor asset '${tarball}'" || return 1
    fi
  else
    tarball="${dl_dir}/${archive}"
    info "Downloading gVisor ${GVISOR_LINUX_RELEASE} (${archive})..."
    if ! curl -fLsS --retry 3 --max-redirs 5 -o "$tarball" "$url"; then
      rm -rf "$dl_dir"
      err "setup-gshell: failed to download ${url}" || return 1
    fi
  fi

  if ! install_runsc_from_tarbz2 "$tarball" "$sha" "$dest"; then
    rm -rf "$dl_dir"
    return 1
  fi
  rm -rf "$dl_dir"
}

# setup_gvisor_darwin <dest_dir> <dry_run>
setup_gvisor_darwin() {
  local dest="$1" dry_run="$2" hv_support src_dir built_bin sha_file expected_sha
  hv_support="$(sysctl -n kern.hv_support 2>/dev/null || echo 0)"
  if [ "$hv_support" != "1" ]; then
    if [ "$dry_run" = "1" ]; then
      warn "[dry-run] kern.hv_support=${hv_support} (Hypervisor.framework required on macOS arm64)"
    else
      err "setup-gshell: Apple Hypervisor.framework not available (kern.hv_support=${hv_support})" || return 1
    fi
  else
    ok "Apple Hypervisor.framework supported (kern.hv_support=1)"
  fi

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would verify offline sentrydarwin+sha256 or clone ${SENTRYDARWIN_REPO} @ ${SENTRYDARWIN_COMMIT}, build, codesign, and install -> ${dest}/sentrydarwin"
    return 0
  fi

  if [ -n "${GSHELL_ASSET_DIR:-}" ] && [ -f "${GSHELL_ASSET_DIR}/sentrydarwin" ]; then
    sha_file="${GSHELL_ASSET_DIR}/sentrydarwin.sha256"
    [ -f "$sha_file" ] || err "setup-gshell: offline sentrydarwin requires ${sha_file}" || return 1
    expected_sha="$(awk '{print $1}' "$sha_file" | head -n 1)"
    [ -n "$expected_sha" ] || err "setup-gshell: empty ${sha_file}" || return 1
    if ! verify_sha256 "${GSHELL_ASSET_DIR}/sentrydarwin" "$expected_sha"; then
      err "setup-gshell: CHECKSUM MISMATCH for ${GSHELL_ASSET_DIR}/sentrydarwin — nothing installed" || return 1
    fi
    mkdir -p "$dest"
    install -m 0755 "${GSHELL_ASSET_DIR}/sentrydarwin" "${dest}/sentrydarwin"
    ok "Installed offline ${dest}/sentrydarwin (sha256 verified)"
    return 0
  fi

  command -v git >/dev/null 2>&1 || err "setup-gshell: git is required to build sentrydarwin" || return 1
  src_dir="$(mktemp -d)"
  info "Cloning ${SENTRYDARWIN_REPO} pinned at ${SENTRYDARWIN_COMMIT}..."
  if ! git clone --filter=blob:none --no-checkout "$SENTRYDARWIN_REPO" "$src_dir"; then
    rm -rf "$src_dir"
    err "setup-gshell: failed to clone ${SENTRYDARWIN_REPO}" || return 1
  fi
  if ! (cd "$src_dir" && git fetch --depth 1 origin "$SENTRYDARWIN_COMMIT" && git checkout --detach "$SENTRYDARWIN_COMMIT"); then
    rm -rf "$src_dir"
    err "setup-gshell: failed to checkout pinned commit ${SENTRYDARWIN_COMMIT}" || return 1
  fi
  local actual_head
  actual_head="$(cd "$src_dir" && git rev-parse HEAD)"
  if [ "$actual_head" != "$SENTRYDARWIN_COMMIT" ]; then
    rm -rf "$src_dir"
    err "setup-gshell: pinned commit mismatch (got ${actual_head}, expected ${SENTRYDARWIN_COMMIT})" || return 1
  fi
  ok "Verified mrene/gvisor HEAD == ${SENTRYDARWIN_COMMIT}"

  if command -v nix >/dev/null 2>&1; then
    info "Building sentrydarwin via nix build .#sentrydarwin..."
    (cd "$src_dir" && nix build .#sentrydarwin)
    built_bin="${src_dir}/result/bin/sentrydarwin"
  elif command -v bazel >/dev/null 2>&1; then
    info "Building sentrydarwin via bazel build --config=hvf //cmd/sentrydarwin..."
    (cd "$src_dir" && bazel build --config=hvf //cmd/sentrydarwin)
    built_bin="$(find "${src_dir}/bazel-bin/cmd/sentrydarwin" -type f -name sentrydarwin | head -n 1)"
  else
    rm -rf "$src_dir"
    err "setup-gshell: neither nix nor bazel found to build sentrydarwin" || return 1
  fi

  [ -f "$built_bin" ] || { rm -rf "$src_dir"; err "setup-gshell: built sentrydarwin binary missing"; }
  mkdir -p "$dest"
  install -m 0755 "$built_bin" "${dest}/sentrydarwin"
  if command -v codesign >/dev/null 2>&1 && [ -f "${src_dir}/cmd/sentrydarwin/entitlements.plist" ]; then
    codesign --entitlements "${src_dir}/cmd/sentrydarwin/entitlements.plist" -f --sign - "${dest}/sentrydarwin"
    ok "Signed ${dest}/sentrydarwin with Hypervisor.framework entitlements"
  fi
  rm -rf "$src_dir"
  ok "Installed ${dest}/sentrydarwin"
}

# install_rust_binaries <repo_root> <dest_dir> <dry_run>
install_rust_binaries() {
  local repo_root="$1" dest="$2" dry_run="$3" bin src
  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would build/install gshell, gshelld, gshell-guest into ${dest}"
    return 0
  fi

  mkdir -p "$dest"
  if [ -n "${GSHELL_ASSET_DIR:-}" ] && [ -f "${GSHELL_ASSET_DIR}/gshell" ] && [ -f "${GSHELL_ASSET_DIR}/gshelld" ] && [ -f "${GSHELL_ASSET_DIR}/gshell-guest" ]; then
    for bin in gshell gshelld gshell-guest; do
      install -m 0755 "${GSHELL_ASSET_DIR}/${bin}" "${dest}/${bin}"
      ok "Installed pre-staged ${dest}/${bin}"
    done
    return 0
  fi

  if command -v cargo >/dev/null 2>&1 && [ -f "${repo_root}/Cargo.toml" ]; then
    info "Building gshell workspace release binaries..."
    cargo build --release --manifest-path "${repo_root}/Cargo.toml"
    for bin in gshell gshelld gshell-guest; do
      src="${repo_root}/target/release/${bin}"
      [ -f "$src" ] || err "setup-gshell: built binary missing at ${src}" || return 1
      install -m 0755 "$src" "${dest}/${bin}"
      ok "Installed ${dest}/${bin}"
    done
  else
    err "setup-gshell: cargo not available and pre-staged binaries missing in GSHELL_ASSET_DIR" || return 1
  fi
}

# install_default_config <repo_root> <config_dir> <dest_bin_dir> <force_config> <dry_run>
install_default_config() {
  local repo_root="$1" config_dir="$2" dest="$3" force_cfg="$4" dry_run="$5"
  local cfg_name cfg_src cfg_dst
  local helper_src="${repo_root}/scripts/gshell-keychain-env.sh"
  local helper_dst="${dest}/gshell-keychain-env"

  for cfg_name in agent-policy.yaml tools.yaml daemon.toml; do
    cfg_src="${repo_root}/config/gshell/${cfg_name}"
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

  local mcp_src="${repo_root}/mcp/safe-fetch/safe_fetch.py"
  local mcp_dst="${dest}/gshell-safe-fetch-mcp"
  if [ -f "$mcp_src" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install safe-fetch MCP server ${mcp_src} -> ${mcp_dst}"
    else
      mkdir -p "$dest"
      install -m 0755 "$mcp_src" "$mcp_dst"
      ok "Installed safe-fetch MCP server: ${mcp_dst}"
    fi
  fi

  local agent agent_dot wrap_dst
  for agent in claude codex agy opencode; do
    case "$agent" in
      claude)   agent_dot=".claude" ;;
      codex)    agent_dot=".codex" ;;
      agy)      agent_dot=".gemini" ;;
      opencode) agent_dot=".config/opencode" ;;
    esac
    wrap_dst="${dest}/gshell-wrap-${agent}"
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install agent wrapper ${wrap_dst} (--agent-dot ${agent_dot})"
    else
      mkdir -p "$dest"
      cat > "$wrap_dst" <<EOF
#!/usr/bin/env bash
# Wrapper for IDE / custom-command launchers (e.g. Orca) to run ${agent} inside gshell.
set -euo pipefail

KEYCHAIN_ENV="\${GSHELL_KEYCHAIN_ENV:-${dest}/gshell-keychain-env}"
GSHELL_BIN="\${GSHELL_BIN:-${dest}/gshell}"
POLICY="\${GSHELL_POLICY:-${config_dir}/agent-policy.yaml}"

if [ -x "\$KEYCHAIN_ENV" ]; then
  exec "\$KEYCHAIN_ENV" -- "\$GSHELL_BIN" run --policy "\$POLICY" --agent-dot "${agent_dot}" -- ${agent} "\$@"
fi
exec "\$GSHELL_BIN" run --policy "\$POLICY" --agent-dot "${agent_dot}" -- ${agent} "\$@"
EOF
      chmod 0755 "$wrap_dst"
      ok "Installed IDE agent wrapper: ${wrap_dst}"
    fi
  done
}

# setup_keys_and_keychain <config_dir> <dest_bin_dir> <dry_run>
setup_keys_and_keychain() {
  local config_dir="$1" dest="$2" dry_run="$3"
  local keys_file="${config_dir}/keys.env"
  local helper="${dest}/gshell-keychain-env"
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
        echo "# PenguinTech gshell local API keys backup (chmod 0600 — never commit)"
        echo "# Populated keys are synced to the system keychain (service: penguintech-gshell)."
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
    if ! "$helper" --sync-to-keychain --keys-file "$keys_file"; then
      warn "Keychain sync skipped (no active keychain session)"
    fi
  fi
}

# setup_searxng <repo_root> <config_dir> <dry_run>
setup_searxng() {
  local repo_root="$1" config_dir="$2" dry_run="$3" rt="" searx_dir settings_dst secret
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
  if [ ! -f "$settings_dst" ] && [ -f "${repo_root}/config/gshell/searxng-settings.yml" ]; then
    secret="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
    sed "s|__SEARXNG_SECRET_KEY__|${secret}|" "${repo_root}/config/gshell/searxng-settings.yml" > "$settings_dst"
    chmod 0600 "$settings_dst"
    ok "Installed SearXNG config (DuckDuckGo + JSON): ${settings_dst}"
  fi

  if "$rt" ps --format '{{.Names}}' 2>/dev/null | grep -qx 'penguintech-searxng' \
      || curl -sf http://127.0.0.1:18888/ >/dev/null 2>&1; then
    ok "SearXNG container (penguintech-searxng) already running on 127.0.0.1:18888"
  else
    if "$rt" inspect penguintech-searxng >/dev/null 2>&1; then
      "$rt" rm -f penguintech-searxng >/dev/null 2>&1
    fi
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
  local unit_dir="${GSHELL_SYSTEMD_DIR:-$HOME/.config/systemd/user}"
  local unit_file="${unit_dir}/penguintech-gshelld.service"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would install systemd user unit ${unit_file} and enable penguintech-gshelld.service"
    return 0
  fi

  mkdir -p "$unit_dir"
  cat > "$unit_file" <<EOF
[Unit]
Description=PenguinTech gVisor Sandbox Daemon (gshelld)
After=network-online.target

[Service]
Type=simple
ExecStart=${dest}/gshell-keychain-env -- ${dest}/gshelld --config ${config_dir}/daemon.toml
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
EOF
  ok "Installed systemd user unit: ${unit_file}"

  if command -v systemctl >/dev/null 2>&1 && systemctl --user status >/dev/null 2>&1; then
    systemctl --user daemon-reload
    systemctl --user enable --now penguintech-gshelld.service
    ok "Enabled and started penguintech-gshelld.service (systemd --user)"
  else
    warn "systemd --user session not active; start manually: systemctl --user enable --now penguintech-gshelld.service"
  fi
}

# setup_service_darwin <config_dir> <dest_bin_dir> <dry_run>
setup_service_darwin() {
  local config_dir="$1" dest="$2" dry_run="$3"
  local agents_dir="${GSHELL_LAUNCHD_DIR:-$HOME/Library/LaunchAgents}"
  local plist_file="${agents_dir}/io.penguintech.gshelld.plist"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would install launchd agent ${plist_file} and load it"
    return 0
  fi

  mkdir -p "$agents_dir"
  cat > "$plist_file" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>io.penguintech.gshelld</string>
  <key>ProgramArguments</key>
  <array>
    <string>${dest}/gshell-keychain-env</string>
    <string>--</string>
    <string>${dest}/gshelld</string>
    <string>--config</string>
    <string>${config_dir}/daemon.toml</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
</dict>
</plist>
EOF
  ok "Installed launchd agent: ${plist_file}"

  if command -v launchctl >/dev/null 2>&1; then
    if launchctl list io.penguintech.gshelld >/dev/null 2>&1; then
      launchctl unload "$plist_file" >/dev/null 2>&1
    fi
    launchctl load -w "$plist_file"
    ok "Loaded io.penguintech.gshelld (launchd)"
  fi
}

# setup_shell_aliases <dest_bin_dir> <config_dir> <dry_run>
setup_shell_aliases() {
  local dest="$1" config_dir="$2" dry_run="$3" rc tmp_rc
  local marker_start="# >>> penguintech-gshell >>>"
  local marker_end="# <<< penguintech-gshell <<<"
  local targets=()

  if [ -n "${GSHELL_RC_FILE:-}" ]; then
    targets=("$GSHELL_RC_FILE")
  else
    [ -f "$HOME/.bashrc" ] && targets+=("$HOME/.bashrc")
    [ -f "$HOME/.zshrc" ] && targets+=("$HOME/.zshrc")
    [ "${#targets[@]}" -eq 0 ] && targets+=("$HOME/.bashrc")
  fi

  for rc in "${targets[@]}"; do
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would add/update gs-claude/gs-codex/gs-agy/gs-opencode aliases in ${rc}"
      continue
    fi
    mkdir -p "$(dirname "$rc")"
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
      echo "alias gs-claude='${dest}/gshell-wrap-claude'"
      echo "alias gs-codex='${dest}/gshell-wrap-codex'"
      echo "alias gs-agy='${dest}/gshell-wrap-agy'"
      echo "alias gs-opencode='${dest}/gshell-wrap-opencode'"
      echo "$marker_end"
    } >> "$rc"
    ok "Updated gs-claude, gs-codex, gs-agy, gs-opencode aliases in ${rc}"
  done
}

main() {
  local skip_rootfs=0 skip_searxng=0 skip_service=0 skip_aliases=0 skip_gvisor=0 force_cfg=0 dry_run=0
  local platform dest config_dir repo_root

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --dry-run)      dry_run=1 ;;
      --skip-rootfs)  skip_rootfs=1 ;;
      --skip-searxng) skip_searxng=1 ;;
      --skip-service) skip_service=1 ;;
      --skip-aliases) skip_aliases=1 ;;
      --skip-gvisor)  skip_gvisor=1 ;;
      --force-config) force_cfg=1 ;;
      --help|-h)      usage; exit 0 ;;
      *) err "setup-gshell: unknown flag '$1' (try --help)" ;;
    esac
    shift
  done

  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  platform="$(detect_platform)"
  dest="${GSHELL_INSTALL_DIR:-$HOME/.local/bin}"
  config_dir="${GSHELL_CONFIG_DIR:-$HOME/.config/gshell}"

  case "$platform" in
    linux-amd64|linux-arm64|darwin-arm64) ;;
    *) err "setup-gshell: unsupported platform '${platform}'" ;;
  esac

  info "Setting up gshell + gVisor sandbox for platform '${platform}'"
  info "Install directory: ${dest}"
  info "Config directory:  ${config_dir}"

  if [ "$skip_gvisor" = "0" ]; then
    case "$platform" in
      linux-*)  setup_gvisor_linux "$platform" "$dest" "$dry_run" ;;
      darwin-*) setup_gvisor_darwin "$dest" "$dry_run" ;;
    esac
  else
    info "Skipping gVisor runtime setup (--skip-gvisor)"
  fi

  install_rust_binaries "$repo_root" "$dest" "$dry_run"
  install_default_config "$repo_root" "$config_dir" "$dest" "$force_cfg" "$dry_run"
  setup_keys_and_keychain "$config_dir" "$dest" "$dry_run"

  if [ "$skip_service" = "0" ]; then
    case "$platform" in
      linux-*)  setup_service_linux "$config_dir" "$dest" "$dry_run" ;;
      darwin-*) setup_service_darwin "$config_dir" "$dest" "$dry_run" ;;
    esac
  else
    info "Skipping background service setup (--skip-service)"
  fi

  if [ "$skip_searxng" = "0" ]; then
    setup_searxng "$repo_root" "$config_dir" "$dry_run"
  else
    info "Skipping local SearXNG setup (--skip-searxng)"
  fi

  if [ "$skip_aliases" = "0" ]; then
    setup_shell_aliases "$dest" "$config_dir" "$dry_run"
  else
    info "Skipping shell aliases (--skip-aliases)"
  fi

  if [ "$skip_rootfs" = "0" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would run ${repo_root}/scripts/build-gshell-rootfs.sh --manifest ${config_dir}/tools.yaml"
    else
      GSHELL_INSTALL_DIR="$dest" GSHELL_BIN="${dest}/gshell" \
        bash "${repo_root}/scripts/build-gshell-rootfs.sh" --manifest "${config_dir}/tools.yaml"
    fi
  else
    info "Skipping agent rootfs build (--skip-rootfs)"
  fi

  echo ""
  ok "gshell + gVisor setup complete."
  info "Launch agent sandboxes with: gs-claude | gs-codex | gs-agy | gs-opencode"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
