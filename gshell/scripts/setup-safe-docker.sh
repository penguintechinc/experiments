#!/usr/bin/env bash
#
# setup-safe-docker.sh — Opt-in, local-only container build/run for the safe-fetch MCP.
#
# Linux only (Ubuntu 24.04 / 26.04 targets). Uses ROOTLESS docker or rootless
# containerd+nerdctl with gVisor (runsc). Rootful engines are never used or modified.
# Never runs sudo, never edits system or ~/.config/docker settings, never starts containers.
#
# Usage:
#   setup-safe-docker.sh --root DIR [--engine docker|nerdctl] [--dry-run] [--refresh-images]
#   setup-safe-docker.sh --disable [--dry-run]
#
# Bash 3.2 compatible.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
PIN_SRC="${REPO_ROOT}/scripts/setup-gshell.sh"
MODULE_SRC="${GSHELL_SAFE_DOCKER_MODULE:-${REPO_ROOT}/mcp/safe-fetch/safe_docker.py}"
PROXY_SRC="${REPO_ROOT}/mcp/safe-fetch/egress_proxy.py"
PY_REF="docker.io/library/python:3.13-slim"
BUILDER_REF="ghcr.io/osscontainertools/kaniko@sha256:2084151adcfcc56b8809a229d21511e799c90b13f10bc8ecc8c4e2a010367bc5"
# containerd-shim-runsc-v1 extracted from the pinned gVisor release tarball (see setup-gshell.sh pins).
SHIM_SHA_AMD64="06712d1461561cf9076684210a36ea1281158d25ab10dc4f10195fc91da7750a"
SHIM_SHA_ARM64="c1b90623c8f1e1f3745701a00c8ac03353f0c1bf0ea0744c1dfec45d93d627ad"
WAIT="${GSHELL_SAFE_DOCKER_WAIT_SECONDS:-20}"
APPARMOR_FILE="${GSHELL_SAFE_DOCKER_PROC_APPARMOR:-/proc/sys/kernel/apparmor_restrict_unprivileged_userns}"
CG_ROOT="${GSHELL_SAFE_DOCKER_CGROUP_ROOT:-/sys/fs/cgroup}"
RESTART_MSG="Restart the safe-fetch MCP (start a new Claude Code session) so it loads the safe docker config."

ROOT=""; ENGINE=""; DRY=0; REFRESH=0; DISABLE=0
TMPCFG=""
trap 'if [ -n "$TMPCFG" ]; then rm -f "$TMPCFG"; fi' EXIT

# Classifies `docker info` / `nerdctl info` JSON on stdin: OK | ROOTFUL | NORUNSC | DOWN.
CLASSIFY_PY='import json, sys
try:
    d = json.load(sys.stdin)
except Exception:
    print("DOWN"); sys.exit(0)
so = d.get("SecurityOptions") or []
if "name=rootless" not in so:
    print("ROOTFUL")
elif sys.argv[1] == "docker" and "runsc" not in (d.get("Runtimes") or {}):
    print("NORUNSC")
else:
    print("OK")'

die() { echo "setup-safe-docker: $*" >&2; exit 1; }
info() { echo "setup-safe-docker: $*"; }

usage() {
  cat <<'EOF'
Usage: setup-safe-docker.sh --root DIR [--engine docker|nerdctl] [--dry-run] [--refresh-images]
       setup-safe-docker.sh --disable [--dry-run]

Opt-in, local-only container build/run for the safe-fetch MCP (Linux, rootless + gVisor).
  --root DIR         absolute project directory the MCP may snapshot (required to enable)
  --engine ENGINE    docker or nerdctl (default: auto-detect)
  --dry-run          print the plan and probe read-only; change nothing, start nothing
  --refresh-images   re-pin the python base image instead of reusing the existing pin
  --disable          remove the config (module, egress proxy and state dir are kept)
  --help             show this help
EOF
}

