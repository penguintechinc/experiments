#!/usr/bin/env bash
#
# smoke-test.sh — End-to-end smoke verification for gshell, gshelld, and gshell-guest.
# Exercises real binaries, ephemeral OTLP collector, TCP echo backend, policy linting,
# tool verification, dry-run spec generation, UDS JSON-RPC registration, HMAC-signed
# HTTP CONNECT bridging, SSRF/deny enforcement, audit logs, cleanup, and OTLP counts.
# Bash 3.2 compatible.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"

GSHELL_BIN="${GSHELL_BIN:-$ROOT/target/release/gshell}"
GSHELLD_BIN="${GSHELLD_BIN:-$ROOT/target/release/gshelld}"
GSHELL_GUEST_BIN="${GSHELL_GUEST_BIN:-$ROOT/target/release/gshell-guest}"

for bin in "$GSHELL_BIN" "$GSHELLD_BIN" "$GSHELL_GUEST_BIN"; do
  if [ ! -x "$bin" ]; then
    echo "FAIL: required binary not found or not executable: $bin" >&2
    exit 1
  fi
done

TMP="$(mktemp -d)"
chmod 700 "$TMP"
STATE_DIR="$TMP/state"
RUN_DIR="$TMP/run"
mkdir -p "$STATE_DIR" "$RUN_DIR"
chmod 700 "$STATE_DIR" "$RUN_DIR"

CTRL_SOCK="$RUN_DIR/gshelld.sock"
OTLP_PORT_FILE="$TMP/otlp.port"
OTLP_COUNTS_FILE="$TMP/otlp-counts.json"
ECHO_PORT_FILE="$TMP/echo.port"
SMOKE_POLICY="$TMP/smoke-policy.yaml"

OTLP_PID=""
ECHO_PID=""
GSHELLD_PID=""
GUEST_PID=""

stop_bg() {
  local pid="$1"
  if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
    if ! kill "$pid" 2>/dev/null; then
      return 0
    fi
    if ! wait "$pid" 2>/dev/null; then
      return 0
    fi
  fi
}

cleanup() {
  stop_bg "${GUEST_PID:-}"
  stop_bg "${GSHELLD_PID:-}"
  stop_bg "${ECHO_PID:-}"
  stop_bg "${OTLP_PID:-}"
  rm -rf "$TMP"
}
trap cleanup EXIT

export GSHELL_CONTROL_SOCK="$CTRL_SOCK"
export GSHELL_STATE_DIR="$STATE_DIR"
export XDG_RUNTIME_DIR="$RUN_DIR"
export XDG_STATE_HOME="$STATE_DIR"

# 1. Start ephemeral Python OTLP HTTP JSON collector on 127.0.0.1:<ephemeral_port>.
python3 -u - "$OTLP_PORT_FILE" "$OTLP_COUNTS_FILE" >"$TMP/otlp.log" 2>&1 <<'PY' &
import http.server
import json
import os
import signal
import sys
import threading

port_file = sys.argv[1]
counts_file = sys.argv[2]
lock = threading.Lock()
counts = {
    "log_records": 0,
    "metric_datapoints": 0,
    "histogram_metrics": 0,
    "spans": 0,
}

def flush_counts() -> None:
    tmp = counts_file + ".tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(counts, fh)
    os.replace(tmp, counts_file)

flush_counts()

class OtlpHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, fmt: str, *args: object) -> None:
        return

    def do_POST(self) -> None:
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length)
        if self.path == "/__shutdown":
            self.send_response(200)
            self.end_headers()
            threading.Thread(target=self.server.shutdown, daemon=True).start()
            return
        try:
            payload = json.loads(raw.decode("utf-8", errors="replace")) if raw else {}
        except json.JSONDecodeError:
            payload = {}

        with lock:
            if self.path == "/v1/logs":
                for rl in payload.get("resourceLogs", []):
                    for sl in rl.get("scopeLogs", []):
                        counts["log_records"] += len(sl.get("logRecords", []))
            elif self.path == "/v1/metrics":
                for rm in payload.get("resourceMetrics", []):
                    for sm in rm.get("scopeMetrics", []):
                        for m in sm.get("metrics", []):
                            if "sum" in m:
                                counts["metric_datapoints"] += len(m["sum"].get("dataPoints", []))
                            if "gauge" in m:
                                counts["metric_datapoints"] += len(m["gauge"].get("dataPoints", []))
                            if "histogram" in m:
                                hpts = m["histogram"].get("dataPoints", [])
                                counts["metric_datapoints"] += len(hpts)
                                if hpts:
                                    counts["histogram_metrics"] += 1
            elif self.path == "/v1/traces":
                for rs in payload.get("resourceSpans", []):
                    for ss in rs.get("scopeSpans", []):
                        counts["spans"] += len(ss.get("spans", []))
            flush_counts()

        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"{}")

