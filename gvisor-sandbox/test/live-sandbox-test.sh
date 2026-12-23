#!/usr/bin/env bash
#
# live-sandbox-test.sh — End-to-end host verification for a live gshell sandbox.
# Verifies host prerequisites, non-root virtual userns (1000:1000), writable HOME
# and /workspace, nested bubblewrap (bwrap), guest Landlock ABI v3 (Linux),
# active agent --version, unselected agent isolation, fail-closed egress deny,
# and socat availability.
#
# Bash 3.2 compatible.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"

PREFIX=""
AGENT="claude"
PROFILE="penguintech"
REFRESH=0
REBUILD_ROOTFS=0
STANDALONE=0
DRY_RUN=0

usage() {
  cat <<'EOF'
live-sandbox-test.sh — Verify a live gshell + gVisor sandbox end-to-end on the host

Usage:
  test/live-sandbox-test.sh [options]

Options:
  --prefix <dir>       Use <dir>/{bin,config,rootfs,agents} (e.g. /tmp/gshell-try)
  --agent <name>       Agent to verify: claude, codex, agy, antigravity, opencode (default: claude)
  --profile <name|dir> Profile passed to setup-gshell.sh during --refresh/--rebuild-rootfs (default: penguintech)
  --refresh            Re-run setup-gshell.sh (--force-config --skip-rootfs --skip-searxng --skip-gvisor) and tools sync
  --rebuild-rootfs     Implies --refresh and runs gshell rootfs build (installs newly added apt packages like socat)
  --standalone         Pass --standalone to gshell run (in-process proxy instead of gshelld)
  --dry-run            Print resolved paths, refresh commands, and planned checks without running them
  --help, -h           Show usage
EOF
}

normalize_agent() {
  local raw
  raw="$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')"
  case "$raw" in
    claude|codex|agy|opencode) printf '%s\n' "$raw" ;;
    antigravity) printf 'agy\n' ;;
    *)
      printf 'live-sandbox-test: unknown agent '\''%s'\'' (expected claude, codex, agy, antigravity, or opencode)\n' "$1" >&2
      return 2
      ;;
  esac
}

require_value() {
  if [ "$#" -lt 2 ] || [ -z "$2" ]; then
    printf 'live-sandbox-test: option %s requires a value\n' "$1" >&2
    exit 2
  fi
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --prefix)
      require_value "$@"
      PREFIX="$2"
      shift 2
      ;;
    --agent)
      require_value "$@"
      AGENT="$(normalize_agent "$2")"
      shift 2
      ;;
    --profile)
      require_value "$@"
      PROFILE="$2"
      shift 2
      ;;
    --refresh)
      REFRESH=1
      shift
      ;;
    --rebuild-rootfs)
      REFRESH=1
      REBUILD_ROOTFS=1
      shift
      ;;
    --standalone)
      STANDALONE=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      printf 'live-sandbox-test: unknown option '\''%s'\'' (try --help)\n' "$1" >&2
      exit 2
      ;;
  esac
done

if [ -n "$PREFIX" ]; then
  PREFIX="${PREFIX%/}"
  INSTALL_DIR="${PREFIX}/bin"
  CONFIG_DIR="${PREFIX}/config"
  ROOTFS_DIR="${PREFIX}/rootfs"
  AGENTS_DIR="${PREFIX}/agents"
else
  INSTALL_DIR="${GSHELL_INSTALL_DIR:-$HOME/.local/bin}"
  CONFIG_DIR="${GSHELL_CONFIG_DIR:-$HOME/.config/gshell}"
  ROOTFS_DIR="${GSHELL_ROOTFS_DIR:-$HOME/.local/share/gshell/rootfs}"
  AGENTS_DIR="${GSHELL_AGENTS_DIR:-$HOME/.local/share/gshell/agents}"
fi

export GSHELL_INSTALL_DIR="$INSTALL_DIR"
export GSHELL_CONFIG_DIR="$CONFIG_DIR"
export GSHELL_ROOTFS_DIR="$ROOTFS_DIR"
export GSHELL_AGENTS_DIR="$AGENTS_DIR"

GSHELL_BIN="${INSTALL_DIR}/gshell"
HOST_OS="$(uname -s)"

RUN_ARGS=(run)
if [ "$STANDALONE" -eq 1 ]; then
  RUN_ARGS+=(--standalone)
fi
RUN_ARGS+=(--agent "$AGENT")

