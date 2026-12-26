#!/usr/bin/env bash
#
# smoke-test.sh — End-to-end smoke test and OTel telemetry validation for gwshell.
#
# Exercises:
#   - PortableBundle (Windows npm claude.cmd -> node on DrvFS)
#   - ManagedAgentElf (Windows agy.exe on arm64 host)
#   - WinePe64 across x86 (0x014c), x86_64 (0x8664), and arm64 (0xAA64) PE fixtures
#   - WslNative (WSL2/WSL3 POSIX and \\wsl.localhost\Ubuntu\... paths)
#   - Both WindowsHost (wsl.exe shim) and InsideWsl direct runtime modes
#   - Secret forwarding via stdin (clean argv, env received by child)
#   - Sensitive path denylist (.ssh blocked)
#   - OTLP HTTP sink receiving logs >= 1, metrics >= 1, histograms >= 1, spans >= 1

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${HERE}/.." && pwd)"
export PATH="/usr/bin:/usr/local/bin:/bin:${PATH}"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/gwshell-smoke.XXXXXX")"
SINK_PID=""
cleanup() {
  if [ -n "$SINK_PID" ]; then
    kill "$SINK_PID" 2>/dev/null || true
    wait "$SINK_PID" 2>/dev/null || true
  fi
  rm -rf "$TMP"
}
trap cleanup EXIT

# 1. Build gwshell binary.
(cd "$ROOT" && cargo build -p gwshell)
GWSHELL_BIN="${ROOT}/target/debug/gwshell"
[ -x "$GWSHELL_BIN" ] || { echo "smoke-test: gwshell binary missing" >&2; exit 1; }

# 2. Start local OTLP HTTP JSON test sink.
SINK_LOG="${TMP}/otlp.jsonl"
PORT_FILE="${TMP}/otlp.port"
python3 - "$SINK_LOG" "$PORT_FILE" <<'PY' &
import http.server, json, sys
log_path, port_path = sys.argv[1], sys.argv[2]

class Handler(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length).decode("utf-8")
        with open(log_path, "a", encoding="utf-8") as fh:
            fh.write(json.dumps({"path": self.path, "body": json.loads(body)}) + "\n")
        self.send_response(200)
        self.send_header("Content-Length", "0")
        self.end_headers()
    def log_message(self, format, *args):
        return

srv = http.server.HTTPServer(("127.0.0.1", 0), Handler)
with open(port_path, "w", encoding="utf-8") as fh:
    fh.write(str(srv.server_address[1]))
srv.serve_forever()
PY
SINK_PID=$!

for _ in $(seq 1 50); do
  if [ -s "$PORT_FILE" ]; then break; fi
  sleep 0.1
done
[ -s "$PORT_FILE" ] || { echo "smoke-test: OTLP sink failed to start" >&2; exit 1; }
OTLP_PORT="$(cat "$PORT_FILE")"
export OTEL_EXPORTER_OTLP_ENDPOINT="http://127.0.0.1:${OTLP_PORT}"

# 3. Create simulated Windows C:\ tree with .cmd shim, agy.exe, and x86/x64/arm64 PE binaries.
WIN_ROOT="${TMP}/winroot"
mkdir -p \
  "$WIN_ROOT/c/Users/Alice/AppData/Roaming/npm/node_modules/@anthropic-ai/claude-code" \
  "$WIN_ROOT/c/Users/Alice/.claude" \
  "$WIN_ROOT/c/Users/Alice/.ssh" \
  "$WIN_ROOT/c/Users/Alice/code/proj" \
  "$WIN_ROOT/c/Users/Alice/code/my.app" \
  "$WIN_ROOT/c/Users/Alice/AppData/Local/Programs" \
  "$WIN_ROOT/c/Users/Alice/AppData/Roaming/Orca/chat-scratch/abc123" \
  "$WIN_ROOT/c/Users/Alice/AppData/Roaming/Orca/agy-sessions" \
  "$WIN_ROOT/c/Program Files/ToolX64" \
  "$WIN_ROOT/c/Program Files (x86)/ToolX86" \
  "$WIN_ROOT/c/Program Files/ToolArm64"

cat > "$WIN_ROOT/c/Users/Alice/AppData/Roaming/npm/claude.cmd" <<'EOF'
@ECHO off
"node" "%~dp0\node_modules\@anthropic-ai\claude-code\cli.js" %*
EOF
printf 'console.log("ok");\n' > "$WIN_ROOT/c/Users/Alice/AppData/Roaming/npm/node_modules/@anthropic-ai/claude-code/cli.js"

