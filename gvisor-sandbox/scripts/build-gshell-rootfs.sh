#!/usr/bin/env bash
#
# build-gshell-rootfs.sh — Preflight and build helper wrapping `gshell rootfs build`
# to construct the declarative Ubuntu 24.04 agent rootfs from config/gshell/tools.yaml.
#
# Usage:
#   scripts/build-gshell-rootfs.sh [--manifest <path>] [--overlay <path>...] [--no-overlays] [--rootfs <path>] [--arch <amd64|arm64>] [--agents <csv>] [--agents-dir <path>] [--dry-run] [--help]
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
  scripts/build-gshell-rootfs.sh [--manifest <path>] [--overlay <path>...] [--no-overlays] [--rootfs <path>] [--arch <amd64|arm64>] [--agents <csv>] [--agents-dir <path>] [--gshell-bin <path>] [--dry-run] [--help]

Environment:
  GSHELL_TOOLS_MANIFEST   Manifest path (default: config/gshell/tools.yaml)
  GSHELL_ORG_CONFIG_DIR   Org drop-in config dir (default: /etc/gshell)
  GSHELL_ROOTFS_DIR       Unpacked rootfs directory (default: ~/.local/share/gshell/rootfs)
  GSHELL_AGENTS           Optional comma-separated agents to stage (default: all declared)
  GSHELL_AGENTS_DIR       Per-agent staging root dir (default: ~/.local/share/gshell/agents)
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
  local manifest="$1" arch="$2" agents_csv="${3:-}" no_overlays="${4:-0}"
  shift 4 || true
  [ -f "$manifest" ] || err "build-gshell-rootfs: manifest not found at ${manifest}" || return 1
  command -v python3 >/dev/null 2>&1 || err "build-gshell-rootfs: python3 required for manifest preflight" || return 1

  python3 - "$manifest" "$arch" "$agents_csv" "$no_overlays" "$@" <<'PY'
import glob
import os
import re
import sys

manifest_path, arch, agents_csv, no_overlays = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
cli_overlays = sys.argv[5:]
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

def check_binaries(items, label):
    for item in items or []:
        name = item.get("name", "<unknown>")
        plats = item.get("platforms") or item.get("targets") or {}
        if arch not in plats:
            sys.stderr.write(f"build-gshell-rootfs: {label} binary '{name}' missing platform '{arch}'\n")
            sys.exit(1)
        sha = str(plats[arch].get("sha256", ""))
        if not re.fullmatch(r"[0-9a-f]{64}", sha):
            sys.stderr.write(f"build-gshell-rootfs: {label} binary '{name}' ({arch}) has invalid sha256 '{sha}'\n")
            sys.exit(1)

check_binaries(doc.get("binaries") or [], "base")

valid_agents = {"claude", "codex", "agy", "opencode"}
alias = {"antigravity": "agy"}
selected = []
if agents_csv.strip():
    for raw in agents_csv.split(","):
        a = alias.get(raw.strip().lower(), raw.strip().lower())
        if a not in valid_agents:
            sys.stderr.write(f"build-gshell-rootfs: unknown agent '{raw}'\n")
            sys.exit(1)
        if a not in selected:
            selected.append(a)
else:
    selected = list((doc.get("agents") or {}).keys())

agents_map = doc.get("agents") or {}
if agents_csv.strip() and not agents_map:
    sys.stderr.write(
        "[WARN]  tools.yaml has no 'agents:' section (predates per-agent staging); "
        "re-run scripts/setup-gshell.sh --force-config to refresh it.\n"
    )
for agent in selected:
    spec = agents_map.get(agent) or {}
    check_binaries(spec.get("binaries") or [], f"agent '{agent}'")