# ---- argument parsing -------------------------------------------------------
while [ $# -gt 0 ]; do
  case "$1" in
    --root) [ $# -ge 2 ] || die "--root needs a value"; ROOT="$2"; shift 2 ;;
    --engine) [ $# -ge 2 ] || die "--engine needs a value"; ENGINE="$2"; shift 2 ;;
    --dry-run) DRY=1; shift ;;
    --refresh-images) REFRESH=1; shift ;;
    --disable) DISABLE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "setup-safe-docker: unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

OS="$(uname -s)"
case "$OS" in
  Linux) ;;
  Darwin) die "macOS support is coming; not available yet (this phase is Linux only)" ;;
  *) die "unsupported OS: $OS (Linux only)" ;;
esac

UID_NUM="$(id -u)"
[ "$UID_NUM" != 0 ] || die "refusing to run as uid 0; run as your normal user"

case "$ENGINE" in
  ""|docker|nerdctl) ;;
  *) die "--engine must be docker or nerdctl (got: $ENGINE)" ;;
esac

if [ -n "${GSHELL_SAFE_DOCKER_HOME:-}" ]; then
  HOME_RAW="$GSHELL_SAFE_DOCKER_HOME"
else
  HOME_RAW="$(python3 -I -c 'import os, pwd; print(pwd.getpwuid(os.getuid()).pw_dir)')"
fi
HOME_DIR="$(cd "$HOME_RAW" && pwd -P)"
CFG_DIR="${HOME_DIR}/.config/gshell"
CFG="${CFG_DIR}/safe-docker.json"
STATE="${HOME_DIR}/.local/state/gshell/safe-docker"
INST_DIR="${GSHELL_INSTALL_DIR:-${HOME_DIR}/.local/bin}"
MODULE_DST="${INST_DIR}/gshell_safe_docker.py"
PROXY_DST="${STATE}/egress_proxy.py"

if [ "$DISABLE" = 1 ]; then
  if [ "$DRY" = 1 ]; then
    info "[dry-run] would remove $CFG"
  else
    rm -f "$CFG"
    info "safe docker disabled: removed $CFG (module, egress proxy and state dir kept)"
  fi
  echo "$RESTART_MSG"
  exit 0
fi

# ---- root validation --------------------------------------------------------
[ -n "$ROOT" ] || die "--root is required (absolute path of the project the MCP may snapshot)"
case "$ROOT" in
  /*) ;;
  *) die "--root must be an absolute path: $ROOT" ;;
esac
[ -d "$ROOT" ] || die "--root is not an existing directory: $ROOT"
ROOT_DIR="$(cd "$ROOT" && pwd -P)"
[ "$ROOT_DIR" != / ] || die "refusing --root /"
[ "$ROOT_DIR" != "$HOME_DIR" ] || die "--root must not be your home directory"
case "$HOME_DIR/" in
  "$ROOT_DIR/"*) die "--root must not be an ancestor of your home directory" ;;
esac
if [ "$(dirname "$ROOT_DIR")" = "$HOME_DIR" ]; then
  case "$(basename "$ROOT_DIR")" in
    .*) die "--root must not be a dot-directory directly under your home directory" ;;
  esac
fi

# ---- read-only prerequisite helpers ----------------------------------------
XDG_DIR="${XDG_RUNTIME_DIR:-/run/user/${UID_NUM}}"
if [ ! -d "$XDG_DIR" ] || [ ! -O "$XDG_DIR" ]; then XDG_DIR=""; fi

# pin_value <NAME> — read a pinned value from scripts/setup-gshell.sh (no duplication).
pin_value() {
  sed -n "s/^$1=\"\\([^\"]*\\)\".*/\\1/p" "$PIN_SRC" | head -n 1
}