server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), OtlpHandler)
def _handle_sig(_signum: int, _frame: object) -> None:
    threading.Thread(target=server.shutdown, daemon=True).start()

signal.signal(signal.SIGTERM, _handle_sig)
port = server.server_address[1]
with open(port_file + ".tmp", "w", encoding="utf-8") as fh:
    fh.write(str(port))
os.replace(port_file + ".tmp", port_file)
server.serve_forever()
flush_counts()
PY
OTLP_PID="$!"

# 2. Start ephemeral Python TCP echo server on 127.0.0.1:<echo_port>.
python3 -u - "$ECHO_PORT_FILE" >"$TMP/echo.log" 2>&1 <<'PY' &
import os
import signal
import socketserver
import sys
import threading

port_file = sys.argv[1]

class EchoHandler(socketserver.BaseRequestHandler):
    def handle(self) -> None:
        while True:
            data = self.request.recv(4096)
            if not data:
                break
            self.request.sendall(data)

class ThreadedEcho(socketserver.ThreadingMixIn, socketserver.TCPServer):
    allow_reuse_address = True
    daemon_threads = True

srv = ThreadedEcho(("127.0.0.1", 0), EchoHandler)
def _handle_sig(_signum: int, _frame: object) -> None:
    threading.Thread(target=srv.shutdown, daemon=True).start()

signal.signal(signal.SIGTERM, _handle_sig)
port = srv.server_address[1]
with open(port_file + ".tmp", "w", encoding="utf-8") as fh:
    fh.write(str(port))
os.replace(port_file + ".tmp", port_file)
srv.serve_forever()
PY
ECHO_PID="$!"

# Wait for both ephemeral listeners to write their bound ports.
waited=0
while [ ! -s "$OTLP_PORT_FILE" ] || [ ! -s "$ECHO_PORT_FILE" ]; do
  waited=$((waited + 1))
  if [ "$waited" -ge 50 ]; then
    echo "FAIL: timed out waiting for ephemeral OTLP/echo servers" >&2
    exit 1
  fi
  sleep 0.1
done

OTLP_PORT="$(cat "$OTLP_PORT_FILE")"
ECHO_PORT="$(cat "$ECHO_PORT_FILE")"
export OTEL_EXPORTER_OTLP_ENDPOINT="http://127.0.0.1:${OTLP_PORT}"
echo "OTLP collector listening on 127.0.0.1:${OTLP_PORT}; echo server on 127.0.0.1:${ECHO_PORT}"

# 3. Policy lint on gshell and openshell policies.
"$GSHELL_BIN" policy lint "$ROOT/config/gshell/agent-policy.yaml"
"$GSHELL_BIN" policy lint "$ROOT/../openshell/config/openshell/agent-policy.yaml"

# 4. Tools manifest verify + list.
"$GSHELL_BIN" tools verify --manifest "$ROOT/config/gshell/tools.yaml"
"$GSHELL_BIN" tools list --manifest "$ROOT/config/gshell/tools.yaml" >/dev/null

# 5. Dry-run runtime spec verification.
DRY_RUN_JSON="$("$GSHELL_BIN" run --dry-run --policy "$ROOT/config/gshell/agent-policy.yaml" -- /bin/true)"
python3 - "$DRY_RUN_JSON" <<'PY'
import json
import sys

data = json.loads(sys.argv[1])
if sys.platform == "darwin":
    if "sentrydarwin_args" not in data:
        raise SystemExit(f"missing sentrydarwin_args in dry-run JSON: {list(data.keys())}")
else:
    if "runsc_args" not in data:
        raise SystemExit(f"missing runsc_args in dry-run JSON: {list(data.keys())}")
PY
echo "dry-run spec verified"

# 6. Start gshelld on ephemeral control socket & state dir.
GSHELLD_HELP=""
if GSHELLD_HELP="$("$GSHELLD_BIN" --help 2>&1)"; then
  :
fi
GSHELL_HELP=""
if GSHELL_HELP="$("$GSHELL_BIN" --help 2>&1)"; then
  :
fi

GSHELLD_ARGS=""
if printf '%s' "$GSHELLD_HELP" | grep -q -- '--socket'; then
  GSHELLD_ARGS="--socket $CTRL_SOCK"
