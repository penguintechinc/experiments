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
#   GSHELL_ROOTFS_DIR    Unpacked guest rootfs dir (default: ~/.local/share/gshell/rootfs)
#   GSHELL_AGENTS_DIR    Per-agent staging root dir (default: ~/.local/share/gshell/agents)
#   GSHELL_PROFILE       Default config profile: minimal, penguintech, or dir path (default: minimal)
#
# Flags:
#   --dry-run        Print planned actions without downloading or modifying the host
#   --build-rootfs   Build the OCI agent rootfs image (default on macOS; opt-in on Linux)
#   --skip-rootfs    Skip building the agent rootfs via build-gshell-rootfs.sh
#   --skip-searxng   Skip configuring/starting the local SearXNG container
#   --firecrawl-only Install only the optional Firecrawl render stack, then exit (used by `make firecrawl`)
#   --skip-mcp       Skip registering penguintech-safe-fetch MCP in agent configs
#   --skip-service   Skip installing/starting systemd (Linux) or launchd (macOS) service
#   --skip-aliases   Skip adding gs-<agent> shell aliases
#   --skip-gvisor    Skip installing gVisor runsc/sentrydarwin
#   --skip-orca-plugin Skip the final Orca plugin install (setup-orca-plugin.sh --skip-if-not-running)
#   --agents <csv>   Comma-separated agents to install/stage (default: claude,codex,agy,opencode)
#   --agent <name>   Add one agent to install/stage (repeatable)
#   --profile <name> Org profile to install into {tools,policy}.d (minimal, penguintech, or dir path)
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
  scripts/setup-gshell.sh [--agents <csv>] [--agent <name>] [--profile <minimal|penguintech|dir>] [--dry-run] [--build-rootfs] [--skip-rootfs] [--skip-searxng] [--skip-mcp] [--skip-service] [--skip-aliases] [--skip-gvisor] [--skip-orca-plugin] [--force-config] [--help]
  scripts/setup-gshell.sh --firecrawl-only [--dry-run]   (same as: make firecrawl)

Environment:
  GSHELL_INSTALL_DIR   Destination bin dir (default: ~/.local/bin)
  GSHELL_CONFIG_DIR    Destination config dir (default: ~/.config/gshell)
  GSHELL_ASSET_DIR     Pre-staged offline asset directory (sha256-verified)
  GSHELL_ROOTFS_DIR    Unpacked guest rootfs dir (default: ~/.local/share/gshell/rootfs)
  GSHELL_AGENTS_DIR    Per-agent staging root dir (default: ~/.local/share/gshell/agents)
  GSHELL_AGENTS        Default comma-separated agent selection (default: claude,codex,agy,opencode)
  GSHELL_PROFILE       Default config profile: minimal, penguintech, or dir path (default: minimal)
EOF
}

# normalize_agent_name <raw> — map alias (antigravity -> agy) and reject unknown values.
normalize_agent_name() {
  local raw
  raw="$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')"
  case "$raw" in
    claude|codex|agy|opencode) echo "$raw" ;;
    antigravity) echo "agy" ;;
    *) err "setup-gshell: unknown agent '$1' (expected claude, codex, agy, antigravity, or opencode)" ;;
  esac
}

# parse_agents_csv <csv> — validate and deduplicate a comma-separated agent list.
parse_agents_csv() {
  local raw="$1" old_ifs="$IFS" item norm out=""
  [ -n "$raw" ] || err "setup-gshell: --agents requires a non-empty list" || return 1
  IFS=','
  for item in $raw; do
    IFS="$old_ifs"
    item="$(printf '%s' "$item" | tr -d '[:space:]')"
    [ -n "$item" ] || err "setup-gshell: empty entry in agent list '${raw}'" || return 1
    norm="$(normalize_agent_name "$item")" || return 1
    case " $out " in
      *" $norm "*) ;;
      *) out="${out:+${out} }${norm}" ;;
    esac
    IFS=','
  done
  IFS="$old_ifs"
  echo "$out"
}

# agent_keychain_keys <agent> — return minimal comma-separated secret keys for one agent.
agent_keychain_keys() {
  case "$1" in
    claude)   echo "ANTHROPIC_API_KEY,GITHUB_TOKEN" ;;
    codex)    echo "OPENAI_API_KEY,GITHUB_TOKEN" ;;
    agy)      echo "GEMINI_API_KEY,GITHUB_TOKEN" ;;
    opencode) echo "ANTHROPIC_API_KEY,OPENAI_API_KEY,GEMINI_API_KEY,GITHUB_TOKEN" ;;
    *) err "setup-gshell: unknown agent '$1'" ;;
  esac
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
  case "$1" in
    linux-amd64)
      echo "${GVISOR_LINUX_BASE_URL}/x86_64/gvisor.tar.bz2"
      ;;
    linux-arm64)
      echo "${GVISOR_LINUX_BASE_URL}/aarch64/gvisor.tar.bz2"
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

# file_sha256 <path> — print lowercase sha256 hex digest of a file, or "missing" if absent.
file_sha256() {
  local path="$1"
  if [ ! -f "$path" ]; then
    echo "missing"
    return 0
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$path" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$path" | awk '{print $1}'
  else
    python3 -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$path"
  fi
}

# atomic_install <mode> <src> <dst> — stage to a temp file in dst's dir and mv -f so running binaries keep their inode.
atomic_install() {
  local mode="$1" src="$2" dst="$3" dst_dir tmp
  dst_dir="$(dirname "$dst")"
  mkdir -p "$dst_dir"
  if [ -f "$dst" ] && [ ! -L "$dst" ] && cmp -s "$src" "$dst"; then
    chmod "$mode" "$dst" 2>/dev/null || true
    return 0
  fi
  tmp="$(mktemp "${dst_dir}/.$(basename "$dst").tmp.XXXXXX")"
  if ! install -m "$mode" "$src" "$tmp" || ! mv -f "$tmp" "$dst"; then
    rm -f "$tmp"
    return 1
  fi
}

