#!/usr/bin/env bash
#
# live-sandbox-test.sh — End-to-end host verification for a live gshell sandbox.
# Verifies host prerequisites, non-root virtual userns (1000:1000), writable HOME
# and /workspace, nested bubblewrap (bwrap), guest Landlock ABI v3 (Linux),
# active agent --version, unselected agent isolation, fail-closed egress deny,
# allowlisted agent API egress reachability, and socat availability.
#
# Bash 3.2 compatible.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"

PREFIX=""
AGENT="claude"
PROFILE="penguintech"
ROOTFS_MODE="auto"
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
  --rootfs-mode <mode> Rootfs mode: auto, host, or image (default: auto -> host on Linux, image on macOS)
  --refresh            Re-run setup-gshell.sh (--force-config --skip-rootfs --skip-searxng --skip-gvisor); in image mode auto-rebuilds stale rootfs or runs tools sync
  --rebuild-rootfs     Implies --rootfs-mode image --refresh and always runs gshell rootfs build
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
    --rootfs-mode)
      require_value "$@"
      case "$2" in
        auto|host|image) ROOTFS_MODE="$2" ;;
        *)
          printf 'live-sandbox-test: invalid --rootfs-mode '\''%s'\'' (expected auto, host, or image)\n' "$2" >&2
          exit 2
          ;;
      esac
      shift 2
      ;;
    --refresh)
      REFRESH=1
      shift
      ;;
    --rebuild-rootfs)
      REFRESH=1
      REBUILD_ROOTFS=1
      ROOTFS_MODE="image"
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

EFFECTIVE_ROOTFS_MODE="$ROOTFS_MODE"
if [ "$EFFECTIVE_ROOTFS_MODE" = "auto" ]; then
  if [ "$HOST_OS" = "Linux" ] && [ "$REBUILD_ROOTFS" -eq 0 ]; then
    EFFECTIVE_ROOTFS_MODE="host"
  else
    EFFECTIVE_ROOTFS_MODE="image"
  fi
fi

RUN_ARGS=(run --rootfs-mode "$EFFECTIVE_ROOTFS_MODE")
if [ "$STANDALONE" -eq 1 ]; then
  RUN_ARGS+=(--standalone)
fi
RUN_ARGS+=(--agent "$AGENT")

SETUP_REFRESH_ARGS=(
  --agents "$AGENT"
  --profile "$PROFILE"
  --force-config
  --skip-rootfs
  --skip-searxng
  --skip-gvisor
)
if [ -n "$PREFIX" ]; then
  SETUP_REFRESH_ARGS+=(--skip-aliases --skip-mcp)
fi

rootfs_needs_rebuild() {
  local reasons=""
  if [ ! -d "${ROOTFS_DIR}/usr" ]; then
    reasons="${reasons:+${reasons}, }rootfs_missing"
  fi
  if [ ! -e "${ROOTFS_DIR}/usr/local/bin/${AGENT}" ] && [ ! -L "${ROOTFS_DIR}/usr/local/bin/${AGENT}" ] \
    && [ ! -e "${AGENTS_DIR}/${AGENT}/bin/${AGENT}" ] && [ ! -L "${AGENTS_DIR}/${AGENT}/bin/${AGENT}" ]; then
    reasons="${reasons:+${reasons}, }agent_${AGENT}_missing"
  fi
  if [ "$HOST_OS" = "Linux" ]; then
    if [ ! -x "${ROOTFS_DIR}/usr/bin/bwrap" ]; then
      reasons="${reasons:+${reasons}, }bwrap_missing"
    fi
    if [ ! -x "${ROOTFS_DIR}/usr/bin/socat" ]; then
      reasons="${reasons:+${reasons}, }socat_missing"
    fi
  fi
  if [ -n "$reasons" ]; then
    printf '%s\n' "$reasons"
  fi
}

case "$AGENT" in
  claude|opencode) ALLOW_URL="https://api.anthropic.com/" ;;
  codex)           ALLOW_URL="https://api.openai.com/" ;;
  agy)             ALLOW_URL="https://generativelanguage.googleapis.com/" ;;
esac