python3 - "$WIN_ROOT" <<'PY'
import sys
from pathlib import Path

def write_pe(path: Path, machine: int) -> None:
    buf = bytearray(0x88)
    buf[0:2] = b"MZ"
    buf[0x3c:0x40] = (0x80).to_bytes(4, "little")
    buf[0x80:0x84] = b"PE\0\0"
    buf[0x84:0x86] = machine.to_bytes(2, "little")
    path.write_bytes(buf)

root = Path(sys.argv[1])
write_pe(root / "c/Users/Alice/AppData/Local/Programs/agy.exe", 0x8664)
write_pe(root / "c/Program Files/ToolX64/mytool.exe", 0x8664)
write_pe(root / "c/Program Files (x86)/ToolX86/oldtool.exe", 0x014c)
write_pe(root / "c/Program Files/ToolArm64/armtool.exe", 0xaa64)
write_pe(root / "c/root_tool.exe", 0x8664)
PY

# 4. Create fake gshell (inside WSL), fake wsl.exe (WindowsHost requiring --exec), and capture logs.
FAKE_BIN="${TMP}/fakebin"
CAPTURE="${TMP}/capture.log"
PWN_FILE="${TMP}/should-not-exist"
mkdir -p "$FAKE_BIN"
cat > "$FAKE_BIN/gshell" <<EOF
#!/usr/bin/env bash
{
  printf 'GSHELL_ARGV=%s\n' "\$*"
  printf 'GSHELL_SECRET=%s\n' "\${ANTHROPIC_API_KEY:-}"
} >> "$CAPTURE"
EOF
cat > "$FAKE_BIN/runsc" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
cat > "$FAKE_BIN/wsl.exe" <<EOF
#!/usr/bin/env bash
if [ "\${1:-}" = "--list" ] && [ "\${2:-}" = "--verbose" ]; then
  printf '  NAME     STATE    VERSION\n* Ubuntu   Running  2\n  WSL3Box  Stopped  3\n'
  exit 0
fi
printf 'WSL_ARGV=%s\n' "\$*" >> "$CAPTURE"
if [ "\${1:-}" = "--distribution" ]; then
  shift 2
  if [ "\${1:-}" = "--cd" ]; then
    shift 2
  fi
  if [ "\${1:-}" != "--exec" ]; then
    printf 'fake wsl.exe: expected --exec, got %s\n' "\${1:-}" >&2
    exit 99
  fi
  shift
  exec "\$@"
fi
exit 1
EOF
chmod 0755 "$FAKE_BIN/gshell" "$FAKE_BIN/runsc" "$FAKE_BIN/wsl.exe"

export PATH="${FAKE_BIN}:${PATH}"
export USERPROFILE='C:\Users\Alice'
export APPDATA='C:\Users\Alice\AppData\Roaming'
export LOCALAPPDATA='C:\Users\Alice\AppData\Local'
export ProgramFiles='C:\Program Files'
export GWSHELL_WSL_BIN="${FAKE_BIN}/wsl.exe"
export GWSHELL_WSL_ENTRY="${ROOT}/scripts/gwshell-wsl-entry.sh"
export GWSHELL_ALLOW_ENV_SECRETS=1
export ANTHROPIC_API_KEY="sk-smoke-secret-value"

# 5. Exercise all 4 ExecutionKinds + both host runtimes + wrapper args + denylist + experimental-wine gate.
# Note: omits 'claude' after '--' to cover wrapper invocation (gclaude --model opus 'fix $(...)').
"$GWSHELL_BIN" run --host-runtime windows --host-arch x86_64 --win-root "$WIN_ROOT" \
  --workdir 'C:\Users\Alice\code\proj' --agent claude \
  --add-dir 'C:\Users\Alice\AppData\Roaming\Orca\chat-scratch\abc123' \
  --add-dir 'C:\Users\Alice\code\my.app' \
  --add-dir 'C:\Users\Alice\.ssh' \
  --add-dir '/mnt/c/Users/Alice/.ssh' \
  --add-dir 'C:\Users\Alice\AppData' \
  -- --model opus "fix \$(touch ${PWN_FILE})"

"$GWSHELL_BIN" run --host-runtime windows --host-arch arm64 --win-root "$WIN_ROOT" \
  --workdir 'C:\Users\Alice\code\proj' --agent agy -- agy

