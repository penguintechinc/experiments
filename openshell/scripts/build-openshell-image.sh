#!/usr/bin/env bash
#
# build-openshell-image.sh — Build the PenguinTech OpenShell agent sandbox image
# (with claude, codex, agy, git, python3, node) using nerdctl or docker, export
# its rootfs tar for openshell-driver-vm, and configure gateway.toml default_image.
#
# Environment variables:
#   OPENSHELL_IMAGE_TAG    OCI image tag (default: ghcr.io/penguintechinc/admin/openshell-agent:local)
#   OPENSHELL_ROOTFS_OUT   Output rootfs tar path (default: ~/.local/share/openshell/agent-rootfs.tar.gz)
#   OPENSHELL_CONFIG_DIR   OpenShell config dir (default: ~/.config/openshell)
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

detect_runtime() {
  if command -v nerdctl >/dev/null 2>&1; then
    echo "nerdctl"
  elif command -v docker >/dev/null 2>&1; then
    echo "docker"
  else
    err "build-openshell-image: neither nerdctl nor docker found"
  fi
}

main() {
  local rt ctx cid
  rt="$(detect_runtime)"
  info "Building ${IMAGE_TAG} using ${rt}..."

  ctx="$(mktemp -d)"
  # shellcheck disable=SC2064
  trap "rm -rf '$ctx'" EXIT
  mkdir -p "$ctx/bin"
  cp "${REPO_ROOT}/config/openshell/Dockerfile" "$ctx/Dockerfile"
  # Keep a placeholder so COPY bin/ never fails when no host binary is staged
  touch "$ctx/bin/.keep"

  # Stage host agy and opencode binaries if present so they work inside the local microVM
  if command -v agy >/dev/null 2>&1; then
    cp -L "$(command -v agy)" "$ctx/bin/agy"
    ok "Staged host agy binary into image build context"
  else
    warn "Host agy binary not found on PATH — skipping agy overlay"
  fi

  local oc_bin=""
  if command -v opencode >/dev/null 2>&1; then
    oc_bin="$(command -v opencode)"
  elif [ -x "${HOME}/.opencode/bin/opencode" ]; then
    oc_bin="${HOME}/.opencode/bin/opencode"
  fi
  if [ -n "$oc_bin" ]; then
    cp -L "$oc_bin" "$ctx/bin/opencode"
    ok "Staged host opencode binary into image build context"
  else
    warn "Host opencode binary not found — skipping opencode overlay"
  fi

  "$rt" build -t "$IMAGE_TAG" "$ctx"
  ok "Built ${IMAGE_TAG}"

  # Export flattened rootfs tarball for openshell-driver-vm
  mkdir -p "$(dirname "$ROOTFS_OUT")"
  cid="$("$rt" create "$IMAGE_TAG" /bin/true)"
  # shellcheck disable=SC2064
  trap "rm -rf '$ctx'; '$rt' rm -f '$cid' >/dev/null 2>&1 || true" EXIT
  info "Exporting rootfs to ${ROOTFS_OUT}..."
  "$rt" export "$cid" | gzip -1 > "${ROOTFS_OUT}.tmp"
  mv "${ROOTFS_OUT}.tmp" "$ROOTFS_OUT"
  "$rt" rm -f "$cid" >/dev/null 2>&1 || true
  ok "Exported VM rootfs: ${ROOTFS_OUT}"
  info "openshell-wrap-{claude,codex,agy,opencode} will automatically use ${ROOTFS_OUT}."
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