if [ "$DRY_RUN" -eq 1 ]; then
  printf 'live-sandbox-test (dry-run)\n'
  printf '  agent:       %s\n' "$AGENT"
  printf '  profile:     %s\n' "$PROFILE"
  printf '  host_os:     %s\n' "$HOST_OS"
  printf '  rootfs_mode: %s\n' "$EFFECTIVE_ROOTFS_MODE"
  printf '  gshell_bin:  %s\n' "$GSHELL_BIN"
  printf '  config_dir:  %s\n' "$CONFIG_DIR"
  printf '  rootfs_dir:  %s\n' "$ROOTFS_DIR"
  printf '  agents_dir:  %s\n' "$AGENTS_DIR"
  printf '  standalone:  %s\n' "$STANDALONE"
  if [ "$REFRESH" -eq 1 ]; then
    printf '  refresh:\n'
    printf '    %s/scripts/setup-gshell.sh %s\n' "$ROOT" "${SETUP_REFRESH_ARGS[*]}"
    if [ "$EFFECTIVE_ROOTFS_MODE" = "image" ] && [ "$REBUILD_ROOTFS" -eq 0 ]; then
      printf '    auto-rebuild via %s rootfs build if rootfs is missing/stale (otherwise tools sync)\n' "$GSHELL_BIN"
      printf '    %s tools sync --manifest %s/tools.yaml --rootfs %s --agents %s --agents-dir %s\n' "$GSHELL_BIN" "$CONFIG_DIR" "$ROOTFS_DIR" "$AGENT" "$AGENTS_DIR"
    fi
  fi
  if [ "$REBUILD_ROOTFS" -eq 1 ]; then
    printf '  rebuild_rootfs:\n'
    printf '    %s rootfs build --manifest %s/tools.yaml --rootfs %s --agents %s --agents-dir %s\n' "$GSHELL_BIN" "$CONFIG_DIR" "$ROOTFS_DIR" "$AGENT" "$AGENTS_DIR"
  fi
  printf '  checks (18):\n'
  printf '    1. doctor: %s doctor\n' "$GSHELL_BIN"
  printf '    2. userns_home: %s %s -- /bin/sh (verify uid=1000 gid=1000, writable HOME, /workspace)\n' "$GSHELL_BIN" "${RUN_ARGS[*]}"
  printf '    3. bwrap: %s %s -- bwrap --ro-bind / / --dev /dev --proc /proc -- /bin/echo bwrap-ok\n' "$GSHELL_BIN" "${RUN_ARGS[*]}"
  printf '    4. landlock: python3 syscall(444, 0, 0, 1) >= 3 on Linux (WARN on non-Linux)\n'
  printf '    5. agent_version: command -v %s && %s --version\n' "$AGENT" "$AGENT"
  printf '    6. agent_isolation: verify unselected agents absent from PATH\n'
  printf '    7. egress_deny: curl https://evil.example.org/ blocked by egress proxy\n'
  printf '    8. egress_allow: curl %s reaches upstream without proxy denial\n' "$ALLOW_URL"
  printf '    9. socat: command -v socat (WARN unless --rebuild-rootfs was set)\n'
  printf '   10. safe_fetch_mcp: verify encrypted host-side safe-fetch MCP bridge (4 tools, file:/// blocked, safe_exec run blocked)\n'
  printf '   11. searxng: verify safe_search reaches host SearXNG on 127.0.0.1:18888 (WARN if not running)\n'
  # shellcheck disable=SC2016
  printf '   12. agents_dir: verify ~/.agents mounted read-only at $HOME/.agents, /sandbox/.agents, and host mirror (WARN if absent)\n'
  printf '   13. interactive_pty: verify real PTY, /dev/tty, initial 30x100 size, and SIGWINCH resize to 45x140 (Linux only)\n'
  printf '   14. git_subdir_and_https: verify enclosing .git root mounted at /workspace and git ls-remote https://github.com/google/gvisor.git succeeds\n'
  printf '   15. github_mcp_gateway: verify GSHELL_MCP_GATEWAY_LOCAL_ADDR, ~/.claude.json github entry (claude), unknown server rejection, and live MCP probe (WARN if unauthenticated)\n'
  printf '   16. dbus_keyring: verify synthetic /etc/machine-id and private dbus-run-session + gnome-keyring-daemon (WARN if absent on host)\n'
  printf '   17. git_hooks_and_sign: verify read-only .git/hooks mount and host-side git-sign proxy trampoline/forged-payload rejection\n'
  printf '   18. rustup_crates_io: host-proxied RUSTUP_HOME and host rustup cargo fetch from index.crates.io (skipped without host toolchains or in image mode)\n'
  exit 0
fi

