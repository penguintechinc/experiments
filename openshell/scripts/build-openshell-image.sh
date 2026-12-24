#!/usr/bin/env bash
#
# build-openshell-image.sh — Build the PenguinTech OpenShell agent sandbox image
# (with claude, codex, agy, git, python3, node) using nerdctl or docker, export
# its rootfs tar for openshell-driver-vm, and configure gateway.toml default_image.
#
# Environment variables:
#   OPENSHELL_IMAGE_TAG        OCI image tag (default: ghcr.io/penguintechinc/admin/openshell-agent:local)
#   OPENSHELL_ROOTFS_OUT       Output rootfs tar path (default: ~/.local/share/openshell/agent-rootfs.tar.gz)
#   OPENSHELL_CONFIG_DIR       OpenShell config dir (default: ~/.config/openshell)
#   OPENSHELL_CI_MODE          Set to 1 in CI to skip host-local overlays/certs (default: 0)
#   OPENSHELL_AIA_BIN          Explicit path to aia binary to embed in /usr/local/bin/aia
#   OPENSHELL_AA_BIN           Deprecated alias for OPENSHELL_AIA_BIN
#   OPENSHELL_SAFE_FETCH_BIN   Explicit path to openshell-safe-fetch-mcp script
#   OPENSHELL_GZIP_LEVEL       Gzip compression level 1..9 for rootfs export (default: 1)
#   OPENSHELL_PLATFORM         Optional target platform passed via --platform (e.g. linux/amd64)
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
CI_MODE="${OPENSHELL_CI_MODE:-0}"
GZIP_LEVEL="${OPENSHELL_GZIP_LEVEL:-1}"
TARGET_PLATFORM="${OPENSHELL_PLATFORM:-}"

case "${GZIP_LEVEL}" in
  [1-9]) ;;
  *) err "build-openshell-image: invalid OPENSHELL_GZIP_LEVEL='${GZIP_LEVEL}' (must be 1..9)" ;;