fi
if printf '%s' "$GSHELLD_HELP" | grep -q -- '--state-dir'; then
  GSHELLD_ARGS="$GSHELLD_ARGS --state-dir $STATE_DIR"
fi

# Word splitting intentional on validated flag string.
# shellcheck disable=SC2086
"$GSHELLD_BIN" $GSHELLD_ARGS >"$TMP/gshelld.log" 2>&1 &
GSHELLD_PID="$!"

HEALTH_ARGS=""
if printf '%s' "$GSHELLD_HELP" | grep -q -- '--socket'; then
  HEALTH_ARGS="--socket $CTRL_SOCK"
fi

healthy=0
for _ in $(seq 1 50); do
  if ! kill -0 "$GSHELLD_PID" 2>/dev/null; then
    echo "FAIL: gshelld exited prematurely" >&2
    cat "$TMP/gshelld.log" >&2
    exit 1
  fi
  # shellcheck disable=SC2086
  if "$GSHELLD_BIN" --healthcheck $HEALTH_ARGS >/dev/null 2>&1; then
    healthy=1
    break
  fi
  sleep 0.1
done
if [ "$healthy" -ne 1 ]; then
  echo "FAIL: gshelld failed healthcheck on $CTRL_SOCK" >&2
  cat "$TMP/gshelld.log" >&2
  exit 1
fi

GSHELL_SOCK_ARGS=""
if printf '%s' "$GSHELL_HELP" | grep -q -- '--socket'; then
  GSHELL_SOCK_ARGS="--socket $CTRL_SOCK"
fi
# shellcheck disable=SC2086
PS_JSON="$("$GSHELL_BIN" $GSHELL_SOCK_ARGS ps --json)"
python3 - "$PS_JSON" <<'PY'
import json
import sys
json.loads(sys.argv[1])
PY

# 7. Write ephemeral smoke policy and register sandbox via JSON-RPC over control UDS.
cat > "$SMOKE_POLICY" <<EOF
version: 1

filesystem_policy:
  include_workdir: true
  read_only:
    - /usr
    - /bin
    - /lib
  read_write:
    - /tmp

landlock:
  compatibility: best_effort

network_policies:
  smoke_allowed:
    name: smoke-allowed
    endpoints:
      - host: "host.gshell.internal"
        port: ${ECHO_PORT}
        allow_private: true
  smoke_restricted:
    name: smoke-restricted
    endpoints:
      - host: "evil-bin.example.com"
        port: 443
    binaries:
      - path: /usr/bin/nonexistent-authorized-tool
EOF

"$GSHELL_BIN" policy lint "$SMOKE_POLICY"

REG_JSON="$(python3 - "$CTRL_SOCK" "$SMOKE_POLICY" "$TMP" <<'PY'
import json
import socket
import sys

sock_path, policy_path, workdir = sys.argv[1], sys.argv[2], sys.argv[3]

req = {
    "type": "register_sandbox",
    "sandbox_id": None,
    "name": "smoke",
    "workdir": workdir,
    "policy_path": policy_path,
    "listen_tcp": None,
    "require_hmac": True,
}
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
    s.settimeout(5.0)
    s.connect(sock_path)
    s.sendall((json.dumps(req) + "\n").encode("utf-8"))
    buf = b""
    while b"\n" not in buf:
        chunk = s.recv(65536)
        if not chunk:
            break
        buf += chunk
if not buf:
    raise SystemExit("empty response from gshelld for register_sandbox")
resp = json.loads(buf.decode("utf-8").splitlines()[0])
if resp.get("type") != "sandbox_registered":
    raise SystemExit(f"unexpected response from gshelld: {resp}")
if not (resp.get("sandbox_id") and resp.get("egress_uds") and resp.get("hmac_secret")):
    raise SystemExit(f"incomplete sandbox_registered payload: {resp}")
print(json.dumps(resp))
PY
)"

SANDBOX_ID="$(python3 -c 'import json, sys; print(json.loads(sys.argv[1])["sandbox_id"])' "$REG_JSON")"
EGRESS_UDS="$(python3 -c 'import json, sys; print(json.loads(sys.argv[1])["egress_uds"])' "$REG_JSON")"
HMAC_SECRET="$(python3 -c 'import json, sys; print(json.loads(sys.argv[1])["hmac_secret"])' "$REG_JSON")"

if [ -z "$SANDBOX_ID" ] || [ -z "$EGRESS_UDS" ] || [ -z "$HMAC_SECRET" ]; then
  echo "FAIL: sandbox registration returned empty fields" >&2
  exit 1