if [ "$REFRESH" -eq 1 ]; then
  printf '[INFO]  Refreshing binaries and config via setup-gshell.sh...\n'
  bash "${ROOT}/scripts/setup-gshell.sh" "${SETUP_REFRESH_ARGS[@]}"
  if [ "$EFFECTIVE_ROOTFS_MODE" = "image" ]; then
    if [ "$REBUILD_ROOTFS" -eq 0 ]; then
      if reasons="$(rootfs_needs_rebuild)" && [ -n "$reasons" ]; then
        printf '[INFO]  Rootfs at %s is stale/incomplete (%s) — rebuilding via gshell rootfs build...\n' "$ROOTFS_DIR" "$reasons"
        REBUILD_ROOTFS=1
      fi
    fi
    if [ "$REBUILD_ROOTFS" -eq 0 ]; then
      printf '[INFO]  Syncing host overlays (including gshell-guest) into %s...\n' "$ROOTFS_DIR"
      "$GSHELL_BIN" tools sync \
        --manifest "${CONFIG_DIR}/tools.yaml" \
        --rootfs "$ROOTFS_DIR" \
        --agents "$AGENT" \
        --agents-dir "$AGENTS_DIR"
    fi
  else
    printf '[INFO]  Host-proxied zero-overlay mode active; skipping rootfs build and tools sync.\n'
  fi
elif [ "$EFFECTIVE_ROOTFS_MODE" = "image" ] && [ "$REBUILD_ROOTFS" -eq 0 ]; then
  if reasons="$(rootfs_needs_rebuild)" && [ -n "$reasons" ]; then
    printf '[WARN]  Rootfs at %s appears stale/incomplete (%s); re-run with --rebuild-rootfs (or --refresh to auto-rebuild)\n' "$ROOTFS_DIR" "$reasons"
  fi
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
  local raw="$1" mode="${2:-tail}" filtered compact
  filtered="$(printf '%s\n' "$raw" | awk '!/^\{"fields":.*"level":"(DEBUG|INFO|WARN)"/ && !/^Running as unit: /')"
  compact="$(printf '%s\n' "$filtered" | tr '\r\n\t' '   ' | sed -e 's/  */ /g' -e 's/^ //' -e 's/ $//')"
  if [ -z "$compact" ]; then
    compact="$(printf '%s\n' "$raw" | tr '\r\n\t' '   ' | sed -e 's/  */ /g' -e 's/^ //' -e 's/ $//')"
  fi
  if [ "${#compact}" -gt 360 ]; then
    if [ "$mode" = "head" ]; then
      printf '%s...\n' "$(printf '%s' "$compact" | cut -c1-357)"
    else
      printf '...%s\n' "$(printf '%s' "$compact" | tail -c 357)"
    fi
  else
    printf '%s\n' "$compact"
  fi
}

cleanup_live_test_sandboxes() {
  if [ "$STANDALONE" -eq 0 ] && [ -x "$GSHELL_BIN" ]; then
    "$GSHELL_BIN" clean >/dev/null 2>&1 || true
  fi
}
trap cleanup_live_test_sandboxes EXIT

# 1. Host prerequisites (gshell doctor).
if out="$("$GSHELL_BIN" doctor 2>&1)"; then
  if [ "$STANDALONE" -eq 0 ] && [ -x "${INSTALL_DIR}/gshelld" ] && printf '%s\n' "$out" | grep -qF "WARN: running gshelld"; then
    record_fail "doctor" "$(one_line "$out")"
  else
    record_pass "doctor" "$(one_line "$out" head)"
  fi
else
  record_fail "doctor" "$(one_line "$out")"
fi

# 2. Boot, non-root virtual userns (1000:1000), zero child capabilities, writable HOME, and /workspace.
# shellcheck disable=SC2016
USERNS_CMD='set -eu; u="$(id -u)"; g="$(id -g)"; capeff="$(sed -n "s/^CapEff:[[:space:]]*//p" /proc/self/status 2>/dev/null || echo unknown)"; echo "uid=$u gid=$g capeff=$capeff home=${HOME:-} kernel=$(uname -s -r)"; [ "$u" = "1000" ] && [ "$g" = "1000" ]; [ "$capeff" = "0000000000000000" ]; [ -n "${HOME:-}" ] && [ -d "$HOME" ]; touch "$HOME/.gshell-live-probe" && rm -f "$HOME/.gshell-live-probe"; [ -d /workspace ]'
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

# 8. Allowlisted API egress reachability for the active agent endpoint.
# shellcheck disable=SC2016
EGRESS_ALLOW_CMD='set -eu; out="$(curl -sS --max-time 8 --connect-timeout 5 -D - -o /dev/null "$1" 2>&1)"; echo "$out"; ! printf "%s" "$out" | grep -qiE "X-GShell-Reason:|CONNECT tunnel failed|gshell-guest: proxy rejected"; printf "%s" "$out" | grep -qE "^HTTP/[0-9.]+ [0-9]{3}"'
if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- /bin/sh -c "$EGRESS_ALLOW_CMD" _ "$ALLOW_URL" 2>&1)"; then
  record_pass "egress_allow" "$(one_line "$out")"