# PE execution without --experimental-wine must fail loudly.
if "$GWSHELL_BIN" run --host-runtime windows --host-arch x86_64 --win-root "$WIN_ROOT" \
  --workdir 'C:\Users\Alice\code\proj' -- 'C:\Program Files\ToolX64\mytool.exe' >/dev/null 2>&1; then
  echo "smoke-test: expected PE execution without --experimental-wine to fail" >&2
  exit 1
fi

# PE execution at C:\ root must fail loudly even with --experimental-wine.
if "$GWSHELL_BIN" run --host-runtime windows --host-arch x86_64 --win-root "$WIN_ROOT" \
  --experimental-wine --workdir 'C:\Users\Alice\code\proj' -- 'C:\root_tool.exe' >/dev/null 2>&1; then
  printf 'smoke-test: expected C:\\root_tool.exe to be refused\n' >&2
  exit 1
fi

"$GWSHELL_BIN" run --host-runtime windows --host-arch x86_64 --win-root "$WIN_ROOT" \
  --experimental-wine --workdir 'C:\Users\Alice\code\proj' -- 'C:\Program Files\ToolX64\mytool.exe'

"$GWSHELL_BIN" run --host-runtime windows --host-arch x86_64 --win-root "$WIN_ROOT" \
  --experimental-wine --workdir 'C:\Users\Alice\code\proj' -- 'C:\Program Files (x86)\ToolX86\oldtool.exe'

"$GWSHELL_BIN" run --host-runtime windows --host-arch arm64 --win-root "$WIN_ROOT" \
  --experimental-wine --workdir 'C:\Users\Alice\code\proj' -- 'C:\Program Files\ToolX64\mytool.exe'

"$GWSHELL_BIN" run --host-runtime windows --host-arch arm64 --win-root "$WIN_ROOT" \
  --experimental-wine --workdir 'C:\Users\Alice\code\proj' -- 'C:\Program Files\ToolArm64\armtool.exe'

"$GWSHELL_BIN" run --host-runtime wsl --host-arch x86_64 --win-root "$WIN_ROOT" \
  --workdir "$TMP" -- /usr/local/bin/sample-wsl-tool

"$GWSHELL_BIN" doctor --host-runtime windows --host-arch arm64 --json >"${TMP}/doctor.json"
"$GWSHELL_BIN" install-shims --dir "${TMP}/shims" --gwshell-exe 'C:\gwshell\gwshell.exe' --wsl-entry '/home/alice/.local/bin/gwshell-wsl-entry' --distro Ubuntu --harnesses goose --posix >"${TMP}/shims.out"
"$GWSHELL_BIN" plugin --host-runtime windows --host-arch amd64 --dry-run list --available >"${TMP}/plugin_amd64.json"
"$GWSHELL_BIN" plugin --host-runtime windows --host-arch arm64 --dry-run install 'C:\Users\Alice\code\proj' >"${TMP}/plugin_arm64.json"
if "$GWSHELL_BIN" plugin --host-runtime windows --host-arch amd64 --dry-run validate 'C:\Users\Alice\.ssh' >/dev/null 2>&1; then
  echo "smoke-test: expected sensitive Windows plugin path to be rejected" >&2
  exit 1
fi
python3 - "${TMP}/plugin_amd64.json" "${TMP}/plugin_arm64.json" <<'PY'
import json, sys
p1 = json.load(open(sys.argv[1]))
p2 = json.load(open(sys.argv[2]))
assert p1["host_arch"] == "amd64" and "--gshell-subcommand" in p1["args"] and "plugin" in p1["args"], p1
assert p1["win_userprofile_wsl"] == "/mnt/c/Users/Alice", p1
assert p2["host_arch"] == "arm64" and "/mnt/c/Users/Alice/code/proj" in p2["args"], p2
PY
[ -f "${TMP}/shims/gwshell-wrap-goose.cmd" ] && [ -f "${TMP}/shims/ggoose.cmd" ] || { echo "smoke-test: custom harness goose shim missing" >&2; exit 1; }