if [ "$DRY_RUN" -eq 1 ]; then
  printf 'live-sandbox-test (dry-run)\n'
  printf '  agent:      %s\n' "$AGENT"
  printf '  profile:    %s\n' "$PROFILE"
  printf '  host_os:    %s\n' "$HOST_OS"
  printf '  gshell_bin: %s\n' "$GSHELL_BIN"
  printf '  config_dir: %s\n' "$CONFIG_DIR"
  printf '  rootfs_dir: %s\n' "$ROOTFS_DIR"
  printf '  agents_dir: %s\n' "$AGENTS_DIR"
  printf '  standalone: %s\n' "$STANDALONE"
  if [ "$REFRESH" -eq 1 ]; then
    printf '  refresh:\n'
    printf '    %s/scripts/setup-gshell.sh --agents %s --profile %s --force-config --skip-rootfs --skip-searxng --skip-gvisor\n' "$ROOT" "$AGENT" "$PROFILE"
    printf '    %s tools sync --manifest %s/tools.yaml --rootfs %s --agents %s --agents-dir %s\n' "$GSHELL_BIN" "$CONFIG_DIR" "$ROOTFS_DIR" "$AGENT" "$AGENTS_DIR"
  fi
  if [ "$REBUILD_ROOTFS" -eq 1 ]; then
    printf '  rebuild_rootfs:\n'
    printf '    %s rootfs build --manifest %s/tools.yaml --rootfs %s --agents %s --agents-dir %s\n' "$GSHELL_BIN" "$CONFIG_DIR" "$ROOTFS_DIR" "$AGENT" "$AGENTS_DIR"
  fi
  printf '  checks (8):\n'
  printf '    1. doctor: %s doctor\n' "$GSHELL_BIN"
  printf '    2. userns_home: %s %s -- /bin/sh (verify uid=1000 gid=1000, writable HOME, /workspace)\n' "$GSHELL_BIN" "${RUN_ARGS[*]}"
  printf '    3. bwrap: %s %s -- bwrap --ro-bind / / --dev /dev --proc /proc -- /bin/echo bwrap-ok\n' "$GSHELL_BIN" "${RUN_ARGS[*]}"
  printf '    4. landlock: python3 syscall(444, 0, 0, 1) >= 3 on Linux (WARN on non-Linux)\n'
  printf '    5. agent_version: command -v %s && %s --version\n' "$AGENT" "$AGENT"
  printf '    6. agent_isolation: verify unselected agents absent from PATH\n'
  printf '    7. egress_deny: curl https://evil.example.org/ blocked by egress proxy\n'
  printf '    8. socat: command -v socat (WARN unless --rebuild-rootfs was set)\n'
  exit 0
fi

if [ "$REFRESH" -eq 1 ]; then
  printf '[INFO]  Refreshing binaries and config via setup-gshell.sh...\n'
  bash "${ROOT}/scripts/setup-gshell.sh" \
    --agents "$AGENT" \
    --profile "$PROFILE" \
    --force-config \
    --skip-rootfs \
    --skip-searxng \
    --skip-gvisor
  printf '[INFO]  Syncing host overlays (including gshell-guest) into %s...\n' "$ROOTFS_DIR"
  "$GSHELL_BIN" tools sync \
    --manifest "${CONFIG_DIR}/tools.yaml" \
    --rootfs "$ROOTFS_DIR" \
    --agents "$AGENT" \
    --agents-dir "$AGENTS_DIR"
fi

if [ "$REBUILD_ROOTFS" -eq 1 ]; then
  printf '[INFO]  Rebuilding rootfs at %s...\n' "$ROOTFS_DIR"
  "$GSHELL_BIN" rootfs build \
    --manifest "${CONFIG_DIR}/tools.yaml" \
    --rootfs "$ROOTFS_DIR" \
    --agents "$AGENT" \
    --agents-dir "$AGENTS_DIR"
fi

if [ ! -x "$GSHELL_BIN" ]; then
  printf 'live-sandbox-test: gshell binary not found or not executable: %s\n' "$GSHELL_BIN" >&2
  exit 1
fi

EXAMINED=0
PASSED=0
FAILED=0
WARNED=0

record_pass() {
  local name="$1" detail="$2"
  EXAMINED=$((EXAMINED + 1))
  PASSED=$((PASSED + 1))
  printf '[PASS]  %s — %s\n' "$name" "$detail"
}

record_fail() {
  local name="$1" detail="$2"
  EXAMINED=$((EXAMINED + 1))
  FAILED=$((FAILED + 1))
  printf '[FAIL]  %s — %s\n' "$name" "$detail" >&2
}

record_warn() {
  local name="$1" detail="$2"
  EXAMINED=$((EXAMINED + 1))
  WARNED=$((WARNED + 1))
  printf '[WARN]  %s — %s\n' "$name" "$detail"
}

one_line() {
  printf '%s' "$1" | tr '\r\n' '  ' | cut -c1-240
}

# 1. Host prerequisites (gshell doctor).
if out="$("$GSHELL_BIN" doctor 2>&1)"; then
  record_pass "doctor" "$(one_line "$out")"