else
  detail="$(one_line "$out")"
  if log_out="$("$GSHELL_BIN" logs --json --limit 5 2>/dev/null)" && [ -n "$log_out" ]; then
    detail="${detail} | last_log=$(one_line "$log_out")"
  fi
  record_fail "egress_allow" "$detail"
fi

# 9. socat availability inside the sandbox.
if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- /bin/sh -c 'command -v socat' 2>&1)"; then
  record_pass "socat" "$(one_line "$out")"
elif printf '%s\n' "$out" | grep -qE 'gshell error:|gshell-guest error:'; then
  record_fail "socat" "$(one_line "$out")"
elif [ "$EFFECTIVE_ROOTFS_MODE" = "host" ]; then
  record_warn "socat" "socat not installed on host; install with 'sudo apt install socat'"
elif [ "$REBUILD_ROOTFS" -eq 1 ]; then
  record_fail "socat" "socat missing even after --rebuild-rootfs ($(one_line "$out"))"
else
  record_warn "socat" "socat not yet installed in rootfs; re-run with --rebuild-rootfs"
fi

# 10. Encrypted host-side penguintech-safe-fetch MCP bridge verification.
MCP_PROBE_PY='import json, os, shutil, subprocess, sys
mode, agent = sys.argv[1], sys.argv[2]
sb_flag = os.environ.get("GSHELL_SANDBOX")
assert sb_flag == "1", f"GSHELL_SANDBOX={sb_flag!r}"
assert os.environ.get("GSHELL_MCP_LOCAL_ADDR"), "GSHELL_MCP_LOCAL_ADDR missing"
mcp_bin = shutil.which("gshell-safe-fetch-mcp")
if mode == "host" and not mcp_bin:
    raise SystemExit("gshell-safe-fetch-mcp not found on guest PATH")
if agent == "claude":
    with open(os.path.expanduser("~/.claude.json"), "r", encoding="utf-8") as fh:
        assert "penguintech-safe-fetch" in fh.read(), "missing penguintech-safe-fetch in ~/.claude.json"
cmd = [mcp_bin] if mcp_bin else ["/run/gshell/gshell-guest", "--mcp-stdio"]
reqs = "\n".join([
    json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
    json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    json.dumps({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "safe_fetch", "arguments": {"url": "file:///etc/passwd"}}}),
    json.dumps({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "safe_exec", "arguments": {"calls": [{"op": "run", "command": ["echo", "no"]}]}}}),
]) + "\n"
proc = subprocess.run(cmd, input=reqs, capture_output=True, text=True, timeout=10.0, check=True)
resps = [json.loads(ln) for ln in proc.stdout.splitlines() if ln.strip()]
assert len(resps) == 4, resps
assert resps[0]["result"]["serverInfo"]["name"] == "penguintech-safe-fetch", resps[0]
names = {t["name"] for t in resps[1]["result"]["tools"]}
assert names == {"safe_fetch", "check_url_safety", "safe_search", "safe_exec"}, names
assert resps[2]["result"]["isError"] is True and "BLOCKED:" in resps[2]["result"]["content"][0]["text"], resps[2]
exec_out = json.loads(resps[3]["result"]["content"][0]["text"])["results"][0]
assert exec_out["ok"] is False and "disabled for sandboxed MCP sessions" in exec_out["error"], exec_out
print(f"ok cmd={cmd[0]} tools={len(names)}")'
if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- python3 -c "$MCP_PROBE_PY" "$EFFECTIVE_ROOTFS_MODE" "$AGENT" 2>&1)"; then
  record_pass "safe_fetch_mcp" "$(one_line "$out")"
else
  record_fail "safe_fetch_mcp" "$(one_line "$out")"
fi

# 11. Local SearXNG safe_search check (WARN if host SearXNG is not running on 127.0.0.1:18888).
if python3 -c 'import socket; s=socket.create_connection(("127.0.0.1", 18888), 0.5); s.close()' 2>/dev/null; then
  SEARX_PROBE_PY='import json, shutil, subprocess
cmd = [shutil.which("gshell-safe-fetch-mcp") or "/run/gshell/gshell-guest"]
if cmd[0].endswith("gshell-guest"):
    cmd.append("--mcp-stdio")
req = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "safe_search", "arguments": {"query": "gvisor", "max_results": 2}}}) + "\n"
proc = subprocess.run(cmd, input=req, capture_output=True, text=True, timeout=15.0, check=True)
resp = json.loads(proc.stdout.strip())
assert resp["result"]["isError"] is False, resp
data = json.loads(resp["result"]["content"][0]["text"])
cnt = data.get("count", 0)
print(f"ok results={cnt}")'
  if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- python3 -c "$SEARX_PROBE_PY" 2>&1)"; then
    record_pass "searxng" "$(one_line "$out")"
  else
    record_fail "searxng" "$(one_line "$out")"
  fi
else
  record_warn "searxng" "SearXNG not reachable on 127.0.0.1:18888; start with 'scripts/setup-gshell.sh --skip-gvisor --skip-rootfs --skip-service --skip-aliases --skip-mcp'"
fi

# 12. Shared ~/.agents mount parity (HOME/.agents, /sandbox/.agents, host mirror) and read-only guard.
if [ -d "${HOME}/.agents" ]; then
  # shellcheck disable=SC2016
  AGENTS_CMD='set -eu; host_mirror="$1"; for d in "$HOME/.agents" /sandbox/.agents "$host_mirror"; do [ -d "$d" ] || { echo "missing_dir=$d"; exit 1; }; done; if touch "$HOME/.agents/.gshell-ro-probe" 2>/dev/null; then rm -f "$HOME/.agents/.gshell-ro-probe"; echo "writable=$HOME/.agents"; exit 1; fi; echo "ok home=$HOME/.agents sandbox=/sandbox/.agents mirror=$host_mirror"'
  if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- /bin/sh -c "$AGENTS_CMD" _ "${HOME}/.agents" 2>&1)"; then
    record_pass "agents_dir" "$(one_line "$out")"
  else
    record_fail "agents_dir" "$(one_line "$out")"
  fi
else
  record_warn "agents_dir" "host ${HOME}/.agents does not exist; skipping .agents mount verification"
fi

# 13. Interactive PTY allocation, /dev/tty, initial geometry, and SIGWINCH resize propagation (Linux only).
if [ "$HOST_OS" = "Linux" ]; then
  # shellcheck disable=SC2016
  PTY_PROBE_PY='import fcntl, os, pty, select, struct, subprocess, sys, termios, time
cmd = sys.argv[1:]
master, slave = pty.openpty()
fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 100, 0, 0))
guest_script = (
    "set -eu; "
    "[ -t 0 ] && [ -t 1 ]; "
    ": </dev/tty; "
    "init_sz=\"$(stty size </dev/tty)\"; "
    "printf \"PTY_INIT=%s\\n\" \"$init_sz\"; "
    "i=0; while [ \"$i\" -lt 80 ]; do "
    "  cur_sz=\"$(stty size </dev/tty)\"; "
    "  if [ \"$cur_sz\" = \"45 140\" ]; then printf \"PTY_RESIZED=%s\\n\" \"$cur_sz\"; exit 0; fi; "
    "  sleep 0.05; i=$((i + 1)); "
    "done; "
    "printf \"PTY_TIMEOUT=%s\\n\" \"$(stty size </dev/tty)\"; "
    "exit 1"
)
def _attach_ctty():
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
proc = subprocess.Popen(
    cmd + ["--", "/bin/sh", "-c", guest_script],
    stdin=slave, stdout=slave, stderr=slave,
    preexec_fn=_attach_ctty,
)
os.close(slave)
buf = b""
resized = False
deadline = time.monotonic() + 20.0
try:
    while time.monotonic() < deadline:
        r, _, _ = select.select([master], [], [], 0.1)
        if r:
            try:
                chunk = os.read(master, 4096)
            except OSError:
                chunk = b""
            if chunk:
                buf += chunk
                if not resized and b"PTY_INIT=30 100" in buf:
                    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 45, 140, 0, 0))
                    resized = True
            elif proc.poll() is not None:
                break
        elif proc.poll() is not None:
            break
    rc = proc.wait(timeout=5.0)
finally:
    if proc.poll() is None:
        proc.kill()
        proc.wait(timeout=5.0)
    os.close(master)
text = buf.decode("utf-8", errors="replace")
if rc != 0 or "PTY_INIT=30 100" not in text or "PTY_RESIZED=45 140" not in text:
    raise SystemExit(f"rc={rc} resized={resized} out={text!r}")
print("ok init=30x100 resized=45x140")'
  if out="$(python3 -c "$PTY_PROBE_PY" "$GSHELL_BIN" "${RUN_ARGS[@]}" 2>&1)"; then
    record_pass "interactive_pty" "$(one_line "$out")"
  else
    record_fail "interactive_pty" "$(one_line "$out")"
  fi