esac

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
  mkdir -p "$ctx/bin" "$ctx/penguin-home" "$ctx/edge-tls"
  cp "${REPO_ROOT}/config/openshell/Dockerfile" "$ctx/Dockerfile"
  # Keep placeholders so COPY never fails when an optional host artifact is absent
  touch "$ctx/bin/.keep" "$ctx/penguin-home/.keep" "$ctx/edge-tls/.keep"

  if [ "${CI_MODE}" = "1" ]; then
    info "Running in OPENSHELL_CI_MODE=1 (skipping host-local overlays and host CA certs)"

    local aia_bin="${OPENSHELL_AIA_BIN:-${OPENSHELL_AA_BIN:-}}"
    if [ -z "$aia_bin" ] || [ ! -x "$aia_bin" ]; then
      err "OPENSHELL_CI_MODE=1 requires executable OPENSHELL_AIA_BIN"
    fi
    cp -L "$aia_bin" "$ctx/bin/aia"
    ok "Staged explicit aia binary (${aia_bin}) into image build context"

    local safe_fetch_bin="${OPENSHELL_SAFE_FETCH_BIN:-${REPO_ROOT}/mcp/safe-fetch/safe_fetch.py}"
    if [ ! -f "$safe_fetch_bin" ]; then
      err "OPENSHELL_CI_MODE=1 missing safe_fetch script at ${safe_fetch_bin}"
    fi
    cp -L "$safe_fetch_bin" "$ctx/bin/openshell-safe-fetch-mcp"
    ok "Staged openshell-safe-fetch-mcp (${safe_fetch_bin}) into image build context"
  else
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

    local aia_bin="${OPENSHELL_AIA_BIN:-${OPENSHELL_AA_BIN:-}}"
    if [ -z "$aia_bin" ]; then
      if command -v aia >/dev/null 2>&1; then
        aia_bin="$(command -v aia)"
      elif [ -x "${HOME}/.cargo/bin/aia" ]; then
        aia_bin="${HOME}/.cargo/bin/aia"
      fi
    fi
    if [ -n "$aia_bin" ] && [ -x "$aia_bin" ]; then
      cp -L "$aia_bin" "$ctx/bin/aia"
      ok "Staged host aia binary into image build context"
    else
      warn "Host aia binary not found — skipping aia overlay"
    fi

    local penguin_bin=""
    if command -v penguin >/dev/null 2>&1; then
      penguin_bin="$(command -v penguin)"
    elif [ -x "${HOME}/.local/bin/penguin" ]; then
      penguin_bin="${HOME}/.local/bin/penguin"
    fi
    if [ -n "$penguin_bin" ]; then
      cp -L "$penguin_bin" "$ctx/bin/penguin"
      ok "Staged host penguin binary into image build context"
    else
      warn "Host penguin binary not found — skipping penguin overlay"
    fi

    local safe_fetch_bin="${OPENSHELL_SAFE_FETCH_BIN:-}"
    if [ -z "$safe_fetch_bin" ]; then
      if command -v openshell-safe-fetch-mcp >/dev/null 2>&1; then
        safe_fetch_bin="$(command -v openshell-safe-fetch-mcp)"
      elif [ -x "${HOME}/.local/bin/openshell-safe-fetch-mcp" ]; then
        safe_fetch_bin="${HOME}/.local/bin/openshell-safe-fetch-mcp"
      elif [ -f "${REPO_ROOT}/mcp/safe-fetch/safe_fetch.py" ]; then
        safe_fetch_bin="${REPO_ROOT}/mcp/safe-fetch/safe_fetch.py"
      fi
    fi
    if [ -n "$safe_fetch_bin" ] && [ -f "$safe_fetch_bin" ]; then
      cp -L "$safe_fetch_bin" "$ctx/bin/openshell-safe-fetch-mcp"
      ok "Staged openshell-safe-fetch-mcp into image build context"
    else
      warn "openshell-safe-fetch-mcp not found — skipping safe-fetch overlay"
    fi

    if [ -f "${HOME}/.agents/AGENTS.md" ]; then
      mkdir -p "$ctx/penguin-home/.agents"
      cp -L "${HOME}/.agents/AGENTS.md" "$ctx/penguin-home/.agents/AGENTS.md"
      ok "Staged global AGENTS.md overlay"
    fi

    local mcp_name mcp_src
    for mcp_name in gemini ollama; do
      mcp_src="${HOME}/.claude/mcp/${mcp_name}"
      if [ -f "${mcp_src}/mcp-server.py" ] && [ -f "${mcp_src}/requirements.txt" ]; then
        mkdir -p "$ctx/penguin-home/.claude/mcp/${mcp_name}"
        cp -L "${mcp_src}/mcp-server.py" "$ctx/penguin-home/.claude/mcp/${mcp_name}/mcp-server.py"
        cp -L "${mcp_src}/requirements.txt" "$ctx/penguin-home/.claude/mcp/${mcp_name}/requirements.txt"
        ok "Staged ${mcp_name} MCP server source"
      fi
    done

    local ca_src="${AA_EDGE_TLS_CA:-${XDG_STATE_HOME:-$HOME/.local/state}/agentic-assistant/tls/edge-ca.pem}"
    if [ -f "$ca_src" ]; then
      cp -L "$ca_src" "$ctx/edge-tls/edge-ca.pem"
      chmod 0644 "$ctx/edge-tls/edge-ca.pem"
      ok "Staged public aia edge CA cert (${ca_src}) into /etc/agentic-assistant/edge-ca.pem"
    else
      warn "No public edge-ca.pem found at ${ca_src} — sandbox will require AA_EDGE_TLS_CA at runtime"
    fi
  fi

  # Fail-closed guard: private keys and JWT caches must never enter the sandbox image
  local leaked=""
  leaked="$(find "$ctx" -type f \( -name '*.key' -o -name '*jwt*' \) | head -n 1)"
  if [ -n "$leaked" ]; then
    err "Refusing to bake sensitive key or token artifact into sandbox image: ${leaked}"
  fi
  if [ "${CI_MODE}" = "1" ] && [ -e "$ctx/edge-tls/edge-ca.pem" ]; then
    err "Refusing to bake host edge-ca.pem in OPENSHELL_CI_MODE=1"
  fi

  if [ -n "${TARGET_PLATFORM}" ]; then
    "$rt" build --platform "${TARGET_PLATFORM}" -t "$IMAGE_TAG" "$ctx"
  else
    "$rt" build -t "$IMAGE_TAG" "$ctx"
  fi
  ok "Built ${IMAGE_TAG}"

  # Export flattened rootfs tarball for openshell-driver-vm
  mkdir -p "$(dirname "$ROOTFS_OUT")"
  cid="$("$rt" create "$IMAGE_TAG" /bin/true)"
  # shellcheck disable=SC2064
  trap "rm -rf '$ctx'; '$rt' rm -f '$cid' >/dev/null 2>&1 || true" EXIT
  info "Exporting rootfs to ${ROOTFS_OUT} (gzip -${GZIP_LEVEL})..."
  "$rt" export "$cid" | gzip -"${GZIP_LEVEL}" > "${ROOTFS_OUT}.tmp"
  mv "${ROOTFS_OUT}.tmp" "$ROOTFS_OUT"
  "$rt" rm -f "$cid" >/dev/null 2>&1 || true
  ok "Exported VM rootfs: ${ROOTFS_OUT}"
  info "openshell-wrap-{claude,codex,agy,opencode} will automatically use ${ROOTFS_OUT}."
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