# cgroup_check — sets CG_PROBLEM when cgroup v2 or user delegation is missing; prints the fix.
CG_PROBLEM=""
cgroup_check() {
  local ucg="${CG_ROOT}/user.slice/user-${UID_NUM}.slice/user@${UID_NUM}.service/cgroup.controllers" c missing=""
  if [ ! -f "${CG_ROOT}/cgroup.controllers" ]; then
    CG_PROBLEM="cgroup v2 is not active (${CG_ROOT}/cgroup.controllers missing); Ubuntu 24.04+ defaults to v2, so check the kernel command line for systemd.unified_cgroup_hierarchy=0"
    return 0
  fi
  if [ ! -f "$ucg" ]; then
    CG_PROBLEM="no user service cgroup at ${ucg}; log in through systemd-logind (not su/sudo -i) and re-run"
    return 0
  fi
  for c in cpu memory pids; do
    grep -qw "$c" "$ucg" || missing="${missing} ${c}"
  done
  if [ -n "$missing" ]; then
    CG_PROBLEM="cgroup controllers not delegated to your user session:${missing}"
    cat >&2 <<EOF
setup-safe-docker: fix (printed only; run yourself):
  sudo mkdir -p /etc/systemd/system/user@.service.d
  printf '[Service]\nDelegate=cpu cpuset io memory pids\n' | sudo tee /etc/systemd/system/user@.service.d/delegate.conf
  sudo systemctl daemon-reload
  then log out and back in (or reboot), then re-run this script
EOF
  fi
  return 0
}

# apparmor_note — explains Ubuntu's userns restriction and the exact-path profile needed.
apparmor_note() {
  local restrict="" rk="" rk_real=""
  if [ -r "$APPARMOR_FILE" ]; then restrict="$(cat "$APPARMOR_FILE" 2>/dev/null || true)"; fi
  [ "$restrict" = 1 ] || return 0
  rk="$(command -v rootlesskit 2>/dev/null || true)"
  if [ -n "$rk" ]; then rk_real="$(readlink -f "$rk")"; else rk_real="<path to rootlesskit>"; fi
  cat >&2 <<EOF
setup-safe-docker: AppArmor note: Ubuntu blocks unprivileged user namespaces here
  (kernel.apparmor_restrict_unprivileged_userns=1), which rootless engines need.
  rootlesskit resolves to: ${rk_real}
  An AppArmor profile must be attached to that exact path; profiles written for /usr/bin
  do not cover Homebrew copies (for example /home/linuxbrew/...). scripts/install-apparmor-ubuntu.sh
  covers gshell and runsc only, so rootlesskit needs its own profile, for example
  (printed only; run yourself):
    sudo tee /etc/apparmor.d/gshell-rootlesskit >/dev/null <<'PROFILE'
abi <abi/4.0>,
include <tunables/global>

profile gshell-rootlesskit ${rk_real} flags=(unconfined) {
  userns,
}
PROFILE
    sudo apparmor_parser -r /etc/apparmor.d/gshell-rootlesskit
EOF
}

# probe_engine <docker|nerdctl> <socket-or-empty> — sets PROBE to OK|ROOTFUL|NORUNSC|DOWN.
probe_engine() {
  local out=""
  if [ "$1" = docker ]; then
    out="$(env DOCKER_HOST="unix://$2" DOCKER_CONTEXT=default "$DOCKER_BIN" info --format '{{json .}}' 2>/dev/null)" || out=""
  else
    out="$(env XDG_RUNTIME_DIR="$XDG_DIR" "$NERD_BIN" info --format '{{json .}}' 2>/dev/null)" || out=""
  fi
  if [ -z "$out" ]; then
    PROBE=DOWN
  else
    PROBE="$(printf '%s' "$out" | python3 -I -c "$CLASSIFY_PY" "$1")"
  fi
}

# wait_for <docker|nerdctl> <socket> — re-probes up to $WAIT seconds while DOWN.
wait_for() {
  local i=0
  probe_engine "$1" "$2"
  while [ "$PROBE" = DOWN ] && [ "$i" -lt "$WAIT" ]; do
    i=$((i + 1)); sleep 1; probe_engine "$1" "$2"
  done
}

# user_path — PATH of the systemd user manager (where rootless services find binaries).
user_path() {
  systemctl --user show-environment 2>/dev/null | sed -n 's/^PATH=//p' | head -n 1
}