# install_runsc_from_tarbz2 <archive> <sha256> <dest_dir> — verify sha256 and extract runsc + gvisor-bin/* via python3 tarfile.
install_runsc_from_tarbz2() {
  local archive="$1" sha="$2" dest="$3" work helper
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
extracted_runsc = False
with tarfile.open(archive_path, "r:bz2") as tf:
    for member in tf.getmembers():
        if not member.isfile():
            continue
        clean = member.name.lstrip("./")
        parts = clean.split("/")
        if ".." in parts or os.path.isabs(member.name) or not parts:
            continue
        if parts == ["runsc"]:
            src = tf.extractfile(member)
            if src is None:
                continue
            out_path = os.path.join(work_dir, "runsc")
            with open(out_path, "wb") as out_f:
                shutil.copyfileobj(src, out_f)
            extracted_runsc = True
        elif len(parts) == 2 and parts[0] == "gvisor-bin" and parts[1] not in ("", "."):
            src = tf.extractfile(member)
            if src is None:
                continue
            bin_dir = os.path.join(work_dir, "gvisor-bin")
            os.makedirs(bin_dir, exist_ok=True)
            out_path = os.path.join(bin_dir, parts[1])
            with open(out_path, "wb") as out_f:
                shutil.copyfileobj(src, out_f)

if not extracted_runsc:
    sys.stderr.write(f"runsc binary not found inside {archive_path}\n")
    sys.exit(1)
PY
  then
    rm -rf "$work"
    err "setup-gshell: failed to extract runsc from ${archive}" || return 1
  fi

  atomic_install 0755 "${work}/runsc" "${dest}/runsc"
  if [ -d "${work}/gvisor-bin" ]; then
    mkdir -p "${dest}/gvisor-bin"
    for helper in "${work}/gvisor-bin"/*; do
      [ -f "$helper" ] || continue
      atomic_install 0755 "$helper" "${dest}/gvisor-bin/$(basename "$helper")"
    done
  fi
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
    if [ ! -f "$tarball" ] && [ -f "${GSHELL_ASSET_DIR}/gvisor.tar.bz2" ]; then
      tarball="${GSHELL_ASSET_DIR}/gvisor.tar.bz2"
    fi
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
    atomic_install 0755 "${GSHELL_ASSET_DIR}/sentrydarwin" "${dest}/sentrydarwin"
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
  atomic_install 0755 "$built_bin" "${dest}/sentrydarwin"
  if command -v codesign >/dev/null 2>&1 && [ -f "${src_dir}/cmd/sentrydarwin/entitlements.plist" ]; then
    codesign --entitlements "${src_dir}/cmd/sentrydarwin/entitlements.plist" -f --sign - "${dest}/sentrydarwin"
    ok "Signed ${dest}/sentrydarwin with Hypervisor.framework entitlements"
  fi
  rm -rf "$src_dir"
  ok "Installed ${dest}/sentrydarwin"
}

# resolve_config_source_dir <repo_root> — support both git checkout and packaged share layouts.
resolve_config_source_dir() {
  local repo_root="$1"
  if [ -d "${repo_root}/config/gshell" ]; then
    echo "${repo_root}/config/gshell"
  else
    echo "${repo_root}/config"
  fi
}

# install_rust_binaries <repo_root> <dest_dir> <dry_run>
install_rust_binaries() {
  local repo_root="$1" dest="$2" dry_run="$3" bin src cand_dir
  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would build/install gshell, gshelld, gshell-guest into ${dest}"
    return 0
  fi

  mkdir -p "$dest"
  if [ -n "${GSHELL_ASSET_DIR:-}" ] && [ -f "${GSHELL_ASSET_DIR}/gshell" ] && [ -f "${GSHELL_ASSET_DIR}/gshelld" ] && [ -f "${GSHELL_ASSET_DIR}/gshell-guest" ]; then
    for bin in gshell gshelld gshell-guest; do
      atomic_install 0755 "${GSHELL_ASSET_DIR}/${bin}" "${dest}/${bin}"
      ok "Installed pre-staged ${dest}/${bin}"
    done
    return 0
  fi

  if command -v cargo >/dev/null 2>&1 && [ -f "${repo_root}/Cargo.toml" ]; then
    local target_dir meta_dir
    target_dir="${CARGO_TARGET_DIR:-}"
    if [ -z "$target_dir" ]; then
      if meta_dir="$(cargo metadata --manifest-path "${repo_root}/Cargo.toml" --format-version=1 --no-deps 2>/dev/null | python3 -c 'import json, sys; print(json.load(sys.stdin).get("target_directory", ""))' 2>/dev/null)" && [ -n "$meta_dir" ]; then
        target_dir="$meta_dir"
      fi
    fi
    target_dir="${target_dir:-${repo_root}/target}"
    info "Building gshell workspace release binaries..."
    cargo build --release --manifest-path "${repo_root}/Cargo.toml"
    for bin in gshell gshelld gshell-guest; do
      src="${target_dir}/release/${bin}"
      [ -f "$src" ] || err "setup-gshell: built binary missing at ${src}" || return 1
      atomic_install 0755 "$src" "${dest}/${bin}"
      ok "Installed ${dest}/${bin}"
    done
    return 0
  fi

  # Packaged install fallback (.deb/.rpm/.pkg/.tar.gz without Cargo.toml).
  for cand_dir in "$dest" "${repo_root}/../../bin" "${repo_root}/bin" "/usr/bin" "/usr/local/bin"; do
    if [ -x "${cand_dir}/gshell" ] && [ -x "${cand_dir}/gshelld" ] && [ -x "${cand_dir}/gshell-guest" ]; then
      if [ "$(cd "$cand_dir" 2>/dev/null && pwd)" = "$(cd "$dest" 2>/dev/null && pwd)" ]; then
        ok "Using pre-installed gshell binaries in ${dest}"
      else
        for bin in gshell gshelld gshell-guest; do
          atomic_install 0755 "${cand_dir}/${bin}" "${dest}/${bin}"
          ok "Installed packaged ${dest}/${bin} (from ${cand_dir})"
        done
      fi
      return 0
    fi
  done

  err "setup-gshell: cargo not available and pre-staged/packaged binaries not found" || return 1
}

# install_default_config <repo_root> <config_dir> <dest_bin_dir> <force_config> <dry_run> [agents_csv] [profile]
install_default_config() {
  local repo_root="$1" config_dir="$2" dest="$3" force_cfg="$4" dry_run="$5"
  local agents_csv="${6:-claude,codex,agy,opencode}"
  local profile="${7:-minimal}"
  local agent_list cfg_src_dir
  agent_list="$(parse_agents_csv "$agents_csv")" || return 1
  cfg_src_dir="$(resolve_config_source_dir "$repo_root")"
  local cfg_name cfg_src cfg_dst
  local helper_src="${repo_root}/scripts/gshell-keychain-env.sh"
  local helper_dst="${dest}/gshell-keychain-env"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would ensure drop-in dirs ${config_dir}/tools.d, ${config_dir}/policy.d, ${config_dir}/harnesses.d, and ${config_dir}/plugins"
  else
    mkdir -p "${config_dir}/tools.d" "${config_dir}/policy.d" "${config_dir}/harnesses.d" "${config_dir}/plugins"
  fi

  local mkt_src=""
  if [ -d "${repo_root}/.gshell-plugin" ] && [ -d "${repo_root}/plugins" ]; then
    mkt_src="${repo_root}"
  elif [ -d "${repo_root}/marketplace/.gshell-plugin" ] && [ -d "${repo_root}/marketplace/plugins" ]; then
    mkt_src="${repo_root}/marketplace"
  fi
  if [ -n "$mkt_src" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install bundled marketplace ${mkt_src} -> ${config_dir}/marketplace"
    else
      mkdir -p "${config_dir}/marketplace"
      rm -rf "${config_dir}/marketplace/.gshell-plugin" "${config_dir}/marketplace/plugins"
      cp -R "${mkt_src}/.gshell-plugin" "${config_dir}/marketplace/.gshell-plugin"
      cp -R "${mkt_src}/plugins" "${config_dir}/marketplace/plugins"
      ok "Installed bundled plugin marketplace: ${config_dir}/marketplace"
    fi
  fi

  for cfg_name in agent-policy.yaml tools.yaml daemon.toml; do
    cfg_src="${cfg_src_dir}/${cfg_name}"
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

  if [ -n "$profile" ] && [ "$profile" != "minimal" ]; then
    local profile_dir profile_slug p_src p_dst p_sub
    if [ -d "$profile" ]; then
      profile_dir="$profile"
      profile_slug="$(basename "$profile" | tr -cs 'A-Za-z0-9_-' '-' | sed 's/^-*//;s/-*$//')"
    elif [ -d "${cfg_src_dir}/profiles/${profile}" ]; then
      profile_dir="${cfg_src_dir}/profiles/${profile}"
      profile_slug="$(printf '%s' "$profile" | tr -cs 'A-Za-z0-9_-' '-' | sed 's/^-*//;s/-*$//')"
    else
      err "setup-gshell: unknown profile '${profile}' (expected minimal, penguintech, or an existing directory)" || return 1
    fi
    [ -n "$profile_slug" ] || profile_slug="custom"
    for p_sub in "tools.yaml:tools.d" "agent-policy.yaml:policy.d"; do
      p_src="${profile_dir}/${p_sub%%:*}"
      p_dst="${config_dir}/${p_sub##*:}/10-profile-${profile_slug}.yaml"
      if [ ! -f "$p_src" ]; then
        continue
      fi
      if [ "$dry_run" = "1" ]; then
        info "[dry-run] Would install profile overlay ${p_src} -> ${p_dst}"
      elif [ -f "$p_dst" ] && [ "$force_cfg" != "1" ]; then
        ok "Existing profile overlay preserved at ${p_dst} (pass --force-config to overwrite)"
      else
        mkdir -p "$(dirname "$p_dst")"
        install -m 0644 "$p_src" "$p_dst"
        ok "Installed profile overlay: ${p_dst}"
      fi
    done
  fi

  if [ -f "$helper_src" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install keychain helper ${helper_src} -> ${helper_dst}"
    else
      mkdir -p "$dest"
      atomic_install 0755 "$helper_src" "$helper_dst"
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
      atomic_install 0755 "$mcp_src" "$mcp_dst"
      ok "Installed safe-fetch MCP server: ${mcp_dst}"
    fi
  fi

  local safe_docker_src="${repo_root}/mcp/safe-fetch/safe_docker.py"
  local safe_docker_dst="${dest}/gshell_safe_docker.py"
  if [ -f "$safe_docker_src" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install safe-docker helper ${safe_docker_src} -> ${safe_docker_dst}"
    else
      mkdir -p "$dest"
      atomic_install 0644 "$safe_docker_src" "$safe_docker_dst"
      ok "Installed safe-docker helper: ${safe_docker_dst}"
    fi
  fi

  local gw_src="${repo_root}/mcp/http-bridge/http_mcp_bridge.py"
  local gw_dst="${dest}/gshell-mcp-bridge"
  if [ -f "$gw_src" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install HTTP/OAuth2 MCP bridge ${gw_src} -> ${gw_dst}"
    else
      mkdir -p "$dest"
      atomic_install 0755 "$gw_src" "$gw_dst"
      ok "Installed HTTP/OAuth2 MCP bridge: ${gw_dst}"
    fi
  fi

  local kp_src="${repo_root}/kube/kube_proxy.py"
  local kp_dst="${dest}/gshell-kube-proxy"
  if [ -f "$kp_src" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install Kubernetes API proxy ${kp_src} -> ${kp_dst}"
    else
      mkdir -p "$dest"
      atomic_install 0755 "$kp_src" "$kp_dst"
      ok "Installed Kubernetes API proxy: ${kp_dst}"
    fi
  fi

  local agent agent_dot agent_keys wrap_dst shim_dst agy_args_block="" exec_tail
  for agent in $agent_list; do
    case "$agent" in
      claude)   agent_dot=".claude" ;;
      codex)    agent_dot=".codex" ;;
      agy)      agent_dot=".gemini" ;;
      opencode) agent_dot=".config/opencode" ;;
    esac
    agy_args_block=""
    exec_tail="\"\$@\""
    if [ "$agent" = "agy" ]; then
      agy_args_block="$(cat <<'AGY_EOF'

if [ -d "${_orca_cfg}" ]; then
  if [ "$#" -gt 0 ]; then
    _expect_agy_data=0
    for _arg in "$@"; do
      if [ "$_expect_agy_data" = "1" ]; then
        case "$_arg" in
          "${_orca_cfg}/agy-sessions"|"${_orca_cfg}/agy-sessions/"*)
            mkdir -p "${_orca_cfg}/agy-sessions" 2>/dev/null || true
            ;;
          "${_orca_cfg}/agy-discovery"|"${_orca_cfg}/agy-discovery/"*)
            mkdir -p "${_orca_cfg}/agy-discovery" 2>/dev/null || true
            ;;
        esac
        _expect_agy_data=0
        continue
      fi
      case "$_arg" in
        --) break ;;
        --app-data-dir|--app_data_dir) _expect_agy_data=1 ;;
        --app-data-dir=*|--app_data_dir=*)
          case "${_arg#*=}" in
            "${_orca_cfg}/agy-sessions"|"${_orca_cfg}/agy-sessions/"*)
              mkdir -p "${_orca_cfg}/agy-sessions" 2>/dev/null || true
              ;;
            "${_orca_cfg}/agy-discovery"|"${_orca_cfg}/agy-discovery/"*)
              mkdir -p "${_orca_cfg}/agy-discovery" 2>/dev/null || true
              ;;
          esac
          ;;
      esac
    done
  fi
  for _agy_orca_sub in agy-sessions agy-discovery; do
    if _agy_orca_dir="$(cd "${_orca_cfg}/${_agy_orca_sub}" 2>/dev/null && pwd -P)"; then
      case "$_agy_orca_dir" in
        *:*) ;;
        *) _extra_args+=(--mount "${_agy_orca_dir}:${_agy_orca_dir}:rw") ;;
      esac
    fi
  done