else
  record_fail "doctor" "$(one_line "$out")"
fi

# 2. Boot, non-root virtual userns (1000:1000), writable HOME, and /workspace.
# shellcheck disable=SC2016
USERNS_CMD='set -eu; u="$(id -u)"; g="$(id -g)"; echo "uid=$u gid=$g home=${HOME:-} kernel=$(uname -s -r)"; [ "$u" = "1000" ] && [ "$g" = "1000" ]; [ -n "${HOME:-}" ] && [ -d "$HOME" ]; touch "$HOME/.gshell-live-probe" && rm -f "$HOME/.gshell-live-probe"; [ -d /workspace ]'
if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- /bin/sh -c "$USERNS_CMD" 2>&1)"; then
  record_pass "userns_home" "$(one_line "$out")"
else
  record_fail "userns_home" "$(one_line "$out")"
fi

# 3. Nested bubblewrap (bwrap) namespaces.
if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- bwrap --ro-bind / / --dev /dev --proc /proc -- /bin/echo bwrap-ok 2>&1)" \
  && printf '%s\n' "$out" | grep -qF "bwrap-ok"; then
  record_pass "bwrap" "bwrap-ok"
else
  record_fail "bwrap" "$(one_line "$out")"
fi

# 4. Guest Landlock ABI v3 probe (Linux only; macOS sentrydarwin predates gVisor Landlock).
if [ "$HOST_OS" = "Linux" ]; then
  LANDLOCK_PY='import ctypes, sys; libc = ctypes.CDLL(None, use_errno=True); abi = libc.syscall(444, 0, 0, 1); print(f"landlock_abi={abi} errno={ctypes.get_errno()}"); sys.exit(0 if abi >= 3 else 1)'
  if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- python3 -c "$LANDLOCK_PY" 2>&1)"; then
    record_pass "landlock" "$(one_line "$out")"
  else
    record_fail "landlock" "$(one_line "$out")"
  fi
else
  record_warn "landlock" "skipped on host OS '${HOST_OS}' (sentrydarwin predates gVisor Landlock ABI v3)"
fi

# 5. Active agent binary & --version.
# shellcheck disable=SC2016
AGENT_VER_CMD='set -eu; p="$(command -v "$1")"; v="$("$1" --version 2>&1)"; echo "bin=$p version=$v"; [ -n "$v" ]'
if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- /bin/sh -c "$AGENT_VER_CMD" _ "$AGENT" 2>&1)"; then
  record_pass "agent_version" "$(one_line "$out")"
else
  record_fail "agent_version" "$(one_line "$out")"
fi

# 6. Unselected agent isolation.
# shellcheck disable=SC2016
ISOLATION_CMD='set -eu; active="$1"; leaked=""; for other in claude codex agy opencode; do [ "$other" = "$active" ] && continue; if p="$(command -v "$other" 2>/dev/null)"; then leaked="${leaked:+${leaked}, }${other}=${p}"; fi; done; if [ -n "$leaked" ]; then echo "leaked: $leaked"; exit 1; fi; echo "isolated ($active only)"'
if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- /bin/sh -c "$ISOLATION_CMD" _ "$AGENT" 2>&1)"; then
  record_pass "agent_isolation" "$(one_line "$out")"
else
  record_fail "agent_isolation" "$(one_line "$out")"
fi

# 7. Fail-closed egress deny (https://evil.example.org/).
# shellcheck disable=SC2016
EGRESS_DENY_CMD='if out="$(curl -sS --max-time 8 --connect-timeout 5 -D - -o /dev/null https://evil.example.org/ 2>&1)"; then rc=0; else rc=$?; fi; echo "$out"; [ "$rc" -ne 0 ] && printf "%s" "$out" | grep -qiE "403|forbidden|denied|connect tunnel failed|proxy"'
if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- /bin/sh -c "$EGRESS_DENY_CMD" 2>&1)"; then
  record_pass "egress_deny" "$(one_line "$out")"
else
  record_fail "egress_deny" "$(one_line "$out")"
fi

# 8. socat availability inside the rootfs.
if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- /bin/sh -c 'command -v socat' 2>&1)"; then
  record_pass "socat" "$(one_line "$out")"
elif [ "$REBUILD_ROOTFS" -eq 1 ]; then
  record_fail "socat" "socat missing even after --rebuild-rootfs ($(one_line "$out"))"
else
  record_warn "socat" "socat not yet installed in rootfs; re-run with --rebuild-rootfs"
fi

printf 'live-sandbox-test: examined=%d passed=%d failed=%d warned=%d\n' "$EXAMINED" "$PASSED" "$FAILED" "$WARNED"
if [ "$FAILED" -ne 0 ] || [ "$PASSED" -eq 0 ]; then
  exit 1
fi