overlay_paths = []
if no_overlays != "1":
    org_dir = os.environ.get("GSHELL_ORG_CONFIG_DIR") or "/etc/gshell"
    base_dir = os.path.dirname(os.path.abspath(manifest_path))
    for cand in [os.path.join(org_dir, "tools.yaml")]:
        if os.path.isfile(cand):
            overlay_paths.append(cand)
    for d in [os.path.join(org_dir, "tools.d"), os.path.join(base_dir, "tools.d")]:
        if os.path.isdir(d):
            overlay_paths.extend(sorted(glob.glob(os.path.join(d, "*.yaml")) + glob.glob(os.path.join(d, "*.yml"))))
    local_cand = os.path.join(base_dir, "tools.local.yaml")
    if os.path.isfile(local_cand):
        overlay_paths.append(local_cand)
for ov in cli_overlays:
    exp = os.path.expanduser(ov)
    if not os.path.isfile(exp):
        sys.stderr.write(f"build-gshell-rootfs: overlay file not found: {exp}\n")
        sys.exit(1)
    overlay_paths.append(exp)

seen = {os.path.realpath(manifest_path)}
for ov in overlay_paths:
    rp = os.path.realpath(ov)
    if rp in seen:
        continue
    seen.add(rp)
    with open(ov, "r", encoding="utf-8") as fh:
        ov_doc = yaml.safe_load(fh) or {}
    if not isinstance(ov_doc, dict):
        sys.stderr.write(f"build-gshell-rootfs: overlay {ov} must be a YAML mapping\n")
        sys.exit(1)
    check_binaries(ov_doc.get("binaries") or [], f"overlay '{ov}'")
    ov_agents = ov_doc.get("agents") or {}
    for agent in selected:
        spec = ov_agents.get(agent) or {}
        check_binaries(spec.get("binaries") or [], f"overlay '{ov}' agent '{agent}'")
PY
}