fi

_agent_args=()
_agy_no_server=1
case "${GSHELL_AGY_SHARED_SERVER:-0}" in
  1|[Tt][Rr][Uu][Ee]) _agy_no_server=0 ;;
esac
if [ "$#" -gt 0 ]; then
  for _arg in "$@"; do
    case "$_arg" in
      --) break ;;
      --server|--server=*|--no-server|server) _agy_no_server=0 ;;
    esac
  done
fi
if [ "$_agy_no_server" = "1" ]; then
  _agent_args+=(--no-server)
fi
AGY_EOF
)"
      exec_tail="\${_agent_args[@]+\"\${_agent_args[@]}\"} \"\$@\""
    fi
    agent_keys="$(agent_keychain_keys "$agent")"
    wrap_dst="${dest}/gshell-wrap-${agent}"
    shim_dst="${dest}/g${agent}"
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install agent wrapper ${wrap_dst} (--agent ${agent} --agent-dot ${agent_dot} --keys ${agent_keys}) and symlink ${shim_dst} -> gshell-wrap-${agent}"
    else
      mkdir -p "$dest"
      cat > "$wrap_dst" <<EOF
#!/usr/bin/env bash
# Wrapper for IDE / custom-command launchers (e.g. Orca) and g${agent} CLI to run ${agent} inside gshell.
set -euo pipefail

KEYCHAIN_ENV="\${GSHELL_KEYCHAIN_ENV:-${dest}/gshell-keychain-env}"
GSHELL_BIN="\${GSHELL_BIN:-${dest}/gshell}"
POLICY="\${GSHELL_POLICY:-${config_dir}/agent-policy.yaml}"

_extra_args=()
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
if _scratch_tmp="\$(cd "\${_orca_cfg}/chat-scratch" 2>/dev/null && pwd -P)"; then
  _scratch_root="\$_scratch_tmp"
fi
_visuals_root=""
if _visuals_tmp="\$(cd "\${_orca_cfg}/chat-visuals" 2>/dev/null && pwd -P)"; then
  _visuals_root="\$_visuals_tmp"
fi
_orca_cfg_canon=""
if _orca_cfg_tmp="\$(cd "\${_orca_cfg}" 2>/dev/null && pwd -P)"; then
  _orca_cfg_canon="\$_orca_cfg_tmp"
fi
if _orca_shim="\$(cd "\${_orca_cfg}/linux-orca-cli-shim" 2>/dev/null && pwd -P)"; then
  case "\$_orca_shim" in
    *:*) ;;
    *) _extra_args+=(--mount "\${_orca_shim}:\${_orca_shim}:ro") ;;
  esac