else
  record_warn "interactive_pty" "skipped on host OS '${HOST_OS}' (Linux runsc console-socket PTY check)"
fi

# 14. Enclosing git repo discovery from subdirectory + git-remote-https allowlist check.
# shellcheck disable=SC2016
GIT_SUBDIR_CMD='set -eu; inside="$(git rev-parse --is-inside-work-tree)"; [ "$inside" = "true" ]; cwd="$(pwd)"; case "$cwd" in */gshell|*/gvisor-sandbox) ;; *) echo "unexpected_cwd=$cwd"; exit 1 ;; esac; out="$(GIT_TERMINAL_PROMPT=0 git ls-remote --heads https://github.com/google/gvisor.git master 2>&1)"; ! printf "%s" "$out" | grep -qiE "403|binary_not_allowed|X-GShell-Reason:"; [ -n "$out" ]; echo "ok cwd=$cwd sha=$(printf "%s" "$out" | awk "{print substr(\$1,1,12)}")"'
if out="$(cd "$ROOT" && "$GSHELL_BIN" "${RUN_ARGS[@]}" -- /bin/sh -c "$GIT_SUBDIR_CMD" 2>&1)"; then
  record_pass "git_subdir_and_https" "$(one_line "$out")"
else
  record_fail "git_subdir_and_https" "$(one_line "$out")"
fi

# 15. Multiplexed Host MCP Gateway (github) wiring, unknown-server rejection, and live probe when authenticated.
GH_MCP_AUTHED=0
if [ -x "${INSTALL_DIR}/gshell-mcp-bridge" ]; then
  if st_json="$("${INSTALL_DIR}/gshell-mcp-bridge" --status --json --server github 2>/dev/null)" \
    && python3 -c 'import json, sys; sys.exit(0 if json.loads(sys.argv[1]).get("authenticated") is True else 1)' "$st_json" 2>/dev/null; then
    GH_MCP_AUTHED=1
  fi
fi
GW_PROBE_PY='import json, os, shutil, subprocess, sys
agent, authed = sys.argv[1], sys.argv[2] == "1"
gw_addr = os.environ.get("GSHELL_MCP_GATEWAY_LOCAL_ADDR")
assert gw_addr, "GSHELL_MCP_GATEWAY_LOCAL_ADDR missing"
if agent == "claude":
    with open(os.path.expanduser("~/.claude.json"), "r", encoding="utf-8") as fh:
        doc = json.load(fh)
    assert "github" in doc.get("mcpServers", {}), "missing github entry in ~/.claude.json"
gw_bin = shutil.which("gshell-mcp-bridge")
bad_cmd = [gw_bin, "--server", "nonexistent-mcp-check"] if gw_bin else ["/run/gshell/gshell-guest", "--mcp-stdio", "--server", "nonexistent-mcp-check"]
bad = subprocess.run(bad_cmd, input="{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n", capture_output=True, text=True, timeout=5.0)
assert bad.returncode != 0, f"expected unknown server rejection, got rc={bad.returncode}"
if authed:
    live_cmd = [gw_bin, "--server", "github"] if gw_bin else ["/run/gshell/gshell-guest", "--mcp-stdio", "--server", "github"]
    reqs = "\n".join([
        json.dumps({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "gshell-live-test", "version": "1.0"},
            },
        }),
        json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    ]) + "\n"
    proc = subprocess.run(live_cmd, input=reqs, capture_output=True, text=True, timeout=15.0, check=True)
    resps = [json.loads(ln) for ln in proc.stdout.splitlines() if ln.strip()]
    summary = [
        (r.get("id"), "result" if "result" in r else ("error" if "error" in r else list(r.keys())), r.get("error"))
        for r in resps if isinstance(r, dict)
    ]
    by_id = {r.get("id"): r for r in resps if isinstance(r, dict) and "id" in r}
    assert 1 in by_id and "result" in by_id[1], f"init failed: {summary}"
    assert 2 in by_id and "tools" in by_id[2].get("result", {}), f"tools/list failed: {summary}"
    tools = by_id[2]["result"]["tools"]
    print(f"ok live_tools={len(tools)} addr={gw_addr}")
else:
    print(f"ok_unauth addr={gw_addr}")'
if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- python3 -c "$GW_PROBE_PY" "$AGENT" "$GH_MCP_AUTHED" 2>&1)"; then
  if [ "$GH_MCP_AUTHED" -eq 1 ]; then
    record_pass "github_mcp_gateway" "$(one_line "$out")"
  else
    record_warn "github_mcp_gateway" "env/config/unknown-server OK; GitHub MCP not authenticated on host (run 'gh auth login --web' or 'gshell-mcp-bridge --login github')"
  fi