# service_path <unit> — effective PATH of a user unit: its own Environment PATH, else the manager's.
service_path() {
  local env_line p
  env_line="$(systemctl --user show "$1" -p Environment --value 2>/dev/null || true)"
  p="$(printf '%s\n' "$env_line" | tr ' ' '\n' | sed -n 's/^PATH=//p' | head -n 1)"
  if [ -z "$p" ]; then p="$(user_path)"; fi
  printf '%s' "$p"
}

# dir_list_has <executable> <colon-separated PATH> — true if the executable is in one of the dirs.
dir_list_has() {
  local IFS=: d
  # shellcheck disable=SC2086
  for d in $2; do
    if [ -n "$d" ] && [ -x "$d/$1" ]; then return 0; fi
  done
  return 1
}

# print_path_fix <current service PATH> — prints a copy-pasteable drop-in that keeps the existing PATH.
print_path_fix() {
  local np="${INST_DIR}:$1"
  printf '%s\n' \
    "  containerd.service runs with PATH=$1" \
    "  Prepend the install dir, keeping the existing PATH (copy and run; restarting containerd can interrupt running containers):" \
    "    mkdir -p \"\$HOME/.config/systemd/user/containerd.service.d\" && printf '[Service]\\nEnvironment=PATH=%s\\n' '${np}' > \"\$HOME/.config/systemd/user/containerd.service.d/gshell-shim.conf\"" \
    "    systemctl --user daemon-reload && systemctl --user restart containerd" >&2
}

# fetch_shim — installs containerd-shim-runsc-v1 from the pinned gVisor tarball into INST_DIR.
# Verifies the tarball against the setup-gshell.sh pin and the extracted shim against the
# pin in this script. On any failure prints manual instructions and returns 1.
fetch_shim() {
  local arch tar_sha shim_sha base url work got
  case "$(uname -m)" in
    x86_64|amd64) arch=x86_64; tar_sha="$(pin_value SHA256_GVISOR_LINUX_AMD64)"; shim_sha="$SHIM_SHA_AMD64" ;;
    aarch64|arm64) arch=aarch64; tar_sha="$(pin_value SHA256_GVISOR_LINUX_ARM64)"; shim_sha="$SHIM_SHA_ARM64" ;;
    *) return 1 ;;
  esac
  base="$(pin_value GVISOR_LINUX_BASE_URL)"
  url="${base}/${arch}/gvisor.tar.bz2"
  work="$(mktemp -d)"
  if curl -fLsS --retry 3 --max-redirs 5 -o "$work/gvisor.tar.bz2" "$url" 2>/dev/null \
     && printf '%s  %s\n' "$tar_sha" "$work/gvisor.tar.bz2" | sha256sum -c - >/dev/null 2>&1 \
     && tar -xjf "$work/gvisor.tar.bz2" -C "$work" containerd-shim-runsc-v1 2>/dev/null; then
    got="$(sha256sum "$work/containerd-shim-runsc-v1" | cut -d' ' -f1)"
    if [ "$got" = "$shim_sha" ]; then
      mkdir -p "$INST_DIR"
      install -m 0755 "$work/containerd-shim-runsc-v1" "$INST_DIR/containerd-shim-runsc-v1"
      rm -rf "$work"
      info "installed ${INST_DIR}/containerd-shim-runsc-v1 (pinned gVisor release, sha256 verified)"
      return 0
    fi
  fi
  rm -rf "$work"
  cat >&2 <<EOF
setup-safe-docker: could not install containerd-shim-runsc-v1 automatically (download or checksum failed).
  Manual steps (not run automatically):
    curl -fLO ${url}
    echo "${tar_sha}  gvisor.tar.bz2" | sha256sum -c -
    tar -xjf gvisor.tar.bz2 containerd-shim-runsc-v1
    echo "${shim_sha}  containerd-shim-runsc-v1" | sha256sum -c -
    install -m 0755 containerd-shim-runsc-v1 ${INST_DIR}/containerd-shim-runsc-v1
EOF
  return 1
}