fi
if [ -d /opt/Orca ]; then
  if _orca_app="\$(cd /opt/Orca 2>/dev/null && pwd -P)"; then
    case "\$_orca_app" in
      *:*) ;;
      *) _extra_args+=(--mount "\${_orca_app}:\${_orca_app}:ro") ;;
    esac
  fi
fi
for _orca_sub in claude-hook-plugin claude-agent-view; do
  if _orca_sub_dir="\$(cd "\${_orca_cfg}/\${_orca_sub}" 2>/dev/null && pwd -P)"; then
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
_home_canon=""
if [ -n "\${HOME:-}" ] && _home_tmp="\$(cd "\$HOME" 2>/dev/null && pwd -P)"; then
  _home_canon="\$_home_tmp"
fi
_mounted_dirs=" "
_add_dir_mount() {
  local _raw="\$1" _mode="\${2:-rw}" _cand="" _cand_tmp="" _allow=0 _rel=""
  [ -n "\$_raw" ] || return 0
  if [ -f "\$_raw" ] && [ ! -d "\$_raw" ]; then
    _raw="\$(dirname "\$_raw")"
  fi
  if _cand_tmp="\$(cd "\$_raw" 2>/dev/null && pwd -P)"; then
    _cand="\$_cand_tmp"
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

if _git_name="\$(git config user.name 2>/dev/null)" && [ -n "\$_git_name" ]; then
  _extra_args+=(--env "GIT_AUTHOR_NAME=\${_git_name}" --env "GIT_COMMITTER_NAME=\${_git_name}")
fi
if _git_email="\$(git config user.email 2>/dev/null)" && [ -n "\$_git_email" ]; then
  _extra_args+=(--env "GIT_AUTHOR_EMAIL=\${_git_email}" --env "GIT_COMMITTER_EMAIL=\${_git_email}")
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
  1|[Tt][Rr][Uu][Ee])
    _extra_args+=(--debug)
    ;;
esac${agy_args_block}

if [ -x "\$KEYCHAIN_ENV" ]; then
  exec "\$KEYCHAIN_ENV" --keys "${agent_keys}" -- "\$GSHELL_BIN" run --policy "\$POLICY" --agent "${agent}" --agent-dot "${agent_dot}" \${_extra_args[@]+"\${_extra_args[@]}"} -- ${agent} ${exec_tail}
fi
exec "\$GSHELL_BIN" run --policy "\$POLICY" --agent "${agent}" --agent-dot "${agent_dot}" \${_extra_args[@]+"\${_extra_args[@]}"} -- ${agent} ${exec_tail}
EOF
      chmod 0755 "$wrap_dst"
      ln -sfn "gshell-wrap-${agent}" "$shim_dst"
      ok "Installed IDE agent wrapper: ${wrap_dst} (symlink: ${shim_dst})"
    fi
  done
}