else
  record_fail "github_mcp_gateway" "$(one_line "$out")"
fi

# 16. Synthetic /etc/machine-id and private D-Bus + gnome-keyring-daemon readiness.
# shellcheck disable=SC2016
DBUS_KEYRING_CMD='set -eu; [ -s /etc/machine-id ] || { echo "missing_machine_id"; exit 1; }; if ! command -v dbus-run-session >/dev/null 2>&1 || ! command -v gnome-keyring-daemon >/dev/null 2>&1; then echo "DBUS_SKIP=missing_host_dbus_or_keyring"; exit 0; fi; dbus-run-session -- /bin/sh -c '\''eval "$(gnome-keyring-daemon --start --components=secrets </dev/null 2>/dev/null || true)"; [ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] && echo "ok dbus=$DBUS_SESSION_BUS_ADDRESS"'\'''
if out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- /bin/sh -c "$DBUS_KEYRING_CMD" 2>&1)"; then
  if printf '%s\n' "$out" | grep -qF "DBUS_SKIP=missing_host_dbus_or_keyring"; then
    record_warn "dbus_keyring" "/etc/machine-id OK; dbus-run-session or gnome-keyring-daemon not installed on host"
  else
    record_pass "dbus_keyring" "$(one_line "$out")"
  fi
else
  record_fail "dbus_keyring" "$(one_line "$out")"
fi

# 17. Read-only .git/hooks (or .git-common/hooks) and host-side git-sign proxy readiness.
# shellcheck disable=SC2016
GIT_HOOKS_SIGN_CMD='set -eu; hooks_dir=""; if [ -d .git/hooks ]; then hooks_dir=".git/hooks"; elif [ -d /workspace/.git/hooks ]; then hooks_dir="/workspace/.git/hooks"; elif [ -d /workspace/.git-common/hooks ]; then hooks_dir="/workspace/.git-common/hooks"; fi; if [ -n "$hooks_dir" ]; then ls "$hooks_dir" >/dev/null; if touch "$hooks_dir/.gshell-ro-hook-probe" 2>/dev/null; then rm -f "$hooks_dir/.gshell-ro-hook-probe"; echo "writable_hooks=$hooks_dir"; exit 1; fi; fi; [ -n "${GSHELL_GIT_SIGN_LOCAL_ADDR:-}" ] || { echo "missing GSHELL_GIT_SIGN_LOCAL_ADDR"; exit 1; }; [ -x /run/gshell/gshell-git-sign ] || { echo "missing /run/gshell/gshell-git-sign"; exit 1; }; if [ -f /root/.gitconfig ]; then grep -qF "program = /run/gshell/gshell-git-sign" /root/.gitconfig || { echo "missing git-sign program in /root/.gitconfig"; exit 1; }; fi; if printf "not a git commit\n" | /run/gshell/gshell-git-sign -bsa >/dev/null 2>&1; then echo "forged_payload_accepted"; exit 1; fi; echo "ok hooks=${hooks_dir:-masked} addr=$GSHELL_GIT_SIGN_LOCAL_ADDR"'
if out="$(cd "$ROOT" && "$GSHELL_BIN" "${RUN_ARGS[@]}" -- /bin/sh -c "$GIT_HOOKS_SIGN_CMD" 2>&1)"; then
  record_pass "git_hooks_and_sign" "$(one_line "$out")"
else
  record_fail "git_hooks_and_sign" "$(one_line "$out")"
fi