# ---- engine checks ----------------------------------------------------------
DOCKER_OK=0; DOCKER_SOCK=""; DOCKER_WHY=""; DOCKER_BIN=""
check_docker() {
  DOCKER_OK=0; DOCKER_SOCK=""; DOCKER_WHY=""
  if [ -n "$CG_PROBLEM" ]; then DOCKER_WHY="$CG_PROBLEM"; return 0; fi
  DOCKER_BIN="$(command -v docker 2>/dev/null || true)"
  if [ -z "$DOCKER_BIN" ]; then
    DOCKER_WHY="docker CLI not found on PATH; install rootless Docker: https://docs.docker.com/engine/security/rootless/"
    return 0
  fi
  local sock=""
  if [ -n "$XDG_DIR" ] && [ -S "$XDG_DIR/docker.sock" ]; then sock="$XDG_DIR/docker.sock"; fi
  case "${DOCKER_HOST:-}" in
    "") ;;
    unix://?*) [ -n "$sock" ] || sock="${DOCKER_HOST#unix://}" ;;
    *) info "DOCKER_HOST=${DOCKER_HOST} is not a local unix socket; that value is ignored" ;;
  esac
  if [ -z "$sock" ]; then
    if [ -z "$XDG_DIR" ]; then
      DOCKER_WHY="XDG_RUNTIME_DIR is not set to your user runtime directory (/run/user/${UID_NUM})"
      return 0
    fi
    sock="$XDG_DIR/docker.sock"
  fi
  probe_engine docker "$sock"
  if [ "$PROBE" = DOWN ]; then
    if ! systemctl --user cat docker.service >/dev/null 2>&1; then
      DOCKER_WHY="rootless Docker is not installed for this user; run 'dockerd-rootless-setuptool.sh install' yourself (not run automatically), then re-run"
      return 0
    fi
    if [ "$DRY" = 1 ]; then
      DOCKER_WHY="rootless docker.service is not running; [dry-run] would run: systemctl --user start docker"
      return 0
    fi
    systemctl --user start docker >/dev/null 2>&1 || true
    wait_for docker "$sock"
  fi
  case "$PROBE" in
    OK) DOCKER_OK=1; DOCKER_SOCK="$sock" ;;
    ROOTFUL) DOCKER_WHY="$sock is a rootful daemon; only rootless Docker is used" ;;
    NORUNSC)
      local rp
      rp="$(command -v runsc 2>/dev/null || true)"
      [ -n "$rp" ] || rp="<path to runsc; run make setup first>"
      DOCKER_WHY="runsc is not registered with rootless Docker; merge this into your existing ~/.config/docker/daemon.json, keeping its current keys (do not replace the file): {\"runtimes\":{\"runsc\":{\"path\":\"${rp}\"}}}; then run: systemctl --user restart docker (printed only; not edited)" ;;
    *) DOCKER_WHY="rootless Docker at $sock is not responding" ;;
  esac
  return 0
}