# setup_keys_and_keychain <config_dir> <dest_bin_dir> <dry_run> [agents_csv]
setup_keys_and_keychain() {
  local config_dir="$1" dest="$2" dry_run="$3"
  local agents_csv="${4:-claude,codex,agy,opencode}"
  local agent_list seed_keys="" agent a_keys old_ifs="$IFS" k
  agent_list="$(parse_agents_csv "$agents_csv")" || return 1
  for agent in $agent_list; do
    a_keys="$(agent_keychain_keys "$agent")"
    IFS=','
    for k in $a_keys; do
      IFS="$old_ifs"
      case " $seed_keys " in
        *" $k "*) ;;
        *) seed_keys="${seed_keys:+${seed_keys} }${k}" ;;
      esac
      IFS=','
    done
    IFS="$old_ifs"
  done
  local keys_file="${config_dir}/keys.env"
  local helper="${dest}/gshell-keychain-env"
  local key val

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would ensure 0600 ${keys_file} (keys: ${seed_keys}) and sync keys to system keychain"
    return 0
  fi

  mkdir -p "$config_dir"
  if [ ! -f "$keys_file" ]; then
    (
      umask 077
      {
        echo "# PenguinTech gshell local API keys backup (chmod 0600 — never commit)"
        echo "# Populated keys are synced to the system keychain (service: penguintech-gshell)."
        for key in $seed_keys; do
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

# configure_agy_settings <dry_run> — trust /workspace and set solarized dark in agy settings.
# Leaves enableTerminalSandbox untouched because gshell supports nested Landlock + userns.
configure_agy_settings() {
  local dry_run="$1" settings_path="${HOME}/.gemini/antigravity-cli/settings.json"
  [ -f "$settings_path" ] || return 0
  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would ensure /workspace trusted and colorScheme=solarized dark in ${settings_path}"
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
if "/workspace" not in tw:
    tw.append("/workspace")
    data["trustedWorkspaces"] = tw
    changed = True
if data.get("colorScheme") != "solarized dark":
    data["colorScheme"] = "solarized dark"
    changed = True

if changed:
    with open(path, "w", encoding="utf-8") as f:
        json.dump(data, f, indent=2)
        f.write("\n")
PY
  ok "Configured agy settings (trusted /workspace, colorScheme=solarized dark)"
}

# configure_agent_mcp_servers <dest_bin_dir> <dry_run> <force_cfg> [agents_csv] [config_dir]
# Non-destructively registers penguintech-safe-fetch and enabled policy mcp_servers across selected agent configs.
configure_agent_mcp_servers() {
  local dest="$1" dry_run="$2" force_cfg="$3"
  local agents_csv="${4:-claude,codex,agy,opencode}"
  local config_dir="${5:-${GSHELL_CONFIG_DIR:-${HOME}/.config/gshell}}"
  local agent_list mcp_cmd="gshell-safe-fetch-mcp" gw_cmd="gshell-mcp-bridge"
  agent_list="$(parse_agents_csv "$agents_csv")" || return 1

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would register penguintech-safe-fetch (${mcp_cmd}) and enabled policy MCPs from ${config_dir} via ${gw_cmd} for agents: ${agent_list}"
    return 0
  fi

  python3 - "$HOME" "$mcp_cmd" "$gw_cmd" "$force_cfg" "$agent_list" "$config_dir" "${GSHELL_ORG_CONFIG_DIR:-/etc/gshell}" <<'PY'
import json
import os
import re
import sys

home, mcp_cmd, gw_cmd, force_str, agent_list_str, config_dir, org_dir = sys.argv[1:8]
force = force_str == "1"
agents = set(agent_list_str.split())
server_name_re = re.compile(r"^[A-Za-z0-9._-]{1,64}$")


def expand_tilde(raw: str) -> str:
    if raw.startswith("~/"):
        return os.path.join(home, raw[2:])
    return raw


def load_policy_mcp_servers() -> tuple[list[tuple[str, str, list[str], set[str] | None, set[str]]], set[str]]:
    policy_files: list[str] = []
    base = os.path.join(config_dir, "agent-policy.yaml")
    if os.path.isfile(base):
        policy_files.append(base)
    org_base = os.path.join(org_dir, "agent-policy.yaml")
    if os.path.isfile(org_base):
        policy_files.append(org_base)
    for drop_dir in (os.path.join(org_dir, "policy.d"), os.path.join(config_dir, "policy.d")):
        if os.path.isdir(drop_dir):
            for name in sorted(os.listdir(drop_dir)):
                if name.endswith((".yaml", ".yml")):
                    p = os.path.join(drop_dir, name)
                    if os.path.isfile(p):
                        policy_files.append(p)
    local_ov = os.path.join(config_dir, "agent-policy.local.yaml")
    if os.path.isfile(local_ov):
        policy_files.append(local_ov)

    # Always keep the baseline safe-fetch MCP registered.
    enabled: list[tuple[str, str, list[str], set[str] | None, set[str]]] = [
        ("penguintech-safe-fetch", mcp_cmd, [], None, set())
    ]
    disabled: set[str] = set()

    if not policy_files:
        enabled.append(("github", gw_cmd, ["--server", "github"], None, set()))
        return enabled, disabled

    try:
        import yaml  # type: ignore[import-untyped]
    except ImportError:
        sys.stderr.write("[WARN]  PyYAML unavailable; registering default github MCP only\n")
        enabled.append(("github", gw_cmd, ["--server", "github"], None, set()))
        return enabled, disabled

    merged: dict[str, dict] = {}
    for path in policy_files:
        try:
            with open(path, "r", encoding="utf-8") as fh:
                doc = yaml.safe_load(fh)
        except (OSError, yaml.YAMLError) as exc:
            sys.stderr.write(f"[WARN]  Skipping unreadable policy {path}: {exc}\n")
            continue
        if not isinstance(doc, dict):
            continue
        mcp_map = doc.get("mcp_servers")
        if not isinstance(mcp_map, dict):
            continue
        for srv_name, srv_val in mcp_map.items():
            if not isinstance(srv_name, str) or not server_name_re.match(srv_name) or srv_name in {".", ".."}:
                continue
            if srv_val is None:
                merged.pop(srv_name, None)
                disabled.add(srv_name)
                continue
            if not isinstance(srv_val, dict):
                continue
            disabled.discard(srv_name)
            if srv_val.get("replace") is True or srv_name not in merged:
                merged[srv_name] = dict(srv_val)
            else:
                dst = merged[srv_name]
                for k, v in srv_val.items():
                    if k == "replace":
                        continue
                    if isinstance(v, dict) and isinstance(dst.get(k), dict):
                        sub = dict(dst[k])
                        sub.update(v)
                        dst[k] = sub
                    else:
                        dst[k] = v

    for srv_name in sorted(merged.keys()):
        rule = merged[srv_name]
        if rule.get("enabled", True) is False:
            disabled.add(srv_name)
            continue
        transport = str(rule.get("transport") or "http")
        direct_cmds: set[str] = set()
        if transport == "stdio":
            raw_cmd = str(rule.get("command") or "").strip()
            if not raw_cmd:
                continue
            expanded = expand_tilde(raw_cmd)
            if not os.path.isfile(expanded):
                sys.stderr.write(f"[INFO]  Skipping {srv_name} MCP (stdio command not installed: {expanded})\n")
                continue
            direct_cmds.add(raw_cmd)
            direct_cmds.add(expanded)
        elif transport != "http":
            continue
        raw_agents = rule.get("agents")
        allowed_agents: set[str] | None = None
        if isinstance(raw_agents, list) and raw_agents:
            norm = set()
            for a in raw_agents:
                if isinstance(a, str):
                    al = a.strip().lower()
                    norm.add("agy" if al == "antigravity" else al)
            if norm:
                allowed_agents = norm
        enabled.append((srv_name, gw_cmd, ["--server", srv_name], allowed_agents, direct_cmds))
    return enabled, disabled


servers, disabled_servers = load_policy_mcp_servers()


def is_bridged_entry(cmd: object, args: object, server_key: str) -> bool:
    return (
        isinstance(cmd, str)
        and cmd == gw_cmd
        and isinstance(args, list)
        and args == ["--server", server_key]
    )


def update_json_file(
    path: str,
    top_key: str,
    agent_name: str,
    entry_builder,
    cmd_extractor,
    chmod_0600_on_create: bool = False,
) -> None:
    existed = os.path.exists(path)
    data = {}
    if existed:
        try:
            with open(path, "r", encoding="utf-8") as fh:
                loaded = json.load(fh)
            if isinstance(loaded, dict):
                data = loaded
            else:
                sys.stderr.write(f"[WARN]  Skipping {path}: root JSON is not an object\n")
                return
        except (OSError, ValueError) as exc:
            sys.stderr.write(f"[WARN]  Skipping {path}: invalid JSON ({exc})\n")
            return
    section = data.get(top_key)
    if section is None:
        section = {}
        data[top_key] = section
    elif not isinstance(section, dict):
        sys.stderr.write(f"[WARN]  Skipping {path}: '{top_key}' is not a JSON object\n")
        return
    changed = False
    for server_key, cmd, args, allowed_agents, direct_cmds in servers:
        if allowed_agents is not None and agent_name not in allowed_agents:
            continue
        entry = entry_builder(cmd, args)
        if server_key in section:
            existing_cmd, existing_args = cmd_extractor(section[server_key])
            is_direct_upgrade = isinstance(existing_cmd, str) and existing_cmd in direct_cmds
            if not force and not is_direct_upgrade:
                sys.stderr.write(f"[OK]    Existing {server_key} MCP entry preserved in {path}\n")
                continue
        if section.get(server_key) == entry:
            sys.stderr.write(f"[OK]    {server_key} MCP entry already up to date in {path}\n")
            continue
        section[server_key] = entry
        changed = True
        sys.stderr.write(f"[OK]    Registered {server_key} MCP in {path}\n")
    for dis_key in sorted(disabled_servers):
        if dis_key in section:
            existing_cmd, existing_args = cmd_extractor(section[dis_key])
            if is_bridged_entry(existing_cmd, existing_args, dis_key):
                del section[dis_key]
                changed = True
                sys.stderr.write(f"[OK]    Removed disabled {dis_key} MCP from {path}\n")
    if changed:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as fh:
            json.dump(data, fh, indent=2)
            fh.write("\n")
        if not existed and chmod_0600_on_create:
            os.chmod(path, 0o600)


def update_codex_toml(path: str) -> None:
    existed = os.path.exists(path)
    raw = ""
    if existed:
        with open(path, "r", encoding="utf-8") as fh:
            raw = fh.read()
    changed = False
    for server_key, cmd, args, allowed_agents, direct_cmds in servers:
        if allowed_agents is not None and "codex" not in allowed_agents:
            continue
        args_toml = ", ".join(f'"{a}"' for a in args)
        block = (
            f"[mcp_servers.{server_key}]\n"
            f'command = "{cmd}"\n'
            f"args = [{args_toml}]\n"
        )
        header_re = re.compile(rf"(?m)^\[mcp_servers\.{re.escape(server_key)}\][ \t]*\r?\n")
        match = header_re.search(raw)
        if match:
            next_header = re.search(r"(?m)^\[", raw[match.end():])
            end_pos = match.end() + next_header.start() if next_header else len(raw)
            section_body = raw[match.end():end_pos]
            cmd_match = re.search(r'(?m)^command\s*=\s*"([^"]*)"', section_body)
            is_direct_upgrade = bool(cmd_match and cmd_match.group(1) in direct_cmds)
            if not force and not is_direct_upgrade:
                sys.stderr.write(f"[OK]    Existing {server_key} MCP entry preserved in {path}\n")
                continue
            raw = raw[:match.start()] + block + "\n" + raw[end_pos:].lstrip("\n")
        else:
            sep = "" if (not raw or raw.endswith("\n\n")) else ("\n" if raw.endswith("\n") else "\n\n")
            raw = raw + sep + block
        changed = True
        sys.stderr.write(f"[OK]    Registered {server_key} MCP in {path}\n")
    for dis_key in sorted(disabled_servers):
        header_re = re.compile(rf"(?m)^\[mcp_servers\.{re.escape(dis_key)}\][ \t]*\r?\n")
        match = header_re.search(raw)
        if match:
            next_header = re.search(r"(?m)^\[", raw[match.end():])
            end_pos = match.end() + next_header.start() if next_header else len(raw)
            body = raw[match.end():end_pos]
            if f'command = "{gw_cmd}"' in body and f'"--server", "{dis_key}"' in body:
                raw = raw[:match.start()] + raw[end_pos:].lstrip("\n")
                changed = True
                sys.stderr.write(f"[OK]    Removed disabled {dis_key} MCP from {path}\n")
    if changed:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(raw)


def _std_extractor(entry: object) -> tuple[object, object]:
    if not isinstance(entry, dict):
        return None, None
    return entry.get("command"), entry.get("args")


def _opencode_extractor(entry: object) -> tuple[object, object]:
    if not isinstance(entry, dict):
        return None, None
    cmdline = entry.get("command")
    if isinstance(cmdline, list) and cmdline:
        return cmdline[0], cmdline[1:]
    return None, None


if "claude" in agents:
    update_json_file(
        os.path.join(home, ".claude.json"),
        "mcpServers",
        "claude",
        lambda cmd, args: {"type": "stdio", "command": cmd, "args": args},
        _std_extractor,
        chmod_0600_on_create=True,
    )
if "codex" in agents:
    update_codex_toml(os.path.join(home, ".codex", "config.toml"))
if "agy" in agents:
    update_json_file(
        os.path.join(home, ".gemini", "config", "mcp_config.json"),
        "mcpServers",
        "agy",
        lambda cmd, args: {"command": cmd, "args": args},
        _std_extractor,
    )
if "opencode" in agents:
    update_json_file(
        os.path.join(home, ".config", "opencode", "opencode.json"),
        "mcp",
        "opencode",
        lambda cmd, args: {"type": "local", "command": [cmd] + args, "enabled": True},
        _opencode_extractor,
    )
PY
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
  elif command -v podman >/dev/null 2>&1; then
    rt="podman"
  else
    warn "Neither nerdctl, docker, nor podman found — skipping local SearXNG setup"
    return 0
  fi

  local cfg_src_sx
  cfg_src_sx="$(resolve_config_source_dir "$repo_root")/searxng-settings.yml"
  mkdir -p "$searx_dir"
  if [ ! -f "$settings_dst" ] && [ -f "$cfg_src_sx" ]; then
    secret="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
    sed "s|__SEARXNG_SECRET_KEY__|${secret}|" "$cfg_src_sx" > "$settings_dst"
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

# firecrawl_pin_image <runtime> <tag> — pull tag and print its repo@sha256 reference from RepoDigests.
firecrawl_pin_image() {
  local rt="$1" tag="$2" digest
  "$rt" pull "$tag" >&2 || err "setup-gshell: failed to pull ${tag}" || return 1
  digest="$("$rt" image inspect --format '{{range .RepoDigests}}{{.}} {{end}}' "$tag" 2>/dev/null | tr ' ' '\n' | grep -m 1 '@sha256:' || true)"
  [ -n "$digest" ] || err "setup-gshell: no RepoDigests found for ${tag}; refusing to pin" || return 1
  printf '%s\n' "$digest"
}

# firecrawl_egress_blocked <runtime> <env_file> <compose_file> <service>
# Succeeds only when the service container reports that a direct connection was blocked.
# Some runtimes may ignore `internal: true`, so isolation is tested rather than assumed.
firecrawl_egress_blocked() {
  local rt="$1" env_file="$2" compose_file="$3" svc="$4" attempt=0 out="" probe
  probe='const s=require("net").connect({host:"1.1.1.1",port:443});const d=m=>{console.log(m);process.exit(0)};s.on("connect",()=>d("egress-open"));s.on("error",()=>d("egress-blocked"));setTimeout(()=>d("egress-blocked"),4000);'
  while [ "$attempt" -lt 10 ]; do
    out="$("$rt" compose --env-file "$env_file" -f "$compose_file" exec -T "$svc" node -e "$probe" 2>/dev/null | tr -d '\r' || true)"
    case "$out" in
      egress-blocked) return 0 ;;
      egress-open) return 1 ;;
    esac
    attempt=$((attempt + 1))
    sleep "${GSHELL_FIRECRAWL_PROBE_DELAY:-3}"
  done
  return 1
}

# setup_firecrawl <repo_root> <config_dir> <dry_run>
# Opt-in only (`make firecrawl`); never part of a normal setup. Errors loudly when the runtime lacks compose; never warns and skips.
setup_firecrawl() {
  local repo_root="$1" config_dir="$2" dry_run="$3" rt="" fc_dir env_dst cfg_src egress_src tmp_env redis_ref rmq_ref py_ref
  fc_dir="${config_dir}/firecrawl"
  env_dst="${fc_dir}/.env"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would install opt-in Firecrawl stack (compose project penguintech-firecrawl) into ${fc_dir} and start it on 127.0.0.1:18889"
    return 0
  fi

  if command -v nerdctl >/dev/null 2>&1; then
    rt="nerdctl"
  elif command -v docker >/dev/null 2>&1; then
    rt="docker"
  elif command -v podman >/dev/null 2>&1; then
    rt="podman"
  else
    err "setup-gshell: Firecrawl requires nerdctl, docker, or podman" || return 1
  fi
  "$rt" compose version >/dev/null 2>&1 || err "setup-gshell: Firecrawl requires '${rt} compose' (compose plugin not available)" || return 1

  cfg_src="$(resolve_config_source_dir "$repo_root")/firecrawl/compose.yaml"
  [ -f "$cfg_src" ] || err "setup-gshell: missing ${cfg_src}" || return 1
  egress_src="${repo_root}/mcp/safe-fetch/egress_proxy.py"
  [ -f "$egress_src" ] || egress_src="$(dirname "$cfg_src")/egress_proxy.py"
  [ -f "$egress_src" ] || err "setup-gshell: missing egress_proxy.py for Firecrawl" || return 1

  mkdir -p "$fc_dir"
  install -m 0644 "$cfg_src" "${fc_dir}/compose.yaml"
  install -m 0644 "$egress_src" "${fc_dir}/egress_proxy.py"
  ok "Installed Firecrawl compose file and egress proxy into ${fc_dir}"

  if [ ! -f "$env_dst" ]; then
    redis_ref="$(firecrawl_pin_image "$rt" docker.io/library/redis:7-alpine)" || return 1
    rmq_ref="$(firecrawl_pin_image "$rt" docker.io/library/rabbitmq:3-management)" || return 1
    py_ref="$(firecrawl_pin_image "$rt" docker.io/library/python:3.13-slim)" || return 1
    local pg_pw bull_key
    pg_pw="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
    bull_key="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
    tmp_env="$(mktemp "${fc_dir}/.env.XXXXXX")"
    (
      umask 077
      {
        printf 'POSTGRES_PASSWORD=%s\n' "$pg_pw"
        printf 'BULL_AUTH_KEY=%s\n' "$bull_key"
        printf 'FIRECRAWL_REDIS_IMAGE=%s\n' "$redis_ref"
        printf 'FIRECRAWL_RABBITMQ_IMAGE=%s\n' "$rmq_ref"
        printf 'FIRECRAWL_PYTHON_IMAGE=%s\n' "$py_ref"
      } > "$tmp_env"
    )
    chmod 0600 "$tmp_env"
    mv "$tmp_env" "$env_dst"
    ok "Wrote Firecrawl secrets and pinned image references: ${env_dst} (mode 0600)"
  else
    info "Keeping existing Firecrawl env file ${env_dst}"
  fi

  info "Starting Firecrawl stack (project penguintech-firecrawl) on 127.0.0.1:18889..."
  "$rt" compose --env-file "$env_dst" -f "${fc_dir}/compose.yaml" up -d >/dev/null
  local svc
  for svc in api playwright-service; do
    if ! firecrawl_egress_blocked "$rt" "$env_dst" "${fc_dir}/compose.yaml" "$svc"; then
      "$rt" compose --env-file "$env_dst" -f "${fc_dir}/compose.yaml" down >/dev/null 2>&1 || warn "Could not stop the Firecrawl stack; stop it manually"
      err "setup-gshell: could not confirm that Firecrawl '${svc}' is cut off from the internet (${rt} may ignore 'internal: true'); stack stopped" || return 1
    fi
  done
  ok "Firecrawl stack started; direct internet access confirmed blocked"
  printf 'export GSHELL_SAFE_FETCH_FIRECRAWL_URL=http://127.0.0.1:18889\n'
  info "Set GSHELL_SAFE_FETCH_FIRECRAWL_URL in the environment that launches the safe-fetch MCP (see export line above)"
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
  {
    cat <<EOF
[Unit]
Description=PenguinTech gVisor Sandbox Daemon (gshelld)
After=network-online.target

[Service]
Type=simple
Environment="GSHELL_CONFIG_DIR=${config_dir}"
Environment="PATH=${dest}:/usr/local/bin:/usr/bin:/bin"
EOF
    if [ -n "${GSHELL_CONTROL_SOCK:-}" ]; then
      printf 'Environment="GSHELL_CONTROL_SOCK=%s"\n' "$GSHELL_CONTROL_SOCK"
    fi
    if [ -n "${GSHELL_STATE_DIR:-}" ]; then
      printf 'Environment="GSHELL_STATE_DIR=%s"\n' "$GSHELL_STATE_DIR"
    fi
    cat <<EOF
ExecStart=${dest}/gshell-keychain-env --keys-file ${config_dir}/keys.env -- ${dest}/gshelld --config ${config_dir}/daemon.toml
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
EOF
  } > "$unit_file"
  ok "Installed systemd user unit: ${unit_file}"

  if command -v systemctl >/dev/null 2>&1 && systemctl --user status >/dev/null 2>&1; then
    systemctl --user daemon-reload
    systemctl --user enable penguintech-gshelld.service
    local hash_file="${config_dir}/.gshelld-restart.sha256"
    local cur_hashes prev_hashes=""
    cur_hashes="$(printf 'gshelld=%s\ndaemon.toml=%s\nunit=%s\n' \
      "$(file_sha256 "${dest}/gshelld")" \
      "$(file_sha256 "${config_dir}/daemon.toml")" \
      "$(file_sha256 "$unit_file")")"
    if [ -f "$hash_file" ]; then
      prev_hashes="$(cat "$hash_file" 2>/dev/null || true)"
    fi
    if systemctl --user is-active --quiet penguintech-gshelld.service \
      && [ -n "$prev_hashes" ] && [ "$cur_hashes" = "$prev_hashes" ] \
      && ! "${dest}/gshell" doctor 2>/dev/null | grep -qF "WARN: running gshelld"; then
      ok "gshelld unchanged; skipping restart"
      return 0
    fi
    if [ -x "${dest}/gshell" ] && "${dest}/gshell" healthcheck >/dev/null 2>&1; then
      bash "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/warn-running-sandboxes.sh" --gshell "${dest}/gshell" --mode restart || true
      if "${dest}/gshell" daemon stop >/dev/null 2>&1; then
        local _stop_i
        for _stop_i in 1 2 3 4 5 6 7 8 9 10; do
          if ! "${dest}/gshell" healthcheck >/dev/null 2>&1; then
            break
          fi
          sleep 0.2
        done
      fi
    fi
    systemctl --user restart penguintech-gshelld.service
    local hc_ok=0 _i main_pid="" hc_out=""
    for _i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
      if systemctl --user is-active --quiet penguintech-gshelld.service; then
        if main_pid="$(systemctl --user show -p MainPID --value penguintech-gshelld.service 2>/dev/null)" \
          && [ -n "$main_pid" ] && [ "$main_pid" != "0" ] \
          && [ -x "${dest}/gshell" ] \
          && hc_out="$("${dest}/gshell" healthcheck 2>/dev/null)" \
          && printf '%s\n' "$hc_out" | grep -qE "(^|[[:space:]])pid=${main_pid}([[:space:]]|$)"; then
          hc_ok=1
          break
        fi
      fi
      sleep 0.15
    done
    if [ "$hc_ok" = "1" ]; then
      mkdir -p "$config_dir"
      printf '%s\n' "$cur_hashes" > "$hash_file"
      ok "Started and verified penguintech-gshelld.service (systemd --user, MainPID=${main_pid})"
    else
      if command -v journalctl >/dev/null 2>&1; then
        if ! journalctl --user -u penguintech-gshelld.service -n 30 --no-pager >&2; then
          warn "journalctl unavailable for penguintech-gshelld.service"
        fi
      fi
      err "setup-gshell: penguintech-gshelld.service failed to start or healthcheck PID did not match MainPID=${main_pid:-none} (last healthcheck: ${hc_out:-none})" || return 1
    fi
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
    <string>--keys-file</string>
    <string>${config_dir}/keys.env</string>
    <string>--</string>
    <string>${dest}/gshelld</string>
    <string>--config</string>
    <string>${config_dir}/daemon.toml</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key>
    <string>${dest}:/usr/local/bin:/usr/bin:/bin</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
</dict>
</plist>
EOF
  ok "Installed launchd agent: ${plist_file}"

  if command -v launchctl >/dev/null 2>&1; then
    if [ -x "${dest}/gshell" ] && "${dest}/gshell" healthcheck >/dev/null 2>&1; then
      if "${dest}/gshell" daemon stop >/dev/null 2>&1; then
        local _stop_i
        for _stop_i in 1 2 3 4 5 6 7 8 9 10; do
          if ! "${dest}/gshell" healthcheck >/dev/null 2>&1; then
            break
          fi
          sleep 0.2
        done
      fi
    fi
    if launchctl list io.penguintech.gshelld >/dev/null 2>&1; then
      launchctl unload "$plist_file" >/dev/null 2>&1
    fi
    launchctl load -w "$plist_file"
    ok "Loaded io.penguintech.gshelld (launchd)"
  fi
}

# setup_shell_aliases <dest_bin_dir> <config_dir> <dry_run> [agents_csv]
setup_shell_aliases() {
  local dest="$1" config_dir="$2" dry_run="$3"
  local agents_csv="${4:-claude,codex,agy,opencode}"
  local agent_list agent rc tmp_rc
  local marker_start="# >>> penguintech-gshell >>>"
  local marker_end="# <<< penguintech-gshell <<<"
  local targets=()
  agent_list="$(parse_agents_csv "$agents_csv")" || return 1

  if [ -n "${GSHELL_RC_FILE:-}" ]; then
    targets=("$GSHELL_RC_FILE")
  else
    [ -f "$HOME/.bashrc" ] && targets+=("$HOME/.bashrc")
    [ -f "$HOME/.zshrc" ] && targets+=("$HOME/.zshrc")
    [ "${#targets[@]}" -eq 0 ] && targets+=("$HOME/.bashrc")
  fi

  for rc in "${targets[@]}"; do
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would add/update aliases for (${agent_list}) in ${rc}"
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
      for agent in $agent_list; do
        echo "alias gs-${agent}='${dest}/gshell-wrap-${agent}'"
        echo "alias g${agent}='${dest}/gshell-wrap-${agent}'"
      done
      echo "$marker_end"
    } >> "$rc"
    ok "Updated shell aliases (${agent_list}) in ${rc}"
  done
}