fi
echo "Registered sandbox_id=$SANDBOX_ID"

# 8. Start gshell-guest --bridge-only with GSHELL_HMAC_SECRET in env (never CLI argv).
BRIDGE_PORT="$(python3 -c '
import socket
with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
    s.bind(("127.0.0.1", 0))
    print(s.getsockname()[1])
')"

GUEST_HELP=""
if GUEST_HELP="$("$GSHELL_GUEST_BIN" --help 2>&1)"; then
  :
fi
LISTEN_FLAG="--listen"
if printf '%s' "$GUEST_HELP" | grep -q -- '--listen-addr'; then
  LISTEN_FLAG="--listen-addr"
elif printf '%s' "$GUEST_HELP" | grep -q -- '--bind'; then
  LISTEN_FLAG="--bind"
fi

GSHELL_HMAC_SECRET="$HMAC_SECRET" "$GSHELL_GUEST_BIN" \
  --bridge-only \
  --sandbox-id "$SANDBOX_ID" \
  --upstream-uds "$EGRESS_UDS" \
  "$LISTEN_FLAG" "127.0.0.1:${BRIDGE_PORT}" >"$TMP/guest.log" 2>&1 &
GUEST_PID="$!"

bridge_ready=0
for _ in $(seq 1 50); do
  if ! kill -0 "$GUEST_PID" 2>/dev/null; then
    echo "FAIL: gshell-guest exited prematurely" >&2
    cat "$TMP/guest.log" >&2
    exit 1
  fi
  if python3 -c "
import socket, sys
with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
    s.settimeout(0.2)
    s.connect(('127.0.0.1', int(sys.argv[1])))
" "$BRIDGE_PORT" 2>/dev/null; then
    bridge_ready=1
    break
  fi
  sleep 0.1
done
if [ "$bridge_ready" -ne 1 ]; then
  echo "FAIL: gshell-guest bridge did not become ready on 127.0.0.1:${BRIDGE_PORT}" >&2
  cat "$TMP/guest.log" >&2
  exit 1
fi

# 9. Exercise end-to-end CONNECT tests (allow echo, deny unlisted, block SSRF, 407 invalid HMAC).
python3 - "$BRIDGE_PORT" "$ECHO_PORT" "$EGRESS_UDS" <<'PY'
import socket
import sys

bridge_port = int(sys.argv[1])
echo_port = int(sys.argv[2])
egress_uds = sys.argv[3]

def read_http_head(sock: socket.socket) -> str:
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = sock.recv(4096)
        if not chunk:
            break
        buf += chunk
    return buf.decode("utf-8", errors="replace")

# 1) Allowed host.gshell.internal:<echo_port> through gshell-guest bridge -> 200 + echo round-trip.
with socket.create_connection(("127.0.0.1", bridge_port), timeout=5.0) as s:
    req = f"CONNECT host.gshell.internal:{echo_port} HTTP/1.1\r\nHost: host.gshell.internal:{echo_port}\r\n\r\n"
    s.sendall(req.encode("ascii"))
    head = read_http_head(s)
    status_line = head.splitlines()[0] if head else ""
    if " 200 " not in status_line:
        raise SystemExit(f"expected 200 on allowed CONNECT, got: {head!r}")
    payload = b"hello-gshell-smoke-echo\n"
    s.sendall(payload)
    received = s.recv(len(payload))
    if received != payload:
        raise SystemExit(f"echo mismatch: expected {payload!r}, got {received!r}")
print("PASS: allowed CONNECT host.gshell.internal echo round-trip succeeded")

# 2) Disallowed host evil.example.org:443 through gshell-guest bridge -> 403.
with socket.create_connection(("127.0.0.1", bridge_port), timeout=5.0) as s:
    req = "CONNECT evil.example.org:443 HTTP/1.1\r\nHost: evil.example.org:443\r\n\r\n"
    s.sendall(req.encode("ascii"))
    head = read_http_head(s)
    status_line = head.splitlines()[0] if head else ""
    if " 403 " not in status_line:
        raise SystemExit(f"expected 403 on disallowed CONNECT, got: {head!r}")
print("PASS: disallowed host evil.example.org:403 rejected")