preflight_overlays() {
  local manifest="$1" dry_run="$2" agents_csv="${3:-}" no_overlays="${4:-0}" install_dir
  shift 4 || true
  install_dir="${GSHELL_INSTALL_DIR:-$HOME/.local/bin}"

  python3 - "$manifest" "$install_dir" "$dry_run" "$agents_csv" "$no_overlays" "$@" <<'PY'
import glob
import os
import shutil
import sys
import yaml

manifest_path, install_dir, dry_run, agents_csv, no_overlays = sys.argv[1:6]
cli_overlays = sys.argv[6:]
with open(manifest_path, "r", encoding="utf-8") as fh:
    doc = yaml.safe_load(fh) or {}

docs = [doc]
seen = {os.path.realpath(manifest_path)}
candidates = []
if no_overlays != "1":
    org_dir = os.environ.get("GSHELL_ORG_CONFIG_DIR") or "/etc/gshell"
    base_dir = os.path.dirname(os.path.abspath(manifest_path))
    if os.path.isfile(os.path.join(org_dir, "tools.yaml")):
        candidates.append(os.path.join(org_dir, "tools.yaml"))
    for d in [os.path.join(org_dir, "tools.d"), os.path.join(base_dir, "tools.d")]:
        if os.path.isdir(d):
            candidates.extend(sorted(glob.glob(os.path.join(d, "*.yaml")) + glob.glob(os.path.join(d, "*.yml"))))
    if os.path.isfile(os.path.join(base_dir, "tools.local.yaml")):
        candidates.append(os.path.join(base_dir, "tools.local.yaml"))
candidates.extend(os.path.expanduser(p) for p in cli_overlays)
for cand in candidates:
    if not os.path.isfile(cand):
        continue
    rp = os.path.realpath(cand)
    if rp in seen:
        continue
    seen.add(rp)
    with open(cand, "r", encoding="utf-8") as fh:
        ov_doc = yaml.safe_load(fh) or {}
    if isinstance(ov_doc, dict):
        docs.append(ov_doc)

overlays = []
for cur_doc in docs:
    overlays.extend(cur_doc.get("host_overlays") or [])
    agents_map = cur_doc.get("agents") or {}
    alias = {"antigravity": "agy"}
    if agents_csv.strip():
        selected = []
        for raw in agents_csv.split(","):
            a = alias.get(raw.strip().lower(), raw.strip().lower())
            if a and a not in selected:
                selected.append(a)
    else:
        selected = list(agents_map.keys())
    for agent in selected:
        spec = agents_map.get(agent) or {}
        overlays.extend(spec.get("host_overlays") or [])

missing_required = []
for overlay in overlays:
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
  local repo_root manifest rootfs arch agents_csv agents_dir gshell_bin dry_run=0 no_overlays=0
  local overlays=() ov
  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  manifest="${GSHELL_TOOLS_MANIFEST:-${repo_root}/config/gshell/tools.yaml}"
  rootfs="${GSHELL_ROOTFS_DIR:-${GSHELL_ROOTFS_OUT:-${XDG_DATA_HOME:-$HOME/.local/share}/gshell/rootfs}}"
  agents_csv="${GSHELL_AGENTS:-}"
  agents_dir="${GSHELL_AGENTS_DIR:-}"
  arch=""
  gshell_bin=""

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --manifest)
        [ "$#" -ge 2 ] || err "build-gshell-rootfs: --manifest requires a path"
        manifest="$2"; shift 2 ;;
      --overlay)
        [ "$#" -ge 2 ] || err "build-gshell-rootfs: --overlay requires a path"
        overlays+=("$2"); shift 2 ;;
      --no-overlays)
        no_overlays=1; shift ;;
      --rootfs)
        [ "$#" -ge 2 ] || err "build-gshell-rootfs: --rootfs requires a path"
        rootfs="$2"; shift 2 ;;
      --arch)
        [ "$#" -ge 2 ] || err "build-gshell-rootfs: --arch requires amd64 or arm64"
        arch="$2"; shift 2 ;;
      --agents)
        [ "$#" -ge 2 ] || err "build-gshell-rootfs: --agents requires a comma-separated list"
        agents_csv="${agents_csv:+${agents_csv},}$2"; shift 2 ;;
      --agents-dir)
        [ "$#" -ge 2 ] || err "build-gshell-rootfs: --agents-dir requires a path"
        agents_dir="$2"; shift 2 ;;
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

  case "$rootfs" in
    *.tar.gz|*.tgz)
      warn "rootfs path '${rootfs}' ends with a tarball extension, but 'gshell rootfs build --rootfs' populates an unpacked directory (set GSHELL_ROOTFS_DIR)."
      ;;
  esac

  info "Preflight: validating manifest ${manifest} (arch=${arch})"
  if [ "${#overlays[@]}" -gt 0 ]; then
    validate_manifest "$manifest" "$arch" "$agents_csv" "$no_overlays" "${overlays[@]}"
    ok "Manifest validated (${manifest})"
    preflight_overlays "$manifest" "$dry_run" "$agents_csv" "$no_overlays" "${overlays[@]}"
  else
    validate_manifest "$manifest" "$arch" "$agents_csv" "$no_overlays"
    ok "Manifest validated (${manifest})"
    preflight_overlays "$manifest" "$dry_run" "$agents_csv" "$no_overlays"
  fi

  local extra_args=()
  if [ "$no_overlays" = "1" ]; then
    extra_args+=(--no-overlays)
  fi
  if [ "${#overlays[@]}" -gt 0 ]; then
    for ov in "${overlays[@]}"; do
      extra_args+=(--overlay "$ov")
    done
  fi
  if [ -n "$agents_csv" ]; then
    extra_args+=(--agents "$agents_csv")
  fi
  if [ -n "$agents_dir" ]; then
    extra_args+=(--agents-dir "$agents_dir")
  fi

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would ensure rootfs directory ${rootfs}"
    info "[dry-run] Would execute: ${gshell_bin} rootfs build --manifest ${manifest} --rootfs ${rootfs} --arch ${arch}${extra_args:+ ${extra_args[*]}}"
    exit 0
  fi

  [ -x "$gshell_bin" ] || err "build-gshell-rootfs: gshell binary not found or not executable at ${gshell_bin}"
  mkdir -p "$rootfs"

  info "Building rootfs via ${gshell_bin} rootfs build..."
  "$gshell_bin" rootfs build --manifest "$manifest" --rootfs "$rootfs" --arch "$arch" "${extra_args[@]}"
  ok "Built rootfs: ${rootfs}"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