# 6. Assert secret hygiene, wrapper arg preservation, shell-skipping, denylist enforcement, and multi-arch commands.
[ ! -e "$PWN_FILE" ] || { echo "smoke-test: shell expansion occurred via wsl.exe!" >&2; exit 1; }
grep -qF 'GSHELL_SECRET=sk-smoke-secret-value' "$CAPTURE" || { echo "smoke-test: secret missing in child env" >&2; exit 1; }
! grep -qF 'sk-smoke-secret-value' <(grep '^WSL_ARGV=' "$CAPTURE") || { echo "smoke-test: secret leaked into wsl.exe argv!" >&2; exit 1; }
# shellcheck disable=SC2016
grep -qF -- '--model opus fix $(touch ' "$CAPTURE" || { echo "smoke-test: wrapper dropped leading agent flags/prompt" >&2; exit 1; }
grep -qF '/mnt/c/Users/Alice/code/my.app:/mnt/c/Users/Alice/code/my.app:rw' "$CAPTURE" || { echo "smoke-test: dotted folder my.app widened or missing" >&2; exit 1; }
if grep -qF '/mnt/c/Users/Alice/code:/mnt/c/Users/Alice/code:rw' "$CAPTURE"; then
  echo "smoke-test: dotted folder my.app widened to parent code dir!" >&2
  exit 1
fi
if grep -qF '.ssh:.ssh' "$CAPTURE" || grep -qF '/.ssh:' "$CAPTURE"; then
  echo "smoke-test: .ssh mount was not blocked!" >&2
  exit 1
fi
if grep -qF 'AppData:/mnt/c/Users/Alice/AppData:rw' "$CAPTURE"; then
  echo "smoke-test: bare AppData mount was not blocked!" >&2
  exit 1
fi
grep -qF 'chat-scratch/abc123:/mnt/c/Users/Alice/AppData/Roaming/Orca/chat-scratch/abc123:rw' "$CAPTURE" || { echo "smoke-test: chat-scratch mount missing" >&2; exit 1; }
grep -qF 'box64 wine64 /run/gwshell/winapp/mytool.exe' "$CAPTURE" || { echo "smoke-test: arm64 box64 wine64 launch missing" >&2; exit 1; }
grep -qF 'wine /run/gwshell/winapp/oldtool.exe' "$CAPTURE" || { echo "smoke-test: x86 wine launch missing" >&2; exit 1; }
grep -qF '/usr/local/bin/sample-wsl-tool' "$CAPTURE" || { echo "smoke-test: WSL-native launch missing" >&2; exit 1; }
grep -qF 'GWSHELL_WSL_ENTRY=/home/alice/.local/bin/gwshell-wsl-entry' "${TMP}/shims/gwshell-wrap-claude.cmd" || { echo "smoke-test: shim missing GWSHELL_WSL_ENTRY" >&2; exit 1; }
[ -f "${TMP}/shims/gwshell-wrap-claude.cmd" ] && [ -f "${TMP}/shims/gwshell-wrap-claude" ] || { echo "smoke-test: shims missing" >&2; exit 1; }

# 7. Verify OTLP sink received logs, metrics, histograms, and spans.
python3 - "$SINK_LOG" <<'PY'
import json, sys

logs = 0
metrics = 0
histograms = 0
spans = 0

with open(sys.argv[1], encoding="utf-8") as fh:
    for line in fh:
        rec = json.loads(line)
        path = rec["path"]
        body = rec["body"]
        if path == "/v1/logs":
            for rl in body.get("resourceLogs", []):
                for sl in rl.get("scopeLogs", []):
                    logs += len(sl.get("logRecords", []))
        elif path == "/v1/metrics":
            for rm in body.get("resourceMetrics", []):
                for sm in rm.get("scopeMetrics", []):
                    for m in sm.get("metrics", []):
                        if "histogram" in m:
                            for dp in m["histogram"].get("dataPoints", []):
                                if int(dp.get("count", "0")) > 0:
                                    histograms += 1
                                    metrics += 1
                        elif "sum" in m:
                            metrics += len(m["sum"].get("dataPoints", []))
                        elif "gauge" in m:
                            metrics += len(m["gauge"].get("dataPoints", []))
        elif path == "/v1/traces":
            for rs in body.get("resourceSpans", []):
                for ss in rs.get("scopeSpans", []):
                    spans += len(ss.get("spans", []))

print(f"smoke-test OTLP counts: logs={logs} metrics={metrics} histograms={histograms} spans={spans}")
assert logs >= 1, f"expected logs >= 1, got {logs}"
assert metrics >= 1, f"expected metrics >= 1, got {metrics}"
assert histograms >= 1, f"expected histograms >= 1, got {histograms}"
assert spans >= 1, f"expected spans >= 1, got {spans}"
PY

echo "smoke-test: PASS"