NERD_OK=0; NERD_WHY=""; NERD_BIN=""
check_nerdctl() {
  NERD_OK=0; NERD_WHY=""
  if [ -n "$CG_PROBLEM" ]; then NERD_WHY="$CG_PROBLEM"; return 0; fi
  NERD_BIN="$(command -v nerdctl 2>/dev/null || true)"
  if [ -z "$NERD_BIN" ]; then
    NERD_WHY="nerdctl not found on PATH; install rootless containerd + nerdctl: https://rootlesscontaine.rs/"
    return 0
  fi
  if [ -z "$XDG_DIR" ]; then
    NERD_WHY="XDG_RUNTIME_DIR is not set to your user runtime directory (/run/user/${UID_NUM})"
    return 0
  fi
  probe_engine nerdctl ""
  if [ "$PROBE" = DOWN ]; then
    if ! systemctl --user cat containerd.service >/dev/null 2>&1; then
      NERD_WHY="rootless containerd is not installed for this user; run 'containerd-rootless-setuptool.sh install' yourself (not run automatically), then re-run"
      return 0
    fi
    if [ "$DRY" = 1 ]; then
      NERD_WHY="rootless containerd.service is not running; [dry-run] would run: systemctl --user start containerd"
      return 0
    fi
    systemctl --user start containerd >/dev/null 2>&1 || true
    wait_for nerdctl ""
  fi
  case "$PROBE" in
    OK)
      if ! command -v containerd-shim-runsc-v1 >/dev/null 2>&1 && [ ! -x "$INST_DIR/containerd-shim-runsc-v1" ]; then
        if [ "$DRY" = 1 ]; then
          NERD_WHY="containerd-shim-runsc-v1 is missing; [dry-run] would install it into ${INST_DIR} from the pinned gVisor release"
          return 0
        fi
        if ! fetch_shim; then
          NERD_WHY="containerd-shim-runsc-v1 is missing and could not be installed (see manual steps above)"
          return 0
        fi
      fi
      local spath
      spath="$(service_path containerd.service)"
      if ! dir_list_has containerd-shim-runsc-v1 "$spath"; then
        NERD_WHY="containerd-shim-runsc-v1 is not on the containerd.service PATH; the fix is printed below (not applied)"
        print_path_fix "$spath"
        return 0
      fi
      if ! dir_list_has runsc "$spath"; then
        NERD_WHY="runsc is not on the containerd.service PATH; run: make setup (installs it), then re-run"
        return 0
      fi
      NERD_OK=1 ;;
    ROOTFUL) NERD_WHY="nerdctl is not using rootless containerd; rootful engines are never used" ;;
    *) NERD_WHY="rootless containerd is not responding" ;;
  esac
  return 0
}

# ---- engine selection -------------------------------------------------------
cgroup_check
DOCKER_OK=0; NERD_OK=0
if [ -z "$ENGINE" ] || [ "$ENGINE" = docker ]; then check_docker; fi
if [ -z "$ENGINE" ] || [ "$ENGINE" = nerdctl ]; then check_nerdctl; fi

EXIST_KIND=""; EXIST_PY=""
if [ -f "$CFG" ]; then
  EXIST_KIND="$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1])).get("engine_kind", ""))' "$CFG" 2>/dev/null || true)"
  EXIST_PY="$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1])).get("python_image", ""))' "$CFG" 2>/dev/null || true)"
fi

CHOSEN=""
if [ -n "$ENGINE" ]; then
  if [ "$ENGINE" = docker ]; then
    [ "$DOCKER_OK" = 1 ] || { apparmor_note; die "docker: $DOCKER_WHY (--engine docker was requested; no fallback)"; }
    CHOSEN=docker
  else
    [ "$NERD_OK" = 1 ] || { apparmor_note; die "nerdctl: $NERD_WHY (--engine nerdctl was requested; no fallback)"; }
    CHOSEN=nerdctl
  fi
elif [ "$DOCKER_OK" = 1 ] && [ "$NERD_OK" = 1 ]; then
  if [ "$EXIST_KIND" = docker ] || [ "$EXIST_KIND" = nerdctl ]; then
    CHOSEN="$EXIST_KIND"
    info "both docker and nerdctl qualify; keeping engine from existing config: $CHOSEN (override with --engine)"
  else
    CHOSEN=nerdctl
    info "both docker and nerdctl qualify; chose nerdctl (override with --engine docker; make: SAFE_DOCKER_ENGINE=docker)"
  fi
elif [ "$DOCKER_OK" = 1 ]; then
  CHOSEN=docker
elif [ "$NERD_OK" = 1 ]; then
  CHOSEN=nerdctl
else
  echo "setup-safe-docker: no usable rootless engine:" >&2
  echo "  docker: $DOCKER_WHY" >&2
  echo "  nerdctl: $NERD_WHY" >&2
  apparmor_note
  exit 1
fi

if [ "$CHOSEN" = docker ]; then
  ENGINE_BIN="$DOCKER_BIN"; RUNTIME=runsc; SOCK="$DOCKER_SOCK"
else
  ENGINE_BIN="$NERD_BIN"; RUNTIME=io.containerd.runsc.v1; SOCK=""
fi