main() {
  local skip_rootfs=0 skip_rootfs_explicit=0 build_rootfs=0 skip_searxng=0 firecrawl_only=0 skip_mcp=0 skip_service=0 skip_aliases=0 skip_gvisor=0 skip_orca_plugin=0 force_cfg=0 dry_run=0
  local agents_csv="${GSHELL_AGENTS:-}" agent_list normalized_csv="" a
  local profile="${GSHELL_PROFILE:-minimal}"
  local platform dest config_dir repo_root

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --dry-run)      dry_run=1 ;;
      --build-rootfs) build_rootfs=1 ;;
      --skip-rootfs)  skip_rootfs=1; skip_rootfs_explicit=1 ;;
      --skip-searxng) skip_searxng=1 ;;
      --firecrawl-only) firecrawl_only=1 ;;
      --skip-mcp)     skip_mcp=1 ;;
      --skip-service) skip_service=1 ;;
      --skip-aliases) skip_aliases=1 ;;
      --skip-gvisor)  skip_gvisor=1 ;;
      --skip-orca-plugin) skip_orca_plugin=1 ;;
      --force-config) force_cfg=1 ;;
      --profile)
        [ "$#" -ge 2 ] || err "setup-gshell: --profile requires a profile name or directory"
        profile="$2"
        shift ;;
      --agents)
        [ "$#" -ge 2 ] || err "setup-gshell: --agents requires a comma-separated list"
        agents_csv="${agents_csv:+${agents_csv},}$2"
        shift ;;
      --agent)
        [ "$#" -ge 2 ] || err "setup-gshell: --agent requires an agent name"
        agents_csv="${agents_csv:+${agents_csv},}$2"
        shift ;;
      --help|-h)      usage; exit 0 ;;
      *) err "setup-gshell: unknown flag '$1' (try --help)" ;;
    esac
    shift
  done

  if [ -z "$agents_csv" ]; then
    agents_csv="claude,codex,agy,opencode"
  fi
  agent_list="$(parse_agents_csv "$agents_csv")"
  for a in $agent_list; do
    normalized_csv="${normalized_csv:+${normalized_csv},}${a}"
  done
  agents_csv="$normalized_csv"

  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  platform="$(detect_platform)"
  dest="${GSHELL_INSTALL_DIR:-$HOME/.local/bin}"
  config_dir="${GSHELL_CONFIG_DIR:-$HOME/.config/gshell}"

  case "$platform" in
    linux-amd64|linux-arm64|darwin-arm64) ;;
    *) err "setup-gshell: unsupported platform '${platform}'" ;;
  esac

  if [ "$firecrawl_only" = "1" ]; then
    setup_firecrawl "$repo_root" "$config_dir" "$dry_run"
    return 0
  fi

  info "Setting up gshell + gVisor sandbox for platform '${platform}'"
  info "Install directory: ${dest}"
  info "Config directory:  ${config_dir}"
  info "Profile:           ${profile}"
  info "Selected agents:   ${agents_csv}"

  if [ "$skip_gvisor" = "0" ]; then
    case "$platform" in
      linux-*)  setup_gvisor_linux "$platform" "$dest" "$dry_run" ;;
      darwin-*) setup_gvisor_darwin "$dest" "$dry_run" ;;
    esac
  else
    info "Skipping gVisor runtime setup (--skip-gvisor)"
  fi

  install_rust_binaries "$repo_root" "$dest" "$dry_run"
  install_default_config "$repo_root" "$config_dir" "$dest" "$force_cfg" "$dry_run" "$agents_csv" "$profile"
  setup_keys_and_keychain "$config_dir" "$dest" "$dry_run" "$agents_csv"
  case ",${agents_csv}," in
    *,agy,*) configure_agy_settings "$dry_run" ;;
  esac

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

  if [ "$skip_mcp" = "0" ]; then
    configure_agent_mcp_servers "$dest" "$dry_run" "$force_cfg" "$agents_csv" "$config_dir"
  else
    info "Skipping agent MCP registration (--skip-mcp)"
  fi

  if [ "$skip_aliases" = "0" ]; then
    setup_shell_aliases "$dest" "$config_dir" "$dry_run" "$agents_csv"
  else
    info "Skipping shell aliases (--skip-aliases)"
  fi

  if [ "$skip_rootfs_explicit" = "0" ] && [ "$build_rootfs" = "0" ] && [ "${GSHELL_BUILD_ROOTFS:-0}" != "1" ]; then
    case "$platform" in
      linux-*)
        skip_rootfs=1
        info "Linux defaults to host-proxied zero-overlay rootfs (pass --build-rootfs to also build an OCI image rootfs)"
        ;;
    esac
  fi

  if [ "$skip_rootfs" = "0" ]; then
    local rootfs_args=(--manifest "${config_dir}/tools.yaml" --agents "$agents_csv")
    if [ -n "${GSHELL_ROOTFS_DIR:-}" ]; then
      rootfs_args+=(--rootfs "$GSHELL_ROOTFS_DIR")
    fi
    if [ -n "${GSHELL_AGENTS_DIR:-}" ]; then
      rootfs_args+=(--agents-dir "$GSHELL_AGENTS_DIR")
    fi
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would run ${repo_root}/scripts/build-gshell-rootfs.sh ${rootfs_args[*]}"
    else
      if [ "$platform" = "linux-amd64" ] || [ "$platform" = "linux-arm64" ]; then
        if [ -r /proc/sys/kernel/apparmor_restrict_unprivileged_userns ] \
          && [ "$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns)" = "1" ]; then
          if [ -x "${dest}/gshell" ] && "${dest}/gshell" doctor --json 2>/dev/null | python3 -c 'import json,sys; sys.exit(0 if json.load(sys.stdin).get("userns_ok") else 1)'; then
            ok "Unprivileged user namespaces permitted for ${dest}/gshell"
          else
            err "setup-gshell: Ubuntu AppArmor restricts unprivileged user namespaces (kernel.apparmor_restrict_unprivileged_userns=1).
  Recommended targeted fix:
    sudo ${repo_root}/scripts/install-apparmor-ubuntu.sh --install-dir \"${dest}\"
  Quick dev fallback (disables restriction globally):
    sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0"
          fi
        fi
      fi
      GSHELL_INSTALL_DIR="$dest" GSHELL_BIN="${dest}/gshell" \
        bash "${repo_root}/scripts/build-gshell-rootfs.sh" "${rootfs_args[@]}"
    fi
  else
    info "Skipping agent rootfs build (--skip-rootfs)"
  fi

  if [ "$skip_orca_plugin" = "0" ]; then
    local plugin_args=(--skip-if-not-running)
    if [ "$dry_run" = "1" ]; then
      plugin_args+=(--dry-run)
    fi
    if ! bash "${repo_root}/scripts/setup-orca-plugin.sh" "${plugin_args[@]}"; then
      warn "Orca plugin install failed; gshell setup itself is complete. Retry with: make orca-plugin"
    fi
  else
    info "Skipping Orca plugin install (--skip-orca-plugin)"
  fi

  echo ""
  ok "gshell + gVisor setup complete."
  info "Launch agent sandboxes with: ${agent_list} (via g<agent> / gs-<agent> commands and aliases)"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
