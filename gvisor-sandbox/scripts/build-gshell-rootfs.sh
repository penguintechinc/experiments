#!/usr/bin/env bash
#
# build-gshell-rootfs.sh — Preflight and build helper wrapping `gshell rootfs build`
# to construct the declarative Ubuntu 24.04 agent rootfs from config/gshell/tools.yaml.
#
# Usage:
#   scripts/build-gshell-rootfs.sh [--manifest <path>] [--rootfs <path>] [--arch <amd64|arm64>] [--dry-run] [--help]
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
build-gshell-rootfs.sh — Build the gshell sandbox rootfs from tools.yaml

Usage:
  scripts/build-gshell-rootfs.sh [--manifest <path>] [--rootfs <path>] [--arch <amd64|arm64>] [--gshell-bin <path>] [--dry-run] [--help]

Environment:
  GSHELL_TOOLS_MANIFEST   Manifest path (default: config/gshell/tools.yaml)
  GSHELL_ROOTFS_OUT       Output rootfs path (default: ~/.local/share/gshell/agent-rootfs.tar.gz)
  GSHELL_BIN              Path to gshell binary (default: gshell on PATH or ~/.local/bin/gshell)
EOF
}

detect_arch() {
  local raw
  raw="$(uname -m)"
  case "$raw" in
    x86_64|amd64) echo "amd64" ;;
    aarch64|arm64) echo "arm64" ;;
    *) err "build-gshell-rootfs: unsupported architecture '${raw}'" ;;
  esac
}

resolve_gshell_bin() {
  local requested="$1" install_dir
  if [ -n "$requested" ]; then
    echo "$requested"
    return 0
  fi
  if [ -n "${GSHELL_BIN:-}" ]; then
    echo "$GSHELL_BIN"
    return 0
  fi
  if command -v gshell >/dev/null 2>&1; then
    command -v gshell
    return 0
  fi
  install_dir="${GSHELL_INSTALL_DIR:-$HOME/.local/bin}"
  echo "${install_dir}/gshell"
}

validate_manifest() {
  local manifest="$1" arch="$2"
  [ -f "$manifest" ] || err "build-gshell-rootfs: manifest not found at ${manifest}" || return 1
  command -v python3 >/dev/null 2>&1 || err "build-gshell-rootfs: python3 required for manifest preflight" || return 1

  python3 - "$manifest" "$arch" <<'PY'
import re
import sys

manifest_path, arch = sys.argv[1], sys.argv[2]
try:
    import yaml
except ImportError as exc:
    sys.stderr.write(f"build-gshell-rootfs: PyYAML unavailable ({exc})\n")
    sys.exit(1)

with open(manifest_path, "r", encoding="utf-8") as fh:
    doc = yaml.safe_load(fh)

if not isinstance(doc, dict) or doc.get("version") != 1:
    sys.stderr.write("build-gshell-rootfs: tools manifest must declare version: 1\n")
    sys.exit(1)

base = doc.get("base_image") or {}
digest = str(base.get("digest", ""))
if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
    sys.stderr.write(f"build-gshell-rootfs: invalid base_image digest '{digest}'\n")
    sys.exit(1)

binaries = doc.get("binaries") or []
for item in binaries:
    name = item.get("name", "<unknown>")
    plats = item.get("platforms") or {}
    if arch not in plats:
        sys.stderr.write(f"build-gshell-rootfs: binary '{name}' missing platform '{arch}'\n")
        sys.exit(1)
    sha = str(plats[arch].get("sha256", ""))
    if not re.fullmatch(r"[0-9a-f]{64}", sha):
        sys.stderr.write(f"build-gshell-rootfs: binary '{name}' ({arch}) has invalid sha256 '{sha}'\n")
        sys.exit(1)
PY
}

preflight_overlays() {
  local manifest="$1" dry_run="$2" install_dir
  install_dir="${GSHELL_INSTALL_DIR:-$HOME/.local/bin}"

  python3 - "$manifest" "$install_dir" "$dry_run" <<'PY'
import os
import shutil
import sys
import yaml

manifest_path, install_dir, dry_run = sys.argv[1], sys.argv[2], sys.argv[3]
with open(manifest_path, "r", encoding="utf-8") as fh:
    doc = yaml.safe_load(fh) or {}

missing_required = []
for overlay in doc.get("host_overlays") or []:
    name = overlay.get("name", "")
    required = bool(overlay.get("required", False))
    candidate = os.path.join(install_dir, name)
    found = os.path.isfile(candidate) and os.access(candidate, os.X_OK)
    if not found:
        found = shutil.which(name) is not None
    if not found:
        if required:
            missing_required.append(name)
        else:
            sys.stderr.write(f"[WARN]  Optional host overlay '{name}' not found on PATH or in {install_dir}\n")

if missing_required and dry_run != "1":
    sys.stderr.write(
        f"[ERR]   Missing required host overlay(s): {', '.join(missing_required)} "
        f"(build/install into {install_dir} first)\n"
    )
    sys.exit(1)
PY
}

main() {
  local repo_root manifest rootfs arch gshell_bin dry_run=0
  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  manifest="${GSHELL_TOOLS_MANIFEST:-${repo_root}/config/gshell/tools.yaml}"
  rootfs="${GSHELL_ROOTFS_OUT:-${XDG_DATA_HOME:-$HOME/.local/share}/gshell/agent-rootfs.tar.gz}"
  arch=""
  gshell_bin=""

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --manifest)
        [ "$#" -ge 2 ] || err "build-gshell-rootfs: --manifest requires a path"
        manifest="$2"; shift 2 ;;
      --rootfs)
        [ "$#" -ge 2 ] || err "build-gshell-rootfs: --rootfs requires a path"
        rootfs="$2"; shift 2 ;;
      --arch)
        [ "$#" -ge 2 ] || err "build-gshell-rootfs: --arch requires amd64 or arm64"
        arch="$2"; shift 2 ;;
      --gshell-bin)
        [ "$#" -ge 2 ] || err "build-gshell-rootfs: --gshell-bin requires a path"
        gshell_bin="$2"; shift 2 ;;
      --dry-run)
        dry_run=1; shift ;;
      --help|-h)
        usage; exit 0 ;;
      *)
        err "build-gshell-rootfs: unknown flag '$1' (try --help)" ;;
    esac
  done

  if [ -z "$arch" ]; then
    arch="$(detect_arch)"
  fi
  case "$arch" in
    amd64|arm64) ;;
    *) err "build-gshell-rootfs: unsupported --arch '${arch}' (expected amd64 or arm64)" ;;
  esac

  gshell_bin="$(resolve_gshell_bin "$gshell_bin")"

  info "Preflight: validating manifest ${manifest} (arch=${arch})"
  validate_manifest "$manifest" "$arch"
  ok "Manifest validated (${manifest})"

  preflight_overlays "$manifest" "$dry_run"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would ensure parent directory $(dirname "$rootfs")"
    info "[dry-run] Would execute: ${gshell_bin} rootfs build --manifest ${manifest} --rootfs ${rootfs} --arch ${arch}"
    exit 0
  fi

  [ -x "$gshell_bin" ] || err "build-gshell-rootfs: gshell binary not found or not executable at ${gshell_bin}"
  mkdir -p "$(dirname "$rootfs")"

  info "Building rootfs via ${gshell_bin} rootfs build..."
  "$gshell_bin" rootfs build --manifest "$manifest" --rootfs "$rootfs" --arch "$arch"
  ok "Built rootfs: ${rootfs}"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