if [ "$DRY" = 1 ]; then
  info "[dry-run] engine: $CHOSEN ($ENGINE_BIN)"
  info "[dry-run] would pull and pin $PY_REF (reuse existing pin unless --refresh-images) and pull the builder image"
  info "[dry-run] would install $MODULE_DST and $PROXY_DST (state dir $STATE)"
  info "[dry-run] would selftest, then write $CFG (mode 0600); no changes made"
  echo "$RESTART_MSG"
  exit 0
fi

# ---- engine access for pins -------------------------------------------------
engine_run() {
  if [ "$CHOSEN" = docker ]; then
    env DOCKER_HOST="unix://$SOCK" DOCKER_CONTEXT=default "$ENGINE_BIN" "$@"
  else
    env XDG_RUNTIME_DIR="$XDG_DIR" "$ENGINE_BIN" "$@"
  fi
}

# pin_ref <ref> — pulls and prints <repo>@sha256:<digest> from RepoDigests.
pin_ref() {
  local d=""
  engine_run pull "$1" >/dev/null 2>&1 || die "pull failed for $1 (check network access and the engine)"
  d="$(engine_run image inspect --format '{{range .RepoDigests}}{{.}} {{end}}' "$1" 2>/dev/null | tr ' ' '\n' | grep -m 1 '@sha256:' || true)"
  [ -n "$d" ] || die "no repo digest found for $1"
  printf '%s\n' "$d"
}

# write_cfg <out> key=value... — writes JSON via python json.dumps; values are argv.
write_cfg() {
  python3 -I -c '
import json, sys
out, pairs = sys.argv[1], sys.argv[2:]
cfg = {"version": 1}
for kv in pairs:
    k, _, v = kv.partition("=")
    if k == "socket" and not v:
        continue
    cfg[k] = v
cfg["registries"] = ["docker.io", "ghcr.io", "quay.io", "gcr.io", "public.ecr.aws", "mcr.microsoft.com", "registry.k8s.io"]
with open(out, "w") as f:
    json.dump(cfg, f, indent=2, sort_keys=True)
    f.write("\n")
' "$@"
}

# ---- real run ---------------------------------------------------------------
mkdir -p "$CFG_DIR" "$INST_DIR" "$STATE"
chmod 700 "$STATE"

if [ "$REFRESH" = 0 ] && [ -n "$EXIST_PY" ] && [ "${EXIST_PY#*@sha256:}" != "$EXIST_PY" ]; then
  PY_PIN="$EXIST_PY"
  info "reusing pinned python image: $PY_PIN"
else
  PY_PIN="$(pin_ref "$PY_REF")"
  info "pinned python image: $PY_PIN"
fi
engine_run pull "$BUILDER_REF" >/dev/null 2>&1 || die "pull failed for builder image"

[ -f "$MODULE_SRC" ] || die "module source not found: $MODULE_SRC"
[ -f "$PROXY_SRC" ] || die "egress proxy source not found: $PROXY_SRC"
install -m 0644 "$MODULE_SRC" "$MODULE_DST"
install -m 0644 "$PROXY_SRC" "$PROXY_DST"

TMPCFG="$(mktemp "${CFG_DIR}/.safe-docker.json.XXXXXX")"
chmod 600 "$TMPCFG"
write_cfg "$TMPCFG" \
  engine="$ENGINE_BIN" engine_kind="$CHOSEN" socket="$SOCK" runtime="$RUNTIME" \
  xdg_runtime_dir="$XDG_DIR" project_root="$ROOT_DIR" state_dir="$STATE" \
  egress_proxy="$PROXY_DST" python_image="$PY_PIN" \
  builder_image="$BUILDER_REF"

rc=0
python3 -I "$MODULE_DST" selftest --config "$TMPCFG" || rc=$?
if [ "$rc" -ne 0 ]; then
  rm -f "$CFG"
  if [ "$rc" = 3 ]; then
    die "selftest exit 3: containers can reach services on this computer (host or loopback); feature left off, earlier config removed"
  fi
  die "selftest failed (rc=$rc); feature left off, earlier config removed"
fi
mv -f "$TMPCFG" "$CFG"
TMPCFG=""
info "safe docker enabled: engine=$CHOSEN root=$ROOT_DIR"
echo "$RESTART_MSG"
