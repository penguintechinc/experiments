#!/usr/bin/env bash
#
# build-openshell-image.sh — Build the PenguinTech OpenShell agent sandbox image
# (with claude, codex, git, python3, node, and optional host-staged agy, opencode,
# aia, penguin, openshell-safe-fetch-mcp, and /etc/agentic-assistant/edge-ca.pem)
# using Apple's Containerization CLI (container, macOS 26+ Apple Silicon), nerdctl,
# or docker, export its rootfs tar for openshell-driver-vm, and configure gateway.toml
# default_image.
#
# Environment variables:
#   OPENSHELL_IMAGE_TAG          OCI image tag (default: ghcr.io/penguintechinc/admin/openshell-agent:local)
#   OPENSHELL_ROOTFS_OUT         Output rootfs tar path (default: ~/.local/share/openshell/agent-rootfs.tar.gz)
#   OPENSHELL_CONFIG_DIR         OpenShell config dir (default: ~/.config/openshell)
#   OPENSHELL_CONTAINER_RUNTIME  Force runtime: container, nerdctl, or docker
#                                (default: container->nerdctl->docker on macOS; nerdctl->docker on Linux)
#   OPENSHELL_TARGET_ARCH        Target Linux guest arch: amd64 or arm64 (default: auto from uname -m)
#   OPENSHELL_LINUX_BIN_DIR      Optional dir of pre-built Linux guest binaries (agy/opencode/aia/penguin)
#                                checked before host PATH (avoids macOS Mach-O binaries)
#
# Bash 3.2 compatible.

set -euo pipefail

GREEN='\033[0;32m'; CYAN='\033[0;36m'; YELLOW='\033[1;33m'; RED='\033[0;31m'; NC='\033[0m'
ok()   { printf '%b[OK]%b    %s\n' "$GREEN" "$NC" "$*" >&2; }
info() { printf '%b[INFO]%b  %s\n' "$CYAN" "$NC" "$*" >&2; }
warn() { printf '%b[WARN]%b  %s\n' "$YELLOW" "$NC" "$*" >&2; }
err()  { printf '%b[ERR]%b   %s\n' "$RED" "$NC" "$*" >&2; return 1; }

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IMAGE_TAG="${OPENSHELL_IMAGE_TAG:-ghcr.io/penguintechinc/admin/openshell-agent:local}"
ROOTFS_OUT="${OPENSHELL_ROOTFS_OUT:-${XDG_DATA_HOME:-$HOME/.local/share}/openshell/agent-rootfs.tar.gz}"

detect_target_arch() {
  local raw="${OPENSHELL_TARGET_ARCH:-$(uname -m)}"
  case "$raw" in
    x86_64|amd64)  echo "amd64" ;;
    aarch64|arm64) echo "arm64" ;;
    *) err "build-openshell-image: unsupported target architecture '${raw}' (expected amd64 or arm64)" ;;
  esac
}

detect_runtime() {
  local host_os forced="${OPENSHELL_CONTAINER_RUNTIME:-}"
  if [ -n "$forced" ]; then
    case "$forced" in
      container|nerdctl|docker) echo "$forced"; return 0 ;;
      *) err "build-openshell-image: unsupported OPENSHELL_CONTAINER_RUNTIME '${forced}' (expected container, nerdctl, or docker)" ;;
    esac
  fi
  host_os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  if [ "$host_os" = "darwin" ]; then
    if command -v container >/dev/null 2>&1; then
      echo "container"
    elif command -v nerdctl >/dev/null 2>&1; then
      echo "nerdctl"
    elif command -v docker >/dev/null 2>&1; then
      echo "docker"
    else
      err "build-openshell-image: neither container, nerdctl, nor docker found"
    fi
  elif command -v nerdctl >/dev/null 2>&1; then
    echo "nerdctl"
  elif command -v docker >/dev/null 2>&1; then
    echo "docker"
  else
    err "build-openshell-image: neither nerdctl nor docker found"
  fi
}

# is_linux_guest_executable <file> <target_arch> — accept '#!' scripts and matching-arch Linux ELFs only.
is_linux_guest_executable() {
  local f="$1" arch="$2" magic4="" em=""
  [ -f "$f" ] && [ -r "$f" ] || return 1
  magic4="$(od -An -tx1 -N4 "$f" 2>/dev/null | tr -d ' \n\r\t')"
  case "$magic4" in
    2321*) return 0 ;;
    7f454c46)
      em="$(od -An -tx1 -j18 -N2 "$f" 2>/dev/null | tr -d ' \n\r\t')"
      case "${arch}:${em}" in
        amd64:3e00|arm64:b700) return 0 ;;
      esac
      return 1
      ;;
    *) return 1 ;;
  esac
}

# stage_host_bin <bin_name> <dest_dir> [fallback_path ...] — optionally copy a Linux guest binary into build context.
stage_host_bin() {
  local name="$1" dest_dir="$2" target_arch found="" cand
  shift 2
  target_arch="$(detect_target_arch)"
  if [ -n "${OPENSHELL_LINUX_BIN_DIR:-}" ] && [ -f "${OPENSHELL_LINUX_BIN_DIR}/${name}" ]; then
    found="${OPENSHELL_LINUX_BIN_DIR}/${name}"
  elif command -v "$name" >/dev/null 2>&1; then
    found="$(command -v "$name")"
  fi
  if [ -z "$found" ] && [ "$#" -gt 0 ]; then
    for cand in "$@"; do
      if [ -n "$cand" ] && [ -f "$cand" ] && [ -x "$cand" ]; then
        found="$cand"
        break
      fi
    done
  fi
  if [ -n "$found" ] && [ -f "$found" ]; then
    if is_linux_guest_executable "$found" "$target_arch"; then
      cp -L "$found" "${dest_dir}/${name}"
      chmod 0755 "${dest_dir}/${name}"
      ok "Staged ${name} (linux/${target_arch}) into image build context"
    else
      warn "Skipping host ${name} (${found}): not a linux/${target_arch} ELF or script (likely macOS Mach-O); set OPENSHELL_LINUX_BIN_DIR to stage Linux binaries"
    fi
  else
    warn "Host ${name} binary not found — skipping ${name} overlay"
  fi
}

