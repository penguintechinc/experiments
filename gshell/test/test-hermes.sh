#!/usr/bin/env bash
#
# test-hermes.sh — Offline test suite for scripts/setup-hermes.sh, harness-hermes plugin,
# transparent hermes/hermes-agent shims, recursion guard, YAML MCP sync, and uninstall.
#
# Bash 3.2 compatible.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${HERE}/.." && pwd)"
SETUP_SCRIPT="${REPO_ROOT}/scripts/setup-hermes.sh"
PASS=0
FAIL=0

TMP="$(mktemp -d "${TMPDIR:-/tmp}/gshell-hermes-test.XXXXXX")"
GSHELLD_PID=""
cleanup() {
  if [ -n "$GSHELLD_PID" ]; then
    kill "$GSHELLD_PID" 2>/dev/null || true
    wait "$GSHELLD_PID" 2>/dev/null || true
  fi
  if [ -d "$TMP/fake-runsc-pids" ]; then
    for pf in "$TMP/fake-runsc-pids"/*.pid; do
      [ -f "$pf" ] || continue
      p="$(cat "$pf" 2>/dev/null || true)"
      [ -n "$p" ] && kill "$p" 2>/dev/null || true
    done
  fi
  rm -rf "$TMP"
}
trap cleanup EXIT

pass() { PASS=$((PASS + 1)); }
fail() { printf 'FAIL: %s\n' "$1" >&2; FAIL=$((FAIL + 1)); }

GSHELL_TEST_BIN=""
if [ -x "${REPO_ROOT}/target/debug/gshell" ]; then
  GSHELL_TEST_BIN="${REPO_ROOT}/target/debug/gshell"
elif [ -x "${REPO_ROOT}/target/release/gshell" ]; then
  GSHELL_TEST_BIN="${REPO_ROOT}/target/release/gshell"
fi
[ -n "$GSHELL_TEST_BIN" ] || { echo "test-hermes: built gshell binary not found in target/debug or target/release" >&2; exit 2; }

# 1. --help exits 0 and documents key flags.
HELP_OUT="$(bash "$SETUP_SCRIPT" --help 2>&1)"
if printf '%s\n' "$HELP_OUT" | grep -qF -- '--install-service' \
  && printf '%s\n' "$HELP_OUT" | grep -qF -- '--uninstall' \
  && printf '%s\n' "$HELP_OUT" | grep -qF -- '--hermes-home'; then
  pass
else
  fail "setup-hermes.sh --help missing expected flags"
fi

# 2. --dry-run performs zero filesystem mutations.
DRY_HOME="$TMP/dry_home"
DRY_BIN="$DRY_HOME/.local/bin"
DRY_CFG="$DRY_HOME/.config/gshell"
DRY_HH="$DRY_HOME/.hermes"
mkdir -p "$DRY_BIN" "$DRY_CFG"
ln -s "$GSHELL_TEST_BIN" "$DRY_BIN/gshell"
DRY_OUT="$(env -i HOME="$DRY_HOME" PATH="/usr/bin:/bin" \
  bash "$SETUP_SCRIPT" --dry-run --install-dir "$DRY_BIN" --config-dir "$DRY_CFG" --hermes-home "$DRY_HH" --install-service 2>&1)"
if printf '%s\n' "$DRY_OUT" | grep -qF '[dry-run]' \
  && [ ! -e "$DRY_CFG/harnesses.d/30-plugin-harness-hermes.yaml" ] \
  && [ ! -e "$DRY_BIN/gshell-wrap-hermes" ] \
  && [ ! -e "$DRY_BIN/hermes" ] \
  && [ ! -e "$DRY_HH/config.yaml" ] \
  && [ ! -e "$DRY_HOME/.bashrc" ]; then
  pass
else
  printf '%s\n' "$DRY_OUT" >&2
  fail "setup-hermes.sh --dry-run mutated the filesystem or missed [dry-run] output"
fi

# 3. Full install with fake Nous-layout Hermes installation + real built gshell binary.
T_HOME="$TMP/home"
T_BIN="$T_HOME/.local/bin"
T_CFG="$T_HOME/.config/gshell"
T_HH="$T_HOME/.hermes"
REAL_HERMES="$T_HH/hermes-agent/.hermes/bin/hermes"
mkdir -p "$T_BIN" "$T_CFG" "$(dirname "$REAL_HERMES")"
ln -s "$GSHELL_TEST_BIN" "$T_BIN/gshell"
printf 'version: 1\n' > "$T_CFG/agent-policy.yaml"

cat > "$REAL_HERMES" <<'EOF'
#!/usr/bin/env bash
printf 'REAL_HERMES:%s\n' "$*"
EOF
chmod 0755 "$REAL_HERMES"

cat > "$T_BIN/hermes" <<EOF
#!/bin/sh
# ORIGINAL_HERMES_LAUNCHER
exec ${REAL_HERMES} "\$@"
EOF
cat > "$T_BIN/hermes-agent" <<EOF
#!/bin/sh
# ORIGINAL_HERMES_AGENT_LAUNCHER
exec ${REAL_HERMES} --run-module run_agent "\$@"
EOF
chmod 0755 "$T_BIN/hermes" "$T_BIN/hermes-agent"

cat > "$T_HH/config.yaml" <<'EOF'
# Top comment preserved
model:
  default: openrouter/anthropic/claude-sonnet-4

# Terminal comment preserved
terminal:
  backend: docker
  timeout: 180

mcp_servers:
  user_custom:
    command: uvx
    args: [mcp-server-time]
EOF

if env -i HOME="$T_HOME" PATH="/usr/bin:/bin" \
    bash "$SETUP_SCRIPT" --install-dir "$T_BIN" --config-dir "$T_CFG" --hermes-home "$T_HH" --install-service >"$TMP/inst1.log" 2>&1 \
  && [ -f "$T_CFG/harnesses.d/30-plugin-harness-hermes.yaml" ] \
  && [ -f "$T_CFG/policy.d/30-plugin-harness-hermes.yaml" ] \
  && [ -f "$T_CFG/tools.d/30-plugin-harness-hermes.yaml" ] \
  && [ -x "$T_BIN/gshell-wrap-hermes" ] \
  && [ -L "$T_BIN/ghermes" ] \
  && [ -x "$T_BIN/gshell-wrap-hermes-agent" ] \
  && [ -L "$T_BIN/ghermes-agent" ] \
  && [ -x "$T_BIN/hermes" ] \
  && [ -x "$T_BIN/hermes-agent" ] \
  && [ -f "$T_BIN/hermes.pre-gshell" ] \
  && [ -f "$T_BIN/hermes-agent.pre-gshell" ] \
  && grep -qF '# ORIGINAL_HERMES_LAUNCHER' "$T_BIN/hermes.pre-gshell" \
  && grep -qF '# ORIGINAL_HERMES_AGENT_LAUNCHER' "$T_BIN/hermes-agent.pre-gshell"; then
  pass
else
  cat "$TMP/inst1.log" >&2
  fail "full setup-hermes.sh install failed"
fi

# 4. `gshell harness list --json` reports hermes with yaml_mcp_servers and .hermes/config.yaml.
if env -i HOME="$T_HOME" PATH="/usr/bin:/bin" GSHELL_CONFIG_DIR="$T_CFG" \
    "$GSHELL_TEST_BIN" harness list --json >"$TMP/hlist.json" 2>&1 \
  && python3 - "$TMP/hlist.json" <<'PY'
import json, sys
rows = json.load(open(sys.argv[1]))
h = next(r for r in rows if r["name"] == "hermes")
assert h["builtin"] is False, h
assert h["dot_dir"] == ".hermes", h
assert h["mcp_format"] == "yaml_mcp_servers", h
assert h["mcp_config"] == ".hermes/config.yaml", h
PY
then
  pass
else
  cat "$TMP/hlist.json" >&2
  fail "gshell harness list missing expected hermes metadata"
fi

# 5. config.yaml backup created, terminal.backend updated docker -> local, comments/custom MCP preserved, safe-fetch synced.
if ls "$T_HH"/config.yaml.pre-gshell.*.bak >/dev/null 2>&1 \
  && [ -d "$T_HH/workspace" ] \
  && [ -d "$T_HH/sessions" ] \
  && [ -d "$T_HH/memories" ] \
  && [ -d "$T_HH/skills" ] \
  && [ -d "$T_HH/cron" ] \
  && [ -d "$T_HH/sandbox-state/uv" ] \
  && [ -d "$T_HH/sandbox-state/pip" ] \
  && [ -d "$T_HH/sandbox-state/npm" ] \
  && python3 - "$T_HH/config.yaml" <<'PY'
import sys, yaml
txt = open(sys.argv[1], encoding="utf-8").read()
assert "# Top comment preserved" in txt, txt
assert "# Terminal comment preserved" in txt, txt
doc = yaml.safe_load(txt)
assert doc["model"]["default"] == "openrouter/anthropic/claude-sonnet-4", doc
assert doc["terminal"]["backend"] == "local", doc
assert doc["terminal"]["container_persistent"] is True, doc
assert doc["terminal"]["timeout"] == 180, doc
assert doc["mcp_servers"]["user_custom"]["command"] == "uvx", doc
assert doc["mcp_servers"]["penguintech-safe-fetch"]["command"] == "gshell-safe-fetch-mcp", doc
PY
then
  pass
else
  cat "$T_HH/config.yaml" >&2
  fail "config.yaml update or MCP sync failed"
fi

# 6. Second install run is idempotent and preserves original .pre-gshell backups.
if env -i HOME="$T_HOME" PATH="/usr/bin:/bin" \
    bash "$SETUP_SCRIPT" --install-dir "$T_BIN" --config-dir "$T_CFG" --hermes-home "$T_HH" --install-service >"$TMP/inst2.log" 2>&1 \
  && grep -qF '# ORIGINAL_HERMES_LAUNCHER' "$T_BIN/hermes.pre-gshell" \
  && grep -qF '# ORIGINAL_HERMES_AGENT_LAUNCHER' "$T_BIN/hermes-agent.pre-gshell" \
  && [ "$(grep -cF '# >>> gshell-hermes aliases >>>' "$T_HOME/.bashrc")" -eq 1 ]; then
  pass
else
  cat "$TMP/inst2.log" >&2
  fail "second setup-hermes.sh run was not idempotent"
fi

# 7. Invoking `hermes -q hello` on host routes through GSHELL_BIN with expected flags and env.
STUB_GSHELL="$TMP/stub-gshell"
cat > "$STUB_GSHELL" <<'EOF'
#!/usr/bin/env bash
printf 'GSHELL_CALL:%s\n' "$*"
EOF
chmod 0755 "$STUB_GSHELL"

OS_NAME="$(uname -s)"
CALL_OUT="$(env -i HOME="$T_HOME" PATH="/usr/bin:/bin" GSHELL_BIN="$STUB_GSHELL" \
  "$T_BIN/hermes" -q hello)"
if printf '%s\n' "$CALL_OUT" | grep -qF "GSHELL_CALL:run --policy ${T_CFG}/agent-policy.yaml --agent hermes --agent-dot .hermes" \
  && printf '%s\n' "$CALL_OUT" | grep -qF -- '--env HERMES_HOME=/root/.hermes' \
  && printf '%s\n' "$CALL_OUT" | grep -qF -- '--env TERMINAL_ENV=local' \
  && printf '%s\n' "$CALL_OUT" | grep -qF -- '--env UV_CACHE_DIR=/root/.hermes/sandbox-state/uv' \
  && printf '%s\n' "$CALL_OUT" | grep -qF -- '--env PIP_CACHE_DIR=/root/.hermes/sandbox-state/pip' \
  && printf '%s\n' "$CALL_OUT" | grep -qF -- '--env NPM_CONFIG_CACHE=/root/.hermes/sandbox-state/npm' \
  && { [ "$OS_NAME" != "Linux" ] || printf '%s\n' "$CALL_OUT" | grep -qE -- '--persist hermes-default-[0-9a-f]{8}'; } \
  && printf '%s\n' "$CALL_OUT" | grep -qF -- "-- ${REAL_HERMES} -q hello"; then
  pass
else
  printf '%s\n' "$CALL_OUT" >&2
  fail "hermes shim invocation args mismatch"
fi

# 7b. Safe $HOME workdir guard, GSHELL_HERMES_PERSISTENT=0 opt-out, and GSHELL_HERMES_SESSION override.
HOME_OUT="$(cd "$T_HOME" && env -i HOME="$T_HOME" PATH="/usr/bin:/bin" GSHELL_BIN="$STUB_GSHELL" \
  "$T_BIN/hermes" -q fromhome)"
EPHEM_OUT="$(env -i HOME="$T_HOME" PATH="/usr/bin:/bin" GSHELL_BIN="$STUB_GSHELL" GSHELL_HERMES_PERSISTENT=0 \
  "$T_BIN/hermes" -q ephem)"
NAMED_OUT="$(env -i HOME="$T_HOME" PATH="/usr/bin:/bin" GSHELL_BIN="$STUB_GSHELL" GSHELL_HERMES_SESSION=custom-sess \
  "$T_BIN/hermes" -q named)"
T_HH_CANON="$(cd "$T_HH" && pwd -P)"
if printf '%s\n' "$HOME_OUT" | grep -qF -- "--workdir ${T_HH_CANON}/workspace" \
  && ! printf '%s\n' "$EPHEM_OUT" | grep -qF -- '--persist' \
  && printf '%s\n' "$NAMED_OUT" | grep -qF -- '--persist custom-sess'; then
  pass
else
  printf 'HOME_OUT=%s\nEPHEM_OUT=%s\nNAMED_OUT=%s\n' "$HOME_OUT" "$EPHEM_OUT" "$NAMED_OUT" >&2
  fail "hermes safe HOME workdir guard or persist overrides failed"
fi

# 8. Invoking `hermes-agent --foo` passes --run-module run_agent --foo.
HA_OUT="$(env -i HOME="$T_HOME" PATH="/usr/bin:/bin" GSHELL_BIN="$STUB_GSHELL" \
  "$T_BIN/hermes-agent" --foo)"
if printf '%s\n' "$HA_OUT" | grep -qF -- "-- ${REAL_HERMES} --run-module run_agent --foo"; then
  pass
else
  printf '%s\n' "$HA_OUT" >&2
  fail "hermes-agent shim invocation args mismatch"
fi

# 9. Recursion guard: inside sandbox (GSHELL_SANDBOX=1 or GSHELL_SANDBOX_ID set), bypasses GSHELL_BIN.
REC1="$(env -i HOME="$T_HOME" PATH="/usr/bin:/bin" GSHELL_BIN="$STUB_GSHELL" GSHELL_SANDBOX=1 \
  "$T_BIN/hermes" --version)"
REC2="$(env -i HOME="$T_HOME" PATH="/usr/bin:/bin" GSHELL_BIN="$STUB_GSHELL" GSHELL_SANDBOX_ID=sb-1 \
  "$T_BIN/gshell-wrap-hermes" --version)"
REC3="$(env -i HOME="$T_HOME" PATH="/usr/bin:/bin" GSHELL_BIN="$STUB_GSHELL" GSHELL_SANDBOX=1 \
  "$T_BIN/hermes-agent" --bar)"
if [ "$REC1" = "REAL_HERMES:--version" ] \
  && [ "$REC2" = "REAL_HERMES:--version" ] \
  && [ "$REC3" = "REAL_HERMES:--run-module run_agent --bar" ]; then
  pass
else
  printf 'REC1=%s REC2=%s REC3=%s\n' "$REC1" "$REC2" "$REC3" >&2
  fail "recursion guard failed inside sandbox"
fi

# 10. Custom HERMES_HOME maps --agent-dot <custom>:/root/.hermes and mounts $HOME/.hermes/hermes-agent RO.
ALT_HH="$TMP/custom-hermes-home"
mkdir -p "$ALT_HH"
ALT_OUT="$(env -i HOME="$T_HOME" PATH="/usr/bin:/bin" GSHELL_BIN="$STUB_GSHELL" HERMES_HOME="$ALT_HH" \
  "$T_BIN/gshell-wrap-hermes" -q alt)"
ALT_HH_CANON="$(cd "$ALT_HH" && pwd -P)"
HA_CANON="$(cd "$T_HH/hermes-agent" && pwd -P)"
if printf '%s\n' "$ALT_OUT" | grep -qF -- "--agent-dot ${ALT_HH_CANON}:/root/.hermes" \
  && printf '%s\n' "$ALT_OUT" | grep -qF -- "--mount ${HA_CANON}:${HA_CANON}:ro"; then
  pass
else
  printf '%s\n' "$ALT_OUT" >&2
  fail "custom HERMES_HOME mount wiring failed"
fi

# 11. --install-service creates systemd user unit (Linux) or LaunchAgent (macOS) pointing to gshell-wrap-hermes gateway start.
if [ "$OS_NAME" = "Linux" ]; then
  SVC_FILE="$T_HOME/.config/systemd/user/penguintech-hermes-gateway.service"
  if [ -f "$SVC_FILE" ] \
    && grep -qF "ExecStart=${T_BIN}/gshell-wrap-hermes gateway start" "$SVC_FILE" \
    && grep -qF "WorkingDirectory=${T_HH}/workspace" "$SVC_FILE" \
    && grep -qF "Environment=GSHELL_HERMES_SESSION=hermes-gateway" "$SVC_FILE"; then
    pass
  else
    fail "systemd user unit missing or invalid: $SVC_FILE"
  fi
elif [ "$OS_NAME" = "Darwin" ]; then
  SVC_FILE="$T_HOME/Library/LaunchAgents/io.penguintech.hermes-gateway.plist"
  if [ -f "$SVC_FILE" ] \
    && grep -qF "${T_BIN}/gshell-wrap-hermes" "$SVC_FILE" \
    && grep -qF "${T_HH}/workspace" "$SVC_FILE" \
    && grep -qF "hermes-gateway" "$SVC_FILE"; then
    pass
  else
    fail "launchd plist missing or invalid: $SVC_FILE"
  fi
else
  pass
fi

# 11b. End-to-end persistent container lifecycle test (real gshell + real gshelld + fake runsc) on Linux.
if [ "$OS_NAME" = "Linux" ]; then
  GSHELLD_BIN=""
  if [ -x "${REPO_ROOT}/target/debug/gshelld" ]; then
    GSHELLD_BIN="${REPO_ROOT}/target/debug/gshelld"
  elif [ -x "${REPO_ROOT}/target/release/gshelld" ]; then
    GSHELLD_BIN="${REPO_ROOT}/target/release/gshelld"
  fi
  E2E_RUN="$TMP/e2e-run"
  E2E_STATE="$TMP/e2e-state"
  E2E_SOCK="${E2E_RUN}/gshelld.sock"
  E2E_WS="$TMP/e2e-ws"
  E2E_SUB="${E2E_WS}/sub"
  FAKE_RUNSC_DIR="$TMP/fake-runsc"
  FAKE_PIDS_DIR="$TMP/fake-runsc-pids"
  mkdir -p "$E2E_RUN" "$E2E_STATE" "$E2E_SUB" "$FAKE_RUNSC_DIR" "$FAKE_PIDS_DIR"
  chmod 0700 "$E2E_RUN" "$E2E_STATE"
  RUNSC_LOG="$TMP/runsc.log"
  : > "$RUNSC_LOG"

  cat > "${FAKE_RUNSC_DIR}/runsc" <<EOF
#!/usr/bin/env bash
set -euo pipefail
LOG='${RUNSC_LOG}'
PIDS='${FAKE_PIDS_DIR}'
root=""
pidfile=""
cmd=""
sub_args=()
while [ "\$#" -gt 0 ]; do
  case "\$1" in
    --root) root="\$2"; shift 2 ;;
    --root=*) root="\${1#*=}"; shift ;;
    create|start|exec|state|delete)
      cmd="\$1"
      shift
      sub_args=("\$@")
      break
      ;;
    *) shift ;;
  esac
done
printf '%s\n' "\$cmd" >> "\$LOG"
case "\$cmd" in
  create)
    id=""
    i=0
    while [ "\$i" -lt "\${#sub_args[@]}" ]; do
      a="\${sub_args[\$i]}"
      case "\$a" in
        --pid-file) i=\$((i + 1)); pidfile="\${sub_args[\$i]}" ;;
        --bundle) i=\$((i + 1)) ;;
        -*) ;;
        *) id="\$a" ;;
      esac
      i=\$((i + 1))
    done
    sleep 60 >/dev/null 2>&1 &
    spid=\$!
    printf '%s\n' "\$spid" > "\${PIDS}/\${id}.pid"
    if [ -n "\$pidfile" ]; then
      printf '%s\n' "\$spid" > "\$pidfile"
    fi
    exit 0
    ;;
  start)
    id="\${sub_args[0]}"
    [ -f "\${PIDS}/\${id}.pid" ] || exit 1
    exit 0
    ;;
  state)
    id="\${sub_args[0]}"
    if [ -f "\${PIDS}/\${id}.pid" ] && kill -0 "\$(cat "\${PIDS}/\${id}.pid")" 2>/dev/null; then
      printf '{"id":"%s","status":"running"}\n' "\$id"
      exit 0
    fi
    exit 1
    ;;
  exec)
    i=0
    while [ "\$i" -lt "\${#sub_args[@]}" ]; do
      if [ "\${sub_args[\$i]}" = "--process" ]; then
        i=\$((i + 1))
        cp "\${sub_args[\$i]}" "${TMP}/last-exec.json"
        break
      fi
      i=\$((i + 1))
    done
    printf 'EXEC_OK\n'
    exit 0
    ;;
  delete)
    id=""
    for a in "\${sub_args[@]}"; do
      case "\$a" in
        -*) ;;
        *) id="\$a" ;;
      esac
    done
    if [ -n "\$id" ] && [ -f "\${PIDS}/\${id}.pid" ]; then
      kill "\$(cat "\${PIDS}/\${id}.pid")" 2>/dev/null || true
      rm -f "\${PIDS}/\${id}.pid"
    fi
    exit 0
    ;;
esac
exit 1
EOF
  chmod 0755 "${FAKE_RUNSC_DIR}/runsc"

  env -i HOME="$T_HOME" PATH="${FAKE_RUNSC_DIR}:/usr/bin:/bin" \
    XDG_RUNTIME_DIR="$E2E_RUN" GSHELL_STATE_DIR="$E2E_STATE" GSHELL_CONTROL_SOCK="$E2E_SOCK" \
    GSHELL_CONFIG_DIR="$T_CFG" \
    "$GSHELLD_BIN" >"$TMP/gshelld.log" 2>&1 &
  GSHELLD_PID=$!

  ready=0
  for _try in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    if env -i HOME="$T_HOME" PATH="${FAKE_RUNSC_DIR}:/usr/bin:/bin" \
        XDG_RUNTIME_DIR="$E2E_RUN" GSHELL_STATE_DIR="$E2E_STATE" GSHELL_CONTROL_SOCK="$E2E_SOCK" \
        "$GSHELL_TEST_BIN" healthcheck >/dev/null 2>&1; then
      ready=1
      break
    fi
    sleep 0.1
  done

  E2E_SUB_CANON="$(cd "$E2E_SUB" && pwd -P)"
  if [ "$ready" -eq 1 ] \
    && env -i HOME="$T_HOME" PATH="${FAKE_RUNSC_DIR}:/usr/bin:/bin" \
      XDG_RUNTIME_DIR="$E2E_RUN" GSHELL_STATE_DIR="$E2E_STATE" GSHELL_CONTROL_SOCK="$E2E_SOCK" \
      GSHELL_CONFIG_DIR="$T_CFG" \
      "$GSHELL_TEST_BIN" run --policy "$T_CFG/agent-policy.yaml" --rootfs-mode host --workdir "$E2E_WS" --agent hermes --persist hermes-e2e -- echo first >"$TMP/e2e1.out" 2>&1 \
    && env -i HOME="$T_HOME" PATH="${FAKE_RUNSC_DIR}:/usr/bin:/bin" \
      XDG_RUNTIME_DIR="$E2E_RUN" GSHELL_STATE_DIR="$E2E_STATE" GSHELL_CONTROL_SOCK="$E2E_SOCK" \
      GSHELL_CONFIG_DIR="$T_CFG" \
      "$GSHELL_TEST_BIN" session ls --json >"$TMP/sess_ls1.json" 2>&1 \
    && env -i HOME="$T_HOME" PATH="${FAKE_RUNSC_DIR}:/usr/bin:/bin" \
      XDG_RUNTIME_DIR="$E2E_RUN" GSHELL_STATE_DIR="$E2E_STATE" GSHELL_CONTROL_SOCK="$E2E_SOCK" \
      GSHELL_CONFIG_DIR="$T_CFG" \
      "$GSHELL_TEST_BIN" run --policy "$T_CFG/agent-policy.yaml" --rootfs-mode host --workdir "$E2E_SUB" --agent hermes --persist hermes-e2e -- echo second >"$TMP/e2e2.out" 2>&1 \
    && ! env -i HOME="$T_HOME" PATH="${FAKE_RUNSC_DIR}:/usr/bin:/bin" \
      XDG_RUNTIME_DIR="$E2E_RUN" GSHELL_STATE_DIR="$E2E_STATE" GSHELL_CONTROL_SOCK="$E2E_SOCK" \
      GSHELL_CONFIG_DIR="$T_CFG" \
      "$GSHELL_TEST_BIN" run --policy "$T_CFG/agent-policy.yaml" --rootfs-mode host --workdir "$E2E_WS" --agent claude --persist hermes-e2e -- echo wrong >"$TMP/e2e_bad.out" 2>&1 \
    && env -i HOME="$T_HOME" PATH="${FAKE_RUNSC_DIR}:/usr/bin:/bin" \
      XDG_RUNTIME_DIR="$E2E_RUN" GSHELL_STATE_DIR="$E2E_STATE" GSHELL_CONTROL_SOCK="$E2E_SOCK" \
      GSHELL_CONFIG_DIR="$T_CFG" \
      "$GSHELL_TEST_BIN" session stop hermes-e2e >"$TMP/sess_stop.out" 2>&1 \
    && env -i HOME="$T_HOME" PATH="${FAKE_RUNSC_DIR}:/usr/bin:/bin" \
      XDG_RUNTIME_DIR="$E2E_RUN" GSHELL_STATE_DIR="$E2E_STATE" GSHELL_CONTROL_SOCK="$E2E_SOCK" \
      GSHELL_CONFIG_DIR="$T_CFG" \
      "$GSHELL_TEST_BIN" session ls --json >"$TMP/sess_ls2.json" 2>&1 \
    && python3 - "$RUNSC_LOG" "$TMP/sess_ls1.json" "$TMP/sess_ls2.json" "$TMP/last-exec.json" "$E2E_SUB_CANON" <<'PY'
import json, sys
log = [ln.strip() for ln in open(sys.argv[1], encoding="utf-8") if ln.strip()]
ls1 = json.load(open(sys.argv[2], encoding="utf-8"))
ls2 = json.load(open(sys.argv[3], encoding="utf-8"))
last_exec = json.load(open(sys.argv[4], encoding="utf-8"))
assert log.count("create") == 1, log
assert log.count("start") == 1, log
assert log.count("exec") == 2, log
assert log.count("delete") == 1, log
assert len(ls1) == 1 and ls1[0]["session_key"] == "hermes-e2e" and ls1[0]["status"] == "running", ls1
assert ls2 == [], ls2
assert last_exec["cwd"].endswith("/sub"), last_exec["cwd"]
assert not any(e.startswith("GSHELL_HMAC_SECRET=") for e in last_exec["env"]), last_exec["env"]
PY
  then
    pass
  else
    cat "$TMP/gshelld.log" "$TMP/e2e1.out" "$TMP/e2e2.out" "$TMP/sess_ls1.json" "$TMP/sess_stop.out" "$RUNSC_LOG" >&2 2>/dev/null || true
    fail "persistent container lifecycle E2E test failed"
  fi
  kill "$GSHELLD_PID" 2>/dev/null || true
  wait "$GSHELLD_PID" 2>/dev/null || true
  GSHELLD_PID=""
else
  pass
fi

# 12. --uninstall restores original launchers, removes wrappers/aliases/service, and uninstalls plugin.
if env -i HOME="$T_HOME" PATH="/usr/bin:/bin" \
    bash "$SETUP_SCRIPT" --uninstall --install-dir "$T_BIN" --config-dir "$T_CFG" >"$TMP/uninst.log" 2>&1 \
  && grep -qF '# ORIGINAL_HERMES_LAUNCHER' "$T_BIN/hermes" \
  && grep -qF '# ORIGINAL_HERMES_AGENT_LAUNCHER' "$T_BIN/hermes-agent" \
  && [ ! -e "$T_BIN/hermes.pre-gshell" ] \
  && [ ! -e "$T_BIN/hermes-agent.pre-gshell" ] \
  && [ ! -e "$T_BIN/gshell-wrap-hermes" ] \
  && [ ! -e "$T_BIN/ghermes" ] \
  && [ ! -e "$T_BIN/gshell-wrap-hermes-agent" ] \
  && [ ! -e "$T_BIN/ghermes-agent" ] \
  && [ ! -e "$T_CFG/harnesses.d/30-plugin-harness-hermes.yaml" ] \
  && ! grep -qF '# >>> gshell-hermes aliases >>>' "$T_HOME/.bashrc" \
  && { [ "$OS_NAME" != "Linux" ] || [ ! -e "$T_HOME/.config/systemd/user/penguintech-hermes-gateway.service" ]; }; then
  pass
else
  cat "$TMP/uninst.log" >&2
  fail "setup-hermes.sh --uninstall did not cleanly restore original state"
fi

echo "hermes integration tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ] && [ "$PASS" -ge 14 ] || exit 1