# 18. Host-proxied rustup cargo reaches crates.io (host mode only). Skips (WARN, never PASS) when the
# host has no usable rustup toolchain or the guest RUSTUP_HOME was deliberately set to something else.
# shellcheck disable=SC2016
RUSTUP_CRATES_CMD='set -eu; want_home="$1"; cargo_bin="$2"; rustc_bin="$3"; if [ -z "${RUSTUP_HOME:-}" ]; then echo "RUSTUP_HOME unset (expected $want_home)"; exit 1; fi; if [ "$RUSTUP_HOME" != "$want_home" ]; then echo "RUSTUP_LIVE=skip RUSTUP_HOME=$RUSTUP_HOME set by policy, pass-through or CLI"; exit 0; fi; [ -x "$cargo_bin" ] || { echo "cargo not executable in sandbox: $cargo_bin"; exit 1; }; [ -x "$rustc_bin" ] || { echo "rustc not executable in sandbox: $rustc_bin"; exit 1; }; export RUSTC="$rustc_bin"; dir="/tmp/gshell-rustup-live.$$"; export CARGO_HOME="/tmp/gshell-rustup-live-cargo.$$"; rm -rf "$dir" "$CARGO_HOME"; mkdir -p "$dir/src"; printf "%s\n" "[package]" "name = \"rustup-probe\"" "version = \"0.0.0\"" "edition = \"2021\"" "" "[dependencies]" "itoa = \"=1.0.11\"" > "$dir/Cargo.toml"; : > "$dir/src/lib.rs"; set +e; out="$(cd "$dir" && timeout 60 "$cargo_bin" fetch 2>&1)"; rc=$?; set -e; printf "%s\n" "$out" | tail -20; rm -rf "$dir" "$CARGO_HOME"; if [ "$rc" -eq 124 ]; then echo "RUSTUP_LIVE=timeout"; exit 1; fi; if [ "$rc" -ne 0 ]; then echo "RUSTUP_LIVE=fail rc=$rc"; exit 1; fi; echo "RUSTUP_LIVE=ok"'
RUSTUP_HOST_HOME="${HOME}/.rustup"
RUSTUP_HOST_CARGO=""
RUSTUP_HOST_RUSTC=""
rustup_skip_reason=""
if [ "$EFFECTIVE_ROOTFS_MODE" != "host" ]; then
  record_warn "rustup_crates_io" "skipped in '${EFFECTIVE_ROOTFS_MODE}' rootfs mode (host-proxied rustup applies to host mode only)"
else
  if ! command -v rustup >/dev/null 2>&1; then
    rustup_skip_reason="rustup is not installed on the host"
  else
    # Resolve from / so a repo-local rust-toolchain file or cwd cannot change the answer.
    RUSTUP_HOST_CARGO="$(cd / && rustup which cargo 2>/dev/null || true)"
    if [ -z "$RUSTUP_HOST_CARGO" ]; then
      rustup_skip_reason="'rustup which cargo' resolved nothing (no default toolchain configured)"
    fi
  fi
  if [ -z "$rustup_skip_reason" ] && ! command -v python3 >/dev/null 2>&1; then
    rustup_skip_reason="python3 is needed on the host to resolve symlinks"
  fi
  if [ -z "$rustup_skip_reason" ]; then
    real_cargo="$(python3 -I -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$RUSTUP_HOST_CARGO")"
    real_tc="$(python3 -I -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "${RUSTUP_HOST_HOME}/toolchains")"
    if [ -z "$real_tc" ] || [ ! -d "$real_tc" ]; then
      rustup_skip_reason="no toolchains directory at ${RUSTUP_HOST_HOME}/toolchains"
    else
      case "$real_cargo" in
        "$real_tc"/*) ;;
        *) rustup_skip_reason="resolved cargo ${real_cargo} is not under ${real_tc}" ;;
      esac
    fi
  fi
  if [ -z "$rustup_skip_reason" ]; then
    RUSTUP_HOST_RUSTC="$(dirname "$RUSTUP_HOST_CARGO")/rustc"
    [ -x "$RUSTUP_HOST_RUSTC" ] || rustup_skip_reason="no executable rustc next to ${RUSTUP_HOST_CARGO}"
  fi
  if [ -n "$rustup_skip_reason" ]; then
    record_warn "rustup_crates_io" "skipped: ${rustup_skip_reason}"
  elif out="$("$GSHELL_BIN" "${RUN_ARGS[@]}" -- /bin/sh -c "$RUSTUP_CRATES_CMD" _ "$RUSTUP_HOST_HOME" "$RUSTUP_HOST_CARGO" "$RUSTUP_HOST_RUSTC" 2>&1)"; then
    if printf '%s\n' "$out" | grep -q 'RUSTUP_LIVE=skip'; then
      record_warn "rustup_crates_io" "skipped: $(one_line "$out")"
    else
      record_pass "rustup_crates_io" "cargo=${RUSTUP_HOST_CARGO} $(one_line "$out")"
    fi
  elif printf '%s\n' "$out" | grep -qiE '403|binary_not_allowed|forbidden'; then
    record_fail "rustup_crates_io" "cargo=${RUSTUP_HOST_CARGO} blocked by egress (403/binary_not_allowed): $(one_line "$out")"
  else
    record_fail "rustup_crates_io" "cargo=${RUSTUP_HOST_CARGO} $(one_line "$out")"
  fi
fi

printf 'live-sandbox-test: examined=%d passed=%d failed=%d warned=%d\n' "$EXAMINED" "$PASSED" "$FAILED" "$WARNED"
if [ "$FAILED" -ne 0 ] || [ "$PASSED" -eq 0 ]; then
  exit 1
fi