# 3) SSRF metadata IP 169.254.169.254:80 through gshell-guest bridge -> 403.
with socket.create_connection(("127.0.0.1", bridge_port), timeout=5.0) as s:
    req = "CONNECT 169.254.169.254:80 HTTP/1.1\r\nHost: 169.254.169.254:80\r\n\r\n"
    s.sendall(req.encode("ascii"))
    head = read_http_head(s)
    status_line = head.splitlines()[0] if head else ""
    if " 403 " not in status_line:
        raise SystemExit(f"expected 403 on SSRF metadata CONNECT, got: {head!r}")
print("PASS: SSRF metadata IP 169.254.169.254:403 rejected")

# 4) Direct connection to egress_uds with invalid X-GShell-Signature -> 407.
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
    s.settimeout(5.0)
    s.connect(egress_uds)
    req = (
        f"CONNECT host.gshell.internal:{echo_port} HTTP/1.1\r\n"
        f"Host: host.gshell.internal:{echo_port}\r\n"
        "X-GShell-Signature: 0000000000000000deadbeef\r\n\r\n"
    )
    s.sendall(req.encode("ascii"))
    head = read_http_head(s)
    status_line = head.splitlines()[0] if head else ""
    if " 407 " not in status_line:
        raise SystemExit(f"expected 407 on invalid HMAC signature, got: {head!r}")
print("PASS: invalid X-GShell-Signature on egress_uds rejected with 407")
PY

# 10. Check audit logs contain both allowed and denied events.
# shellcheck disable=SC2086
LOGS_JSON="$("$GSHELL_BIN" $GSHELL_SOCK_ARGS logs --sandbox "$SANDBOX_ID" --json)"
python3 - "$LOGS_JSON" <<'PY'
import json
import sys

raw = json.loads(sys.argv[1])
events = raw if isinstance(raw, list) else raw.get("events") or raw.get("logs") or []
if not events:
    raise SystemExit("FAIL: expected audit events from gshell logs, got 0")
allowed = sum(1 for e in events if e.get("allowed") is True or str(e.get("decision", "")).lower() == "allow")
denied = sum(1 for e in events if e.get("allowed") is False or str(e.get("decision", "")).lower() == "deny")
if allowed < 1 or denied < 1:
    raise SystemExit(f"FAIL: expected both allowed and denied audit events, got allowed={allowed}, denied={denied}, events={events}")
print(f"PASS: audit log verified (total_events={len(events)}, allowed={allowed}, denied={denied})")
PY

# 11. Stop guest bridge cleanly before clean/daemon stop, then verify gshell clean.
stop_bg "$GUEST_PID"
GUEST_PID=""

# shellcheck disable=SC2086
CLEAN_JSON="$("$GSHELL_BIN" $GSHELL_SOCK_ARGS clean --all --json)"
python3 - "$CLEAN_JSON" <<'PY'
import json
import sys

res = json.loads(sys.argv[1])
examined = int(res.get("examined", 0))
if examined < 1:
    raise SystemExit(f"FAIL: gshell clean --all examined={examined}, expected >= 1")
print(f"PASS: gshell clean --all verified (examined={examined})")
PY

# 12. Stop gshelld via CLI to flush OTLP telemetry, then verify counts.
# shellcheck disable=SC2086
"$GSHELL_BIN" $GSHELL_SOCK_ARGS daemon stop
if ! wait "$GSHELLD_PID" 2>/dev/null; then
  :
fi
GSHELLD_PID=""

python3 - "$OTLP_PORT" <<'PY'
import sys
import urllib.request

req = urllib.request.Request(f"http://127.0.0.1:{sys.argv[1]}/__shutdown", data=b"", method="POST")
with urllib.request.urlopen(req, timeout=5.0) as resp:
    resp.read()
PY
if ! wait "$OTLP_PID" 2>/dev/null; then
  :
fi
OTLP_PID=""

python3 - "$OTLP_COUNTS_FILE" <<'PY'
import json
import sys

with open(sys.argv[1], "r", encoding="utf-8") as fh:
    counts = json.load(fh)

print(
    "OTLP counts: "
    f"log_records={counts['log_records']}, "
    f"metric_datapoints={counts['metric_datapoints']}, "
    f"histogram_metrics={counts['histogram_metrics']}, "
    f"spans={counts['spans']}"
)

missing = [k for k in ("log_records", "metric_datapoints", "histogram_metrics", "spans") if int(counts.get(k, 0)) < 1]
if missing:
    raise SystemExit(f"FAIL: OTLP telemetry gate failed; zero counts for: {', '.join(missing)}")
PY

echo "Note: Full TLS ClientHello SNI mismatch verification on arbitrary domains is covered in gshell-core unit tests (cargo test -p gshell-core)."
echo "SMOKE TEST PASSED"