# stage_edge_ca <dest_dir> — optionally copy public edge-ca.pem (never private keys) into build context.
stage_edge_ca() {
  local dest_dir="$1" ca_src="" cand
  mkdir -p "$dest_dir"
  touch "${dest_dir}/.keep"
  for cand in \
    "${AA_EDGE_TLS_CA:-}" \
    "${XDG_STATE_HOME:-$HOME/.local/state}/agentic-assistant/tls/edge-ca.pem" \
    "/etc/agentic-assistant/edge-ca.pem"; do
    if [ -n "$cand" ] && [ -f "$cand" ] && [ -r "$cand" ]; then
      ca_src="$cand"
      break
    fi
  done
  if [ -n "$ca_src" ]; then
    cp -L "$ca_src" "${dest_dir}/edge-ca.pem"
    chmod 0644 "${dest_dir}/edge-ca.pem"
    ok "Staged public edge-ca.pem into image build context"
  else
    info "No edge-ca.pem found — skipping /etc/agentic-assistant/edge-ca.pem overlay"
  fi
}

main() {
  local rt target_arch host_os ctx cid
  rt="$(detect_runtime)"
  target_arch="$(detect_target_arch)"
  host_os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  info "Building ${IMAGE_TAG} (linux/${target_arch}) using ${rt}..."

  ctx="$(mktemp -d)"
  # shellcheck disable=SC2064
  trap "rm -rf '$ctx'" EXIT
  mkdir -p "$ctx/bin" "$ctx/etc-agentic-assistant"
  cp "${REPO_ROOT}/config/openshell/Dockerfile" "$ctx/Dockerfile"
  # Keep placeholders so COPY never fails when no host overlay is staged
  touch "$ctx/bin/.keep" "$ctx/etc-agentic-assistant/.keep"

  # Stage optional host binaries and public Agentic Assistant edge CA so they work inside the local microVM
  stage_host_bin agy "$ctx/bin"
  stage_host_bin opencode "$ctx/bin" "${HOME}/.opencode/bin/opencode"
  stage_host_bin aia "$ctx/bin" "${HOME}/.cargo/bin/aia" "${HOME}/.local/bin/aia"
  stage_host_bin penguin "$ctx/bin" "${HOME}/.cargo/bin/penguin" "${HOME}/.local/bin/penguin"
  if [ -f "${REPO_ROOT}/mcp/safe-fetch/safe_fetch.py" ]; then
    cp -L "${REPO_ROOT}/mcp/safe-fetch/safe_fetch.py" "$ctx/bin/openshell-safe-fetch-mcp"
    chmod 0755 "$ctx/bin/openshell-safe-fetch-mcp"
    ok "Staged openshell-safe-fetch-mcp from repo into image build context"
  else
    stage_host_bin openshell-safe-fetch-mcp "$ctx/bin" "${HOME}/.local/bin/openshell-safe-fetch-mcp"
  fi
  stage_edge_ca "$ctx/etc-agentic-assistant"

  if [ "$rt" = "container" ]; then
    "$rt" build --platform "linux/${target_arch}" -t "$IMAGE_TAG" "$ctx"
  elif [ "$host_os" = "darwin" ] || [ -n "${OPENSHELL_TARGET_ARCH:-}" ]; then
    "$rt" build --platform "linux/${target_arch}" -t "$IMAGE_TAG" "$ctx"
  else
    "$rt" build -t "$IMAGE_TAG" "$ctx"
  fi
  ok "Built ${IMAGE_TAG}"

  # Export flattened rootfs tarball for openshell-driver-vm
  mkdir -p "$(dirname "$ROOTFS_OUT")"
  cid="$("$rt" create "$IMAGE_TAG" /bin/true)"
  if [ "$rt" = "container" ]; then
    # shellcheck disable=SC2064
    trap "rm -rf '$ctx'; '$rt' delete -f '$cid' >/dev/null 2>&1 || true" EXIT
    info "Exporting rootfs to ${ROOTFS_OUT}..."
    "$rt" export "$cid" | gzip -1 > "${ROOTFS_OUT}.tmp"
    mv "${ROOTFS_OUT}.tmp" "$ROOTFS_OUT"
    "$rt" delete -f "$cid" >/dev/null 2>&1 || true
  else
    # shellcheck disable=SC2064
    trap "rm -rf '$ctx'; '$rt' rm -f '$cid' >/dev/null 2>&1 || true" EXIT
    info "Exporting rootfs to ${ROOTFS_OUT}..."
    "$rt" export "$cid" | gzip -1 > "${ROOTFS_OUT}.tmp"
    mv "${ROOTFS_OUT}.tmp" "$ROOTFS_OUT"
    "$rt" rm -f "$cid" >/dev/null 2>&1 || true
  fi
  ok "Exported VM rootfs: ${ROOTFS_OUT}"
  info "openshell-wrap-{claude,codex,agy,opencode} will automatically use ${ROOTFS_OUT}."
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
