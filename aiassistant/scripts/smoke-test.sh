#!/usr/bin/env bash
set -euo pipefail

# End-to-end 13-flow smoke test and OTLP HTTP/protobuf verification suite.
# Hermetic: creates a temporary workspace, ephemeral ports/WSS, and an
# isolated Postgres tenant that is always deleted on exit.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

SERVER_PID=""
EDGE_PID=""
OTLP_PID=""
SMOKE_DIR=""
SMOKE_HOME=""
SMOKE_TENANT_ID=""

log() {
  printf '[smoke-test %s] %s\n' "$(date '+%H:%M:%S')" "$*"
}

fail() {
  printf '[smoke-test ERROR] %s\n' "$*" >&2
  exit 1
}

stop_pid() {
  local pid="${1:-}"
  local label="${2:-process}"
  local waited=0
  if [ -z "${pid}" ]; then
    return 0
  fi
  if ! kill -0 "${pid}" 2>/dev/null; then
    return 0
  fi
  kill -TERM "${pid}" 2>/dev/null
  while kill -0 "${pid}" 2>/dev/null; do
    if [ "${waited}" -ge 450 ]; then
      log "sending SIGKILL to ${label} (pid=${pid}) after 45s wait"
      kill -KILL "${pid}" 2>/dev/null
      break
    fi
    sleep 0.1
    waited=$((waited + 1))
  done
  if ! wait "${pid}" 2>/dev/null; then
    local wait_rc=$?
    if [ "${wait_rc}" -ne 143 ] && [ "${wait_rc}" -ne 137 ]; then
      log "${label} (pid=${pid}) exited with status ${wait_rc}"
    fi
  fi
  return 0
}

cleanup() {
  local rc=$?
  set +e
  stop_pid "${EDGE_PID}" "aa-edge"
  stop_pid "${SERVER_PID}" "aa-server"
  stop_pid "${OTLP_PID}" "otlp-collector"

  if [ -n "${SMOKE_TENANT_ID}" ] && [ -n "${AA_MIGRATE_DATABASE_URL:-}" ]; then
    python3 - "${AA_MIGRATE_DATABASE_URL}" "${SMOKE_TENANT_ID}" <<'PYEOF'
import sys
import psycopg2

dsn = sys.argv[1]
tid = int(sys.argv[2])
conn = psycopg2.connect(dsn)
conn.autocommit = True
with conn.cursor() as cur:
    cur.execute("SELECT set_config('app.tenant_id', %s, false)", (str(tid),))
    cur.execute("SELECT set_config('app.can_admin_rules', 'true', false)")
    cur.execute("SELECT id FROM teams WHERE tenant_id = %s", (tid,))
    team_ids = ",".join(str(r[0]) for r in cur.fetchall())
    if team_ids:
        cur.execute("SELECT set_config('app.team_ids', %s, false)", (team_ids,))
    cur.execute("SELECT id FROM users WHERE tenant_id = %s LIMIT 1", (tid,))
    urow = cur.fetchone()
    if urow:
        cur.execute("SELECT set_config('app.user_id', %s, false)", (str(urow[0]),))
    cur.execute("DELETE FROM tenants WHERE id = %s", (tid,))
conn.close()
PYEOF
  fi

  if [ -n "${SMOKE_HOME}" ] && [ -d "${SMOKE_HOME}" ]; then
    rm -rf "${SMOKE_HOME}"
  fi
  if [ -n "${SMOKE_HOME_ORIG:-}" ] && [ -d "${SMOKE_HOME_ORIG}" ]; then
    rm -rf "${SMOKE_HOME_ORIG}"
  fi
  if [ -n "${SMOKE_DIR}" ] && [ -d "${SMOKE_DIR}" ]; then
    if [ "${rc}" -ne 0 ] && [ -f "${SMOKE_DIR}/aa-server.log" ]; then
      printf '=== aa-server.log tail ===\n' >&2
      tail -n 60 "${SMOKE_DIR}/aa-server.log" >&2
      if [ -f "${SMOKE_DIR}/aa-edge.log" ]; then
        printf '=== aa-edge.log tail ===\n' >&2
        tail -n 40 "${SMOKE_DIR}/aa-edge.log" >&2
      fi
    fi
    rm -rf "${SMOKE_DIR}"
  fi
  exit "${rc}"
}
trap cleanup EXIT

for cmd in python3 curl cargo; do
  command -v "${cmd}" >/dev/null 2>&1 || fail "missing required command: ${cmd}"
done

# Load Postgres environment variables if not already present.
DB_ENV_FILE="${AA_DB_ENV_FILE:-${HOME}/.config/agentic-assistant/db.env}"
if [ -f "${DB_ENV_FILE}" ]; then
  set -a
  # shellcheck source=/dev/null
  source "${DB_ENV_FILE}"
  set +a
fi

if [ -z "${DATABASE_URL:-}" ] || [ -z "${AA_MIGRATE_DATABASE_URL:-}" ]; then
  fail "DATABASE_URL and AA_MIGRATE_DATABASE_URL must be set (via env or ${DB_ENV_FILE})"
fi

# Resolve Cargo target directory and newest/explicit binary directory.
CARGO_TARGET_DIR="$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
if [ -n "${AA_SMOKE_BIN_DIR:-}" ]; then
  BIN_DIR="${AA_SMOKE_BIN_DIR}"
elif [ -x "${CARGO_TARGET_DIR}/debug/aia" ]; then
  if [ -x "${CARGO_TARGET_DIR}/release/aia" ] && [ "${CARGO_TARGET_DIR}/release/aia" -nt "${CARGO_TARGET_DIR}/debug/aia" ]; then
    BIN_DIR="${CARGO_TARGET_DIR}/release"
  else
    BIN_DIR="${CARGO_TARGET_DIR}/debug"
  fi
elif [ -x "${CARGO_TARGET_DIR}/release/aia" ]; then
  BIN_DIR="${CARGO_TARGET_DIR}/release"
else
  fail "built binary aia not found under ${CARGO_TARGET_DIR}/{debug,release}"
fi

AA_BIN="${BIN_DIR}/aia"
[ -x "${AA_BIN}" ] || fail "missing executable ${AA_BIN}"

WEBUI_DIR="${AA_WEBUI_DIR:-${REPO_ROOT}/server/webui/dist}"
[ -f "${WEBUI_DIR}/index.html" ] || fail "WebUI bundle missing at ${WEBUI_DIR}/index.html; run 'make webui-build'"

# Verify Postgres (127.0.0.1:5433) and Ollama (127.0.0.1:11434) are reachable.
python3 - "${DATABASE_URL}" <<'PYEOF'
import sys
import psycopg2

conn = psycopg2.connect(sys.argv[1])
with conn.cursor() as cur:
    cur.execute("SELECT 1")
    row = cur.fetchone()
    assert row is not None and row[0] == 1
conn.close()
PYEOF

curl -sf "http://127.0.0.1:11434/api/tags" >/dev/null || fail "Ollama is not reachable on http://127.0.0.1:11434"

SMOKE_DIR="$(mktemp -d /tmp/aa-smoke-$$.XXXXXX)"
SMOKE_HOME="/tmp/aa-smoke-home-$$"
SMOKE_HOME_ORIG="/tmp/aa-smoke-home-orig-$$"
SMOKE_WS="${SMOKE_DIR}/ws"
mkdir -p "${SMOKE_WS}/crates/protocol/src" "${SMOKE_WS}/server/crates" "${SMOKE_WS}/docs" "${SMOKE_HOME}" "${SMOKE_HOME_ORIG}"
cd "${SMOKE_WS}"

cat >"${SMOKE_WS}/crates/protocol/src/lib.rs" <<'EOF'
//! Ephemeral smoke test protocol stub.
pub const SMOKE_MARKER: &str = "ok";
EOF

cat >"${SMOKE_WS}/crates/protocol/src/radar.rs" <<'EOF'
//! Ephemeral cross-pane radar target file.
pub fn radar_target() -> u32 {
    42
}
EOF

cat >"${SMOKE_WS}/server/crates/foo.rs" <<'EOF'
// Intentional rule violation for aia lsp PT-RUST-NO-REST check.
use actix_web::App;

pub fn main() {
    let _ = std::any::type_name::<App>();
}
EOF

cat >"${SMOKE_WS}/README.md" <<'EOF'
# Smoke Workspace
EOF

cat >"${SMOKE_WS}/docs/ARCHITECTURE.md" <<'EOF'
# Smoke Architecture
EOF

# Allocate ephemeral TCP ports.
PORTS_OUT="$(python3 - <<'PYEOF'
import socket

socks = []
ports = []
for _ in range(5):
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.bind(("127.0.0.1", 0))
    ports.append(str(s.getsockname()[1]))
    socks.append(s)
for s in socks:
    s.close()
print(" ".join(ports))
PYEOF
)"
read -r GRPC_PORT HTTP_PORT METRICS_PORT OTLP_PORT EDGE_PORT <<EOF
${PORTS_OUT}
EOF

OTLP_STATS="${SMOKE_DIR}/otlp_stats.json"
OTLP_SCRIPT="${SMOKE_DIR}/otlp_collector.py"
SMOKE_TENANT_SLUG="smoke-$$-$(date +%s)"

cat >"${OTLP_SCRIPT}" <<'PYEOF'
import gzip
import http.server
import json
import os
import signal
import socketserver
import sys
import threading

stats_path = sys.argv[1]
port = int(sys.argv[2])

lock = threading.Lock()
stats = {
    "logs_requests": 0,
    "log_records": 0,
    "metrics_requests": 0,
    "metric_datapoints": 0,
    "histogram_datapoints": 0,
    "histogram_names": [],
    "traces_requests": 0,
    "spans": 0,
}


def decode_varint(buf, pos):
    val = 0
    shift = 0
    while pos < len(buf):
        b = buf[pos]
        pos += 1
        val |= (b & 0x7F) << shift
        if not (b & 0x80):
            return val, pos
        shift += 7
    raise ValueError("truncated varint")


def iter_fields(buf):
    pos = 0
    n = len(buf)
    while pos < n:
        tag, pos = decode_varint(buf, pos)
        field_num = tag >> 3
        wire_type = tag & 0x7
        if wire_type == 0:
            val, pos = decode_varint(buf, pos)
            yield field_num, wire_type, val
        elif wire_type == 1:
            val = buf[pos : pos + 8]
            pos += 8
            yield field_num, wire_type, val
        elif wire_type == 2:
            length, pos = decode_varint(buf, pos)
            val = buf[pos : pos + length]
            pos += length
            yield field_num, wire_type, val
        elif wire_type == 5:
            val = buf[pos : pos + 4]
            pos += 4
            yield field_num, wire_type, val
        else:
            raise ValueError(f"unsupported wire type {wire_type}")


def count_logs(body):
    total = 0
    for f1, w1, v1 in iter_fields(body):
        if f1 == 1 and w1 == 2:
            for f2, w2, v2 in iter_fields(v1):
                if f2 == 2 and w2 == 2:
                    for f3, w3, _ in iter_fields(v2):
                        if f3 == 2 and w3 == 2:
                            total += 1
    return total


def count_traces(body):
    total = 0
    for f1, w1, v1 in iter_fields(body):
        if f1 == 1 and w1 == 2:
            for f2, w2, v2 in iter_fields(v1):
                if f2 == 2 and w2 == 2:
                    for f3, w3, _ in iter_fields(v2):
                        if f3 == 2 and w3 == 2:
                            total += 1
    return total


def count_metrics(body):
    total_pts = 0
    hist_pts = 0
    hist_names = []
    for f1, w1, v1 in iter_fields(body):
        if f1 == 1 and w1 == 2:
            for f2, w2, v2 in iter_fields(v1):
                if f2 == 2 and w2 == 2:
                    for f3, w3, v3 in iter_fields(v2):
                        if f3 == 2 and w3 == 2:
                            m_name = ""
                            for mf, mw, mv in iter_fields(v3):
                                if mf == 1 and mw == 2:
                                    m_name = mv.decode("utf-8", errors="replace")
                                elif mf in (5, 7, 11) and mw == 2:
                                    for df, dw, _ in iter_fields(mv):
                                        if df == 1 and dw == 2:
                                            total_pts += 1
                                elif mf in (9, 10) and mw == 2:
                                    pts = 0
                                    for df, dw, _ in iter_fields(mv):
                                        if df == 1 and dw == 2:
                                            pts += 1
                                    total_pts += pts
                                    hist_pts += pts
                                    if pts > 0 and m_name:
                                        hist_names.append(m_name)
    return total_pts, hist_pts, hist_names


def write_stats():
    tmp = stats_path + ".tmp"
    with lock:
        payload = json.dumps(stats, indent=2)
    with open(tmp, "w", encoding="utf-8") as fh:
        fh.write(payload)
    os.replace(tmp, stats_path)


class OtlpHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        return

    def do_GET(self):
        if self.path == "/healthz":
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b'{"status":"ok"}')
            return
        self.send_response(404)
        self.end_headers()

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length) if length > 0 else b""
        enc = (self.headers.get("Content-Encoding") or "").strip().lower()
        if enc == "gzip":
            body = gzip.decompress(body)

        if self.path not in ("/v1/logs", "/v1/metrics", "/v1/traces"):
            sys.stderr.write(f"OTLP unexpected POST path={self.path} len={len(body)}\n")
            sys.stderr.flush()
        try:
            if self.path == "/v1/logs":
                n = count_logs(body)
                with lock:
                    stats["logs_requests"] += 1
                    stats["log_records"] += n
            elif self.path == "/v1/metrics":
                pts, hpts, hnames = count_metrics(body)
                with lock:
                    stats["metrics_requests"] += 1
                    stats["metric_datapoints"] += pts
                    stats["histogram_datapoints"] += hpts
                    for name in hnames:
                        if name not in stats["histogram_names"]:
                            stats["histogram_names"].append(name)
            elif self.path == "/v1/traces":
                n = count_traces(body)
                with lock:
                    stats["traces_requests"] += 1
                    stats["spans"] += n
            else:
                self.send_response(404)
                self.end_headers()
                return
        except Exception as exc:
            self.send_response(400)
            self.end_headers()
            self.wfile.write(str(exc).encode("utf-8"))
            return

        write_stats()
        self.send_response(200)
        self.send_header("Content-Type", "application/x-protobuf")
        self.end_headers()
        self.wfile.write(b"")


class ThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


write_stats()
server = ThreadingHTTPServer(("127.0.0.1", port), OtlpHandler)


def handle_sigterm(_signum, _frame):
    write_stats()
    threading.Thread(target=server.shutdown, daemon=True).start()


signal.signal(signal.SIGTERM, handle_sigterm)
signal.signal(signal.SIGINT, handle_sigterm)
server.serve_forever()
write_stats()
PYEOF

log "Starting OTLP HTTP/protobuf collector on 127.0.0.1:${OTLP_PORT} (bin_dir=${BIN_DIR})"
python3 "${OTLP_SCRIPT}" "${OTLP_STATS}" "${OTLP_PORT}" >"${SMOKE_DIR}/otlp.log" 2>&1 &
OTLP_PID=$!

# Collector must start cleanly or fail loudly.
otlp_ready=0
for _ in $(seq 1 50); do
  if curl -sf "http://127.0.0.1:${OTLP_PORT}/healthz" >/dev/null 2>&1; then
    otlp_ready=1
    break
  fi
  sleep 0.1
done
[ "${otlp_ready}" -eq 1 ] || fail "OTLP collector failed to start on 127.0.0.1:${OTLP_PORT}"

# Seed isolated ephemeral tenant + team + local user + baseline rules/doc_watches.
SMOKE_TENANT_ID="$(python3 - "${AA_MIGRATE_DATABASE_URL}" "${SMOKE_TENANT_SLUG}" <<'PYEOF'
import sys
import uuid
import psycopg2

dsn = sys.argv[1]
slug = sys.argv[2]

conn = psycopg2.connect(dsn)
conn.autocommit = False
with conn.cursor() as cur:
    cur.execute("SELECT set_config('app.auth_tenant_slug', 'default', true)")
    cur.execute("SELECT id FROM tenants WHERE slug = 'default'")
    default_row = cur.fetchone()
    if default_row is None:
        raise RuntimeError("default tenant missing; run ./scripts/migrate.sh up first")
    default_tid = int(default_row[0])

    cur.execute("SELECT set_config('app.tenant_id', %s, true)", (str(default_tid),))
    cur.execute("SELECT set_config('app.can_admin_rules', 'true', true)")
    cur.execute(
        """
        SELECT workspace_id, scope_code, domain_code, severity_code, status_code,
               code, title, description, pattern_glob, match_expression, blocking, tags
        FROM arch_rules
        WHERE tenant_id = %s AND workspace_id = '' AND status_code = 1
        """,
        (default_tid,),
    )
    baseline_rules = cur.fetchall()

    cur.execute(
        """
        SELECT workspace_path, title, doc_path, watched_code_globs,
               expected_section, severity_code, status_code
        FROM doc_watches
        WHERE tenant_id = %s AND workspace_path = '' AND status_code = 1
        """,
        (default_tid,),
    )
    baseline_watches = cur.fetchall()

    smoke_pub = str(uuid.uuid4())
    cur.execute("SELECT set_config('app.auth_tenant_public_id', %s, true)", (smoke_pub,))
    cur.execute("SELECT set_config('app.auth_tenant_slug', %s, true)", (slug,))
    cur.execute(
        "INSERT INTO tenants (public_id, slug, status) VALUES (%s::uuid, %s, 1) RETURNING id",
        (smoke_pub, slug),
    )
    smoke_tid = int(cur.fetchone()[0])
    cur.execute("SELECT set_config('app.tenant_id', %s, true)", (str(smoke_tid),))
    cur.execute("SELECT set_config('app.can_admin_rules', 'true', true)")

    cur.execute(
        "INSERT INTO teams (public_id, tenant_id, name, status) VALUES (%s::uuid, %s, 'default', 1) RETURNING id",
        (str(uuid.uuid4()), smoke_tid),
    )
    team_id = int(cur.fetchone()[0])
    cur.execute("SELECT set_config('app.team_ids', %s, true)", (str(team_id),))
    cur.execute(
        "INSERT INTO users (public_id, tenant_id, external_sub, email, display_name) VALUES (%s::uuid, %s, 'local', NULL, 'Smoke User') RETURNING id",
        (str(uuid.uuid4()), smoke_tid),
    )
    user_id = int(cur.fetchone()[0])
    cur.execute("SELECT set_config('app.user_id', %s, true)", (str(user_id),))

    for row in baseline_rules:
        cur.execute(
            """
            INSERT INTO arch_rules (
                public_id, tenant_id, workspace_id, scope_code, domain_code,
                severity_code, status_code, code, title, description,
                pattern_glob, match_expression, blocking, tags
            ) VALUES (
                %s::uuid, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s
            )
            """,
            (str(uuid.uuid4()), smoke_tid, *row),
        )

    for row in baseline_watches:
        cur.execute(
            """
            INSERT INTO doc_watches (
                public_id, tenant_id, workspace_path, title, doc_path,
                watched_code_globs, expected_section, severity_code, status_code
            ) VALUES (
                %s::uuid, %s, %s, %s, %s, %s, %s, %s, %s
            )
            """,
            (str(uuid.uuid4()), smoke_tid, *row),
        )

conn.commit()
conn.close()
print(smoke_tid)
PYEOF
)"
log "Created ephemeral smoke tenant slug=${SMOKE_TENANT_SLUG} (id=${SMOKE_TENANT_ID})"

# Common environment for isolated aa-server, aia edge, and aia CLI calls.
export AA_DB_ENV_FILE="${DB_ENV_FILE}"
export AA_GRPC_ADDR="127.0.0.1:${GRPC_PORT}"
export AA_HTTP_ADDR="127.0.0.1:${HTTP_PORT}"
export AA_SERVER_GRPC_BIND_ADDR="127.0.0.1:${GRPC_PORT}"
export AA_SERVER_HTTP_BIND_ADDR="127.0.0.1:${HTTP_PORT}"
export AA_SERVER_UNIX_SOCKET_PATH="${SMOKE_DIR}/aa-server.sock"
export AA_METRICS_PORT="${METRICS_PORT}"
export AA_WEBUI_DIR="${WEBUI_DIR}"
export AA_AUTH_DEFAULT_TENANT_SLUG="${SMOKE_TENANT_SLUG}"
export AA_WRAPPER_SERVER_ENDPOINT="http://127.0.0.1:${GRPC_PORT}"
export XDG_STATE_HOME="${SMOKE_DIR}/state"
export AA_EDGE_ADDR="127.0.0.1:${EDGE_PORT}"
export AA_EDGE_URL="wss://127.0.0.1:${EDGE_PORT}/v1/ws"
export AA_EDGE_TLS_CA="${SMOKE_DIR}/state/agentic-assistant/tls/edge-ca.pem"
export AA_NO_KEYRING="1"
export AA_EDGE_JWT_NO_KEYRING="1"
EDGE_JWT=""
export AA_WRAPPER_UNIX_SOCKET_PATH="${SMOKE_DIR}/aa-server.sock"
export AA_EDGE_SPOOL_PATH="${SMOKE_DIR}/spool.jsonl"
export AA_WORKSPACE_ROOT="${SMOKE_WS}"
export AA_WRAPPER_REQUEST_TIMEOUT_MS="30000"
export AA_LLM_TIMEOUT_MS="2500"
export OTEL_EXPORTER_OTLP_PROTOCOL="http/protobuf"
export OTEL_EXPORTER_OTLP_ENDPOINT="http://127.0.0.1:${OTLP_PORT}"

start_aa_server() {
  local log_path="${1}"
  "${AA_BIN}" server serve \
    --no-edge \
    --grpc-bind "127.0.0.1:${GRPC_PORT}" \
    --http-bind "127.0.0.1:${HTTP_PORT}" \
    --unix-socket "${SMOKE_DIR}/aa-server.sock" \
    >"${log_path}" 2>&1 &
  SERVER_PID=$!

  local ok=0
  for _ in $(seq 1 100); do
    if ! kill -0 "${SERVER_PID}" 2>/dev/null; then
      fail "aa-server exited prematurely during startup; see ${log_path}"
    fi
    if curl -sf "http://127.0.0.1:${HTTP_PORT}/api/v1/health" >/dev/null 2>&1; then
      ok=1
      break
    fi
    sleep 0.1
  done
  [ "${ok}" -eq 1 ] || fail "aa-server failed health check on http://127.0.0.1:${HTTP_PORT}/api/v1/health"
}

start_aa_edge() {
  local log_path="${SMOKE_DIR}/aa-edge.log"
  "${AA_BIN}" --workspace-root "${SMOKE_WS}" edge \
    --bind "127.0.0.1:${EDGE_PORT}" \
    --spool "${AA_EDGE_SPOOL_PATH}" \
    >"${log_path}" 2>&1 &
  EDGE_PID=$!

  local ok=0
  local unauth_code=""
  for _ in $(seq 1 80); do
    if ! kill -0 "${EDGE_PID}" 2>/dev/null; then
      fail "aia edge exited prematurely; see ${log_path}"
    fi
    if [ -f "${AA_EDGE_TLS_CA}" ]; then
      unauth_code="$(curl -s -o /dev/null -w '%{http_code}' --cacert "${AA_EDGE_TLS_CA}" "https://127.0.0.1:${EDGE_PORT}/v1/health" 2>/dev/null || true)"
      if [ "${unauth_code}" = "401" ]; then
        ok=1
        break
      fi
    fi
    sleep 0.1
  done
  [ "${ok}" -eq 1 ] || fail "aia edge failed HTTPS/401 check on https://127.0.0.1:${EDGE_PORT}/v1/health (status=${unauth_code})"

  EDGE_JWT=""
  for _ in $(seq 1 20); do
    EDGE_JWT="$("${AA_BIN}" auth edge-token --raw 2>/dev/null || true)"
    if [ -n "${EDGE_JWT}" ]; then
      break
    fi
    sleep 0.1
  done
  [ -n "${EDGE_JWT}" ] || fail "aia auth edge-token --raw did not yield a session JWT"
  curl -sf --cacert "${AA_EDGE_TLS_CA}" -H "Authorization: Bearer ${EDGE_JWT}" "https://127.0.0.1:${EDGE_PORT}/v1/health" >/dev/null \
    || fail "aia edge failed authenticated HTTPS health check on https://127.0.0.1:${EDGE_PORT}/v1/health"
}

start_aa_server "${SMOKE_DIR}/aa-server.log"
start_aa_edge

# Wait briefly for aia edge initial L1 snapshot sync from aa-server.
edge_synced=0
for _ in $(seq 1 60); do
  if curl -sf --cacert "${AA_EDGE_TLS_CA}" -H "Authorization: Bearer ${EDGE_JWT}" "https://127.0.0.1:${EDGE_PORT}/v1/health" | python3 -c 'import json,sys; d=json.load(sys.stdin); sys.exit(0 if d.get("server_connected") and d.get("generation",0) >= 1 else 1)'; then
    edge_synced=1
    break
  fi
  sleep 0.1
done
[ "${edge_synced}" -eq 1 ] || fail "aia edge failed to sync initial L1 snapshot from aa-server"

log "Infrastructure ready (grpc=${GRPC_PORT}, http=${HTTP_PORT}, edge=${EDGE_PORT}, metrics=${METRICS_PORT}, otlp=${OTLP_PORT})"

# ---------------------------------------------------------------------------
# Flow 1: Auto-Kanban from Hooks Alone
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
printf '{"session_id":"ses-flow1","cwd":"%s","hook_event_name":"SessionStart"}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow1" ORCA_PANE_KEY="pane-flow1" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude SessionStart >/dev/null

printf '{"session_id":"ses-flow1","cwd":"%s","hook_event_name":"UserPromptSubmit","prompt":"Implement smoke test protocol in crates/protocol/src/lib.rs"}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow1" ORCA_PANE_KEY="pane-flow1" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude UserPromptSubmit >/dev/null

printf '{"session_id":"ses-flow1","cwd":"%s","hook_event_name":"PostToolUse","tool_name":"Edit","tool_input":{"file_path":"crates/protocol/src/lib.rs"},"changed_paths":["crates/protocol/src/lib.rs"]}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow1" ORCA_PANE_KEY="pane-flow1" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude PostToolUse >/dev/null

boards_json="$(curl -sf "http://127.0.0.1:${HTTP_PORT}/api/v1/boards")"
tasks_json="$(curl -sf "http://127.0.0.1:${HTTP_PORT}/api/v1/tasks")"
python3 - "${boards_json}" "${tasks_json}" <<'PYEOF'
import json, sys

boards = json.loads(sys.argv[1]).get("boards", [])
tasks = json.loads(sys.argv[2]).get("tasks", [])
assert len(boards) >= 1, f"expected >=1 auto-created board, got {boards}"
matching = [
    t for t in tasks
    if t.get("status") == "in_progress"
    and t.get("assigned_to") == "claude"
    and "crates/protocol/src/lib.rs" in t.get("touched_paths", [])
]
assert matching, f"missing expected in_progress claude task in {tasks}"
print(f"Flow 1 verified: boards={len(boards)} matching_tasks={len(matching)}")
PYEOF

# Also verify Stop transitions an active turn task to Done with done_retention_secs=300 and expires_in_secs > 0.
# Flow 1 touched a watched file above, so the 1st Stop emits the one-shot doc-watch nag and the 2nd Stop (stop_hook_active=true) completes the turn.
printf '{"session_id":"ses-flow1-done","cwd":"%s","hook_event_name":"UserPromptSubmit","prompt":"Complete flow1 done retention verification"}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow1-done" ORCA_PANE_KEY="pane-flow1-done" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude UserPromptSubmit >/dev/null

printf '{"session_id":"ses-flow1-done","cwd":"%s","hook_event_name":"Stop","stop_hook_active":false}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow1-done" ORCA_PANE_KEY="pane-flow1-done" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude Stop >/dev/null

printf '{"session_id":"ses-flow1-done","cwd":"%s","hook_event_name":"Stop","stop_hook_active":true}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow1-done" ORCA_PANE_KEY="pane-flow1-done" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude Stop >/dev/null

tasks_after_stop="$(curl -sf "http://127.0.0.1:${HTTP_PORT}/api/v1/tasks")"
python3 - "${tasks_after_stop}" <<'PYEOF'
import json, sys

payload = json.loads(sys.argv[1])
assert payload.get("done_retention_secs") == 300, f"expected done_retention_secs=300, got {payload.get('done_retention_secs')}"
tasks = payload.get("tasks", [])
done_tasks = [
    t for t in tasks
    if t.get("status") == "done"
    and "Complete flow1 done retention verification" in t.get("title", "")
]
assert done_tasks, f"missing Stop -> done task in {tasks}"
expires = done_tasks[0].get("expires_in_secs")
assert isinstance(expires, (int, float)) and expires > 0, f"expected expires_in_secs > 0 on done task, got {done_tasks[0]}"
print(f"Flow 1 Done-retention verified: done_retention_secs=300 expires_in_secs={expires}")
PYEOF
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 1 PASS ($((t1_ms - t0_ms))ms)"

# ---------------------------------------------------------------------------
# Flow 2: Orca Cross-Pane Radar
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
printf '{"session_id":"ses-flow2-p1","cwd":"%s","hook_event_name":"PostToolUse","tool_name":"Edit","tool_input":{"file_path":"crates/protocol/src/radar.rs"},"changed_paths":["crates/protocol/src/radar.rs"]}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow2-p1" ORCA_PANE_KEY="pane-1" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude PostToolUse >/dev/null

radar_out="$(printf '{"session_id":"ses-flow2-p2","cwd":"%s","hook_event_name":"PreToolUse","tool_name":"Edit","tool_input":{"file_path":"crates/protocol/src/radar.rs"},"changed_paths":["crates/protocol/src/radar.rs"]}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow2-p2" ORCA_PANE_KEY="pane-2" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook codex PreToolUse)"

python3 - "${radar_out}" <<'PYEOF'
import json, sys

data = json.loads(sys.argv[1])
ctx = data.get("hookSpecificOutput", {}).get("additionalContext", "")
assert "Collision on" in ctx or "pane-1" in ctx, f"expected cross-pane warning for pane-1 in {data}"
print("Flow 2 verified: cross-pane collision/radar surfaced to pane-2")
PYEOF
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 2 PASS ($((t1_ms - t0_ms))ms)"

# ---------------------------------------------------------------------------
# Flow 3: Delta-Only Recall & PreCompact Rescue
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
"${AA_BIN}" --workspace-root "${SMOKE_WS}" pref smoke_delta_tls "Always enforce Flow3RustlsPreference with aws-lc-rs and webpki-roots" --scope workspace --json >/dev/null

turn1_out="$(printf '{"session_id":"ses-flow3","cwd":"%s","hook_event_name":"UserPromptSubmit","prompt":"Apply Flow3RustlsPreference aws-lc-rs network policy"}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow3" ORCA_PANE_KEY="pane-flow3" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude UserPromptSubmit)"

turn2_out="$(printf '{"session_id":"ses-flow3","cwd":"%s","hook_event_name":"UserPromptSubmit","prompt":"Apply Flow3RustlsPreference aws-lc-rs network policy"}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow3" ORCA_PANE_KEY="pane-flow3" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude UserPromptSubmit)"

precompact_out="$(printf '{"session_id":"ses-flow3","cwd":"%s","hook_event_name":"PreCompact"}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow3" ORCA_PANE_KEY="pane-flow3" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude PreCompact)"

turn3_out="$(printf '{"session_id":"ses-flow3","cwd":"%s","hook_event_name":"UserPromptSubmit","prompt":"Apply Flow3RustlsPreference aws-lc-rs network policy"}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow3" ORCA_PANE_KEY="pane-flow3" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude UserPromptSubmit)"

python3 - "${turn1_out}" "${turn2_out}" "${precompact_out}" "${turn3_out}" <<'PYEOF'
import json, sys

t1 = json.loads(sys.argv[1])
t2 = json.loads(sys.argv[2])
pc = json.loads(sys.argv[3])
t3 = json.loads(sys.argv[4])

c1 = t1.get("hookSpecificOutput", {}).get("additionalContext", "")
c2 = t2.get("hookSpecificOutput", {}).get("additionalContext", "")
cpc = pc.get("hookSpecificOutput", {}).get("additionalContext", "")
c3 = t3.get("hookSpecificOutput", {}).get("additionalContext", "")

assert "Flow3RustlsPreference" in c1, f"Turn 1 missing injected preference: {t1}"
assert "Flow3RustlsPreference" not in c2, f"Turn 2 should omit already-injected preference: {t2}"
assert "<state_anchor" in cpc, f"PreCompact missing <state_anchor>: {pc}"
assert "Flow3RustlsPreference" in c3, f"Turn 3 post-PreCompact failed to re-hydrate: {t3}"
print("Flow 3 verified: delta omit on turn 2 + <state_anchor> on PreCompact + rehydrate on turn 3")
PYEOF
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 3 PASS ($((t1_ms - t0_ms))ms)"

# ---------------------------------------------------------------------------
# Flow 4: Cross-Harness Package Handoff
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
AA_SESSION_ID="ses-flow4-src" ORCA_PANE_KEY="pane-flow4-src" "${AA_BIN}" --workspace-root "${SMOKE_WS}" \
  handoff --to codex --title "Verify RLS" --summary "Verify PostgreSQL row-level security isolation across all queries" --json >/dev/null

handoff_out="$(printf '{"session_id":"ses-flow4-codex","cwd":"%s","hook_event_name":"UserPromptSubmit","prompt":"Pick up pending Verify RLS handoff task"}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow4-codex" ORCA_PANE_KEY="pane-flow4-codex" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook codex UserPromptSubmit)"

python3 - "${handoff_out}" <<'PYEOF'
import json, sys

data = json.loads(sys.argv[1])
ctx = data.get("hookSpecificOutput", {}).get("additionalContext", "")
assert "Verify RLS" in ctx, f"Codex UserPromptSubmit missing inbound handoff 'Verify RLS': {data}"
print("Flow 4 verified: cross-harness handoff injected into Codex UserPromptSubmit")
PYEOF
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 4 PASS ($((t1_ms - t0_ms))ms)"

# ---------------------------------------------------------------------------
# Flow 5: Antigravity Strict protojson & Notification-Safe aia mcp
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
for agy_ev in PreInvocation PreToolUse PostInvocation Stop; do
  agy_payload='{"conversation_id":"ses-flow5-agy","cwd":"'"${SMOKE_WS}"'","prompt":"smoke antigravity"}'
  if [ "${agy_ev}" = "PreToolUse" ]; then
    agy_payload='{"conversation_id":"ses-flow5-agy","cwd":"'"${SMOKE_WS}"'","tool_name":"Edit","file_path":"crates/protocol/src/lib.rs"}'
  elif [ "${agy_ev}" = "Stop" ]; then
    agy_payload='{"conversation_id":"ses-flow5-agy","cwd":"'"${SMOKE_WS}"'","stop_hook_active":true}'
  fi
  agy_out="$(printf '%s\n' "${agy_payload}" \
    | AA_SESSION_ID="ses-flow5-agy" ORCA_PANE_KEY="pane-flow5-agy" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook antigravity "${agy_ev}")"
  python3 - "${agy_ev}" "${agy_out}" <<'PYEOF'
import json, sys

ev, raw = sys.argv[1], sys.argv[2].strip()
assert raw, f"Antigravity {ev} produced empty stdout"
parsed = json.loads(raw)
if ev == "PreToolUse":
    assert parsed == {"decision": "allow"}, f"Antigravity PreToolUse must emit decision=allow, got {parsed}"
PYEOF
done

python3 - "${AA_BIN}" "${SMOKE_WS}" <<'PYEOF'
import json
import subprocess
import sys

aa_bin, ws = sys.argv[1], sys.argv[2]
requests = [
    {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}},
    {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1, "reason": "smoke"}},
    {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "search_memories", "arguments": {"query": "Flow3RustlsPreference", "limit": 5}}},
]
stdin_data = "\n".join(json.dumps(r) for r in requests) + "\n"
proc = subprocess.run(
    [aa_bin, "--workspace-root", ws, "mcp"],
    input=stdin_data,
    capture_output=True,
    text=True,
    timeout=20,
    check=True,
)
lines = [ln for ln in proc.stdout.splitlines() if ln.strip()]
assert len(lines) == 2, f"expected 2 MCP responses (notification must produce 0 lines), got {len(lines)}: {lines}"
msgs = [json.loads(ln) for ln in lines]
for m in msgs:
    assert m.get("id") is not None, f"notification emitted forbidden id:null response: {m}"
r2 = next(m for m in msgs if m.get("id") == 2)
res = r2.get("result", {})
assert not res.get("isError", True), f"search_memories returned error: {r2}"
content_text = res["content"][0]["text"]
assert "Flow3RustlsPreference" in content_text, f"search_memories missed Flow3RustlsPreference: {content_text}"
print("Flow 5 verified: Antigravity strict protojson + notification-safe aia mcp")
PYEOF
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 5 PASS ($((t1_ms - t0_ms))ms)"

# ---------------------------------------------------------------------------
# Flow 6: Once-Per-Turn Stop Nag
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
printf '{"session_id":"ses-flow6","cwd":"%s","hook_event_name":"PostToolUse","tool_name":"Edit","tool_input":{"file_path":"crates/protocol/src/lib.rs"},"changed_paths":["crates/protocol/src/lib.rs"]}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow6" ORCA_PANE_KEY="pane-flow6" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude PostToolUse >/dev/null

stop1_out="$(printf '{"session_id":"ses-flow6","cwd":"%s","hook_event_name":"Stop","stop_hook_active":false}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow6" ORCA_PANE_KEY="pane-flow6" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude Stop)"

stop2_out="$(printf '{"session_id":"ses-flow6","cwd":"%s","hook_event_name":"Stop","stop_hook_active":true}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow6" ORCA_PANE_KEY="pane-flow6" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude Stop)"

python3 - "${stop1_out}" "${stop2_out}" <<'PYEOF'
import json, sys

s1 = json.loads(sys.argv[1])
s2 = json.loads(sys.argv[2])
assert s1.get("decision") == "block" and s1.get("reason"), f"1st Stop must block with reason, got {s1}"
assert s2 == {}, f"2nd Stop in same turn must return {{}}, got {s2}"
print("Flow 6 verified: 1st Stop blocked, 2nd Stop returned {}")
PYEOF
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 6 PASS ($((t1_ms - t0_ms))ms)"

# ---------------------------------------------------------------------------
# Flow 7: Independent modes.ea / modes.tpm Toggles
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
"${AA_BIN}" --workspace-root "${SMOKE_WS}" pref smoke_ea_iso "EaModeContentSecret must appear only when EA is enabled" --scope workspace --json >/dev/null

# Case 7a: EA=false, TPM=true
mode_7a="$(curl -sf -X PATCH "http://127.0.0.1:${HTTP_PORT}/api/v1/modes" -H "Content-Type: application/json" -d '{"ea_enabled":false,"tpm_enabled":true}')"
prompt_7a="$(printf '{"session_id":"ses-flow7-a","cwd":"%s","hook_event_name":"UserPromptSubmit","prompt":"Apply smoke_ea_iso rule"}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow7-a" ORCA_PANE_KEY="pane-flow7-a" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude UserPromptSubmit)"
radar_7a="$(printf '{"session_id":"ses-flow7-tpm","cwd":"%s","hook_event_name":"PreToolUse","tool_name":"Edit","tool_input":{"file_path":"crates/protocol/src/radar.rs"},"changed_paths":["crates/protocol/src/radar.rs"]}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow7-tpm" ORCA_PANE_KEY="pane-flow7-tpm" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude PreToolUse)"

# Case 7b: EA=true, TPM=false
mode_7b="$(curl -sf -X PATCH "http://127.0.0.1:${HTTP_PORT}/api/v1/modes" -H "Content-Type: application/json" -d '{"ea_enabled":true,"tpm_enabled":false}')"
prompt_7b="$(printf '{"session_id":"ses-flow7-b","cwd":"%s","hook_event_name":"UserPromptSubmit","prompt":"Apply smoke_ea_iso rule"}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow7-b" ORCA_PANE_KEY="pane-flow7-b" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude UserPromptSubmit)"
radar_7b="$(printf '{"session_id":"ses-flow7-notpm","cwd":"%s","hook_event_name":"PreToolUse","tool_name":"Edit","tool_input":{"file_path":"crates/protocol/src/radar.rs"},"changed_paths":["crates/protocol/src/radar.rs"]}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow7-notpm" ORCA_PANE_KEY="pane-flow7-notpm" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude PreToolUse)"

# Restore EA=true, TPM=true
mode_restored="$(curl -sf -X PATCH "http://127.0.0.1:${HTTP_PORT}/api/v1/modes" -H "Content-Type: application/json" -d '{"ea_enabled":true,"tpm_enabled":true}')"

python3 - "${mode_7a}" "${prompt_7a}" "${radar_7a}" "${mode_7b}" "${prompt_7b}" "${radar_7b}" "${mode_restored}" <<'PYEOF'
import json, sys

m7a, p7a, r7a, m7b, p7b, r7b, mr = [json.loads(x) for x in sys.argv[1:]]
assert m7a["ea_enabled"] is False and m7a["tpm_enabled"] is True, f"unexpected 7a modes: {m7a}"
assert "EaModeContentSecret" not in json.dumps(p7a), f"EA=false still injected EA pref: {p7a}"
assert "pane-1" in json.dumps(r7a) or "Collision" in json.dumps(r7a), f"TPM=true failed to emit radar warning: {r7a}"

assert m7b["ea_enabled"] is True and m7b["tpm_enabled"] is False, f"unexpected 7b modes: {m7b}"
assert "EaModeContentSecret" in json.dumps(p7b), f"EA=true failed to inject EA pref: {p7b}"
assert "Peer Pane Activity" not in json.dumps(r7b) and "Collision" not in json.dumps(r7b), f"TPM=false leaked cross-pane radar: {r7b}"

assert mr["ea_enabled"] is True and mr["tpm_enabled"] is True, f"failed restoring modes: {mr}"
print("Flow 7 verified: EA-only and TPM-only isolation + full restore")
PYEOF
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 7 PASS ($((t1_ms - t0_ms))ms)"

# ---------------------------------------------------------------------------
# Flow 8: LSP Diagnostics & Hover (aia lsp)
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
python3 - "${AA_BIN}" "${SMOKE_WS}" <<'PYEOF'
import json
import subprocess
import sys

aa_bin, ws = sys.argv[1], sys.argv[2]
foo_path = f"{ws}/server/crates/foo.rs"
with open(foo_path, "r", encoding="utf-8") as fh:
    foo_text = fh.read()


def encode_msg(obj):
    raw = json.dumps(obj).encode("utf-8")
    return f"Content-Length: {len(raw)}\r\n\r\n".encode("ascii") + raw


def read_all_messages(raw_bytes):
    out = []
    pos = 0
    n = len(raw_bytes)
    while pos < n:
        sep = raw_bytes.find(b"\r\n\r\n", pos)
        if sep == -1:
            break
        headers = raw_bytes[pos:sep].decode("ascii", errors="replace")
        length = None
        for line in headers.split("\r\n"):
            if line.lower().startswith("content-length:"):
                length = int(line.split(":", 1)[1].strip())
        assert length is not None, f"missing Content-Length in {headers}"
        body_start = sep + 4
        body_end = body_start + length
        out.append(json.loads(raw_bytes[body_start:body_end].decode("utf-8")))
        pos = body_end
    return out


stream = b"".join([
    encode_msg({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"processId": None, "rootUri": f"file://{ws}", "capabilities": {}},
    }),
    encode_msg({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
    encode_msg({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {
            "textDocument": {
                "uri": f"file://{foo_path}",
                "languageId": "rust",
                "version": 1,
                "text": foo_text,
            }
        },
    }),
    encode_msg({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "textDocument/hover",
        "params": {
            "textDocument": {"uri": f"file://{foo_path}"},
            "position": {"line": 1, "character": 6},
        },
    }),
    encode_msg({"jsonrpc": "2.0", "id": 3, "method": "shutdown", "params": None}),
    encode_msg({"jsonrpc": "2.0", "method": "exit", "params": None}),
])

proc = subprocess.run(
    [aa_bin, "--workspace-root", ws, "lsp"],
    input=stream,
    capture_output=True,
    timeout=20,
    check=True,
)
msgs = read_all_messages(proc.stdout)
pub_diags = [m for m in msgs if m.get("method") == "textDocument/publishDiagnostics"]
assert pub_diags, f"no publishDiagnostics emitted; messages={msgs}"
all_diags = pub_diags[0]["params"]["diagnostics"]
pt_diags = [d for d in all_diags if d.get("code") == "PT-RUST-NO-REST"]
assert pt_diags, f"expected PT-RUST-NO-REST diagnostic, got {all_diags}"
assert pt_diags[0]["range"]["start"]["line"] == 1, f"expected 0-indexed line 1, got {pt_diags[0]}"

hover_resp = next((m for m in msgs if m.get("id") == 2), None)
assert hover_resp is not None, f"missing hover response: {msgs}"
hover_res = hover_resp.get("result") or {}
contents = hover_res.get("contents") or {}
assert contents.get("kind") == "markdown", f"expected markdown hover, got {hover_resp}"
assert "PT-RUST-NO-REST" in contents.get("value", ""), f"hover markdown missing PT-RUST-NO-REST: {contents}"
print("Flow 8 verified: PT-RUST-NO-REST diagnostic at exact line 1 + structured markdown hover")
PYEOF
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 8 PASS ($((t1_ms - t0_ms))ms)"

# ---------------------------------------------------------------------------
# Flow 9: Skill Distillation & Graduation
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
"${AA_BIN}" --workspace-root "${SMOKE_WS}" pref grad_tls_1 "GradSkillRustlsMarker always build rustls listeners with aws-lc-rs and webpki-roots step one" --scope workspace --json >/dev/null
"${AA_BIN}" --workspace-root "${SMOKE_WS}" pref grad_tls_2 "GradSkillRustlsMarker always build rustls listeners with aws-lc-rs and webpki-roots step two" --scope workspace --json >/dev/null
"${AA_BIN}" --workspace-root "${SMOKE_WS}" pref grad_tls_3 "GradSkillRustlsMarker always build rustls listeners with aws-lc-rs and webpki-roots step three" --scope workspace --json >/dev/null

python3 - "${AA_MIGRATE_DATABASE_URL}" "${SMOKE_TENANT_ID}" <<'PYEOF'
import sys
import psycopg2

dsn, tid = sys.argv[1], int(sys.argv[2])
conn = psycopg2.connect(dsn)
conn.autocommit = True
with conn.cursor() as cur:
    cur.execute("SELECT set_config('app.tenant_id', %s, false)", (str(tid),))
    cur.execute("SELECT set_config('app.can_admin_rules', 'true', false)")
    cur.execute("SELECT id FROM teams WHERE tenant_id = %s", (tid,))
    team_ids = ",".join(str(r[0]) for r in cur.fetchall())
    if team_ids:
        cur.execute("SELECT set_config('app.team_ids', %s, false)", (team_ids,))
    cur.execute("SELECT id FROM users WHERE tenant_id = %s LIMIT 1", (tid,))
    urow = cur.fetchone()
    if urow:
        cur.execute("SELECT set_config('app.user_id', %s, false)", (str(urow[0]),))
    total_updated = 0
    for tbl in ("preferences", "team_lessons", "facts"):
        cur.execute(
            f"""
            UPDATE {tbl}
            SET recall_count = 3, session_count = 2
            WHERE tenant_id = %s AND title LIKE %s
            """,
            (tid, "pref:grad_tls_%"),
        )
        total_updated += cur.rowcount
    assert total_updated == 3, f"expected 3 preferences updated across memory tables, got {total_updated}"
conn.close()
PYEOF

distill_out="$("${AA_BIN}" --workspace-root "${SMOKE_WS}" distill --domain ea --scope workspace --min-signal-count 3 --json)"
pkg_info="$(python3 - "${distill_out}" <<'PYEOF'
import json, sys

report = json.loads(sys.argv[1])
pkgs = report.get("candidate_packages", [])
grad_pkgs = [
    p for p in pkgs
    if "grad" in (p.get("slug", "") + p.get("name", "")).lower()
    or "GradSkillRustlsMarker" in (p.get("summary", "") + p.get("instructions_markdown", ""))
]
assert len(grad_pkgs) >= 1, f"expected GradSkillRustlsMarker candidate_package from aia distill, got {report}"
pkg = grad_pkgs[0]
print(f"{pkg['id']} {pkg['slug']}")
PYEOF
)"
read -r PKG_ID PKG_SLUG <<EOF
${pkg_info}
EOF

"${AA_BIN}" --workspace-root "${SMOKE_WS}" skill approve "${PKG_ID}" --json >/dev/null
SKILL_FILE="${SMOKE_WS}/.agents/skills/${PKG_SLUG}/SKILL.md"
[ -s "${SKILL_FILE}" ] || fail "expected approved skill file at ${SKILL_FILE}"

recall_after_grad="$("${AA_BIN}" --workspace-root "${SMOKE_WS}" recall "GradSkillRustlsMarker" --json)"
hook_after_grad="$(printf '{"session_id":"ses-flow9-post","cwd":"%s","hook_event_name":"UserPromptSubmit","prompt":"GradSkillRustlsMarker rustls aws-lc-rs"}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow9-post" ORCA_PANE_KEY="pane-flow9-post" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude UserPromptSubmit)"

python3 - "${recall_after_grad}" "${hook_after_grad}" <<'PYEOF'
import json, sys

rec = json.loads(sys.argv[1])
hk = json.loads(sys.argv[2])
rec_mems = [m for m in rec.get("memories", []) if "GradSkillRustlsMarker" in (m.get("content", "") + m.get("title", ""))]
assert not rec_mems, f"retired graduated preferences still returned by aia recall: {rec_mems}"
assert "GradSkillRustlsMarker" not in json.dumps(hk), f"retired graduated preferences still injected into hook prompt: {hk}"
print("Flow 9 verified: skill graduated to SKILL.md and retired memories excluded from recall")
PYEOF
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 9 PASS ($((t1_ms - t0_ms))ms, slug=${PKG_SLUG})"

# ---------------------------------------------------------------------------
# Flow 10: Offline aia edge L1 + Spool Replay
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
stop_pid "${SERVER_PID}" "aa-server-1"
SERVER_PID=""

offline_pre="$(printf '{"session_id":"ses-flow10","cwd":"%s","hook_event_name":"PreToolUse","tool_name":"Edit","tool_input":{"file_path":"server/crates/foo.rs"},"changed_paths":["server/crates/foo.rs"]}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow10" ORCA_PANE_KEY="pane-flow10" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude PreToolUse)"

printf '{"session_id":"ses-flow10","cwd":"%s","hook_event_name":"PostToolUse","tool_name":"Edit","tool_input":{"file_path":"server/crates/foo.rs"},"changed_paths":["server/crates/foo.rs"]}\n' "${SMOKE_WS}" \
  | AA_SESSION_ID="ses-flow10" ORCA_PANE_KEY="pane-flow10" "${AA_BIN}" --workspace-root "${SMOKE_WS}" hook claude PostToolUse >/dev/null

[ -s "${AA_EDGE_SPOOL_PATH}" ] || fail "expected offline mutation to be spooled at ${AA_EDGE_SPOOL_PATH}"
edge_offline_health="$(curl -sf --cacert "${AA_EDGE_TLS_CA}" -H "Authorization: Bearer ${EDGE_JWT}" "https://127.0.0.1:${EDGE_PORT}/v1/health")"
python3 - "${offline_pre}" "${edge_offline_health}" <<'PYEOF'
import json, sys

json.loads(sys.argv[1])
eh = json.loads(sys.argv[2])
assert eh.get("server_connected") is False, f"expected edge server_connected=false, got {eh}"
assert eh.get("spool_pending", 0) >= 1, f"expected spool_pending>=1 while server stopped, got {eh}"
print(f"Flow 10 offline verified: L1 served PreToolUse and spooled pending={eh['spool_pending']}")
PYEOF

start_aa_server "${SMOKE_DIR}/aa-server-2.log"
flushed=0
for _ in $(seq 1 120); do
  eh_now="$(curl -sf --cacert "${AA_EDGE_TLS_CA}" -H "Authorization: Bearer ${EDGE_JWT}" "https://127.0.0.1:${EDGE_PORT}/v1/health")"
  if python3 - "${eh_now}" "${AA_EDGE_SPOOL_PATH}" <<'PYEOF'
import json, os, sys

eh = json.loads(sys.argv[1])
sp = sys.argv[2]
size = os.path.getsize(sp) if os.path.exists(sp) else 0
sys.exit(0 if eh.get("server_connected") is True and eh.get("spool_pending", 1) == 0 and size == 0 else 1)
PYEOF
  then
    flushed=1
    break
  fi
  sleep 0.25
done
[ "${flushed}" -eq 1 ] || fail "aia edge spool did not flush after aa-server restart"
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 10 PASS ($((t1_ms - t0_ms))ms)"

# ---------------------------------------------------------------------------
# Flow 11: WebUI SPA & Healthcheck
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
spa_html="$(curl -sf "http://127.0.0.1:${HTTP_PORT}/")"
api_health="$(curl -sf "http://127.0.0.1:${HTTP_PORT}/api/v1/health")"
"${AA_BIN}" server healthcheck >/dev/null
"${AA_BIN}" --workspace-root "${SMOKE_WS}" healthcheck >/dev/null

python3 - "${spa_html}" "${api_health}" <<'PYEOF'
import json, sys

html = sys.argv[1]
health = json.loads(sys.argv[2])
assert 'id="root"' in html, "WebUI SPA root HTML missing id=\"root\""
assert health.get("status") == "ok", f"expected /api/v1/health status=ok, got {health}"
print("Flow 11 verified: WebUI SPA root + /api/v1/health + aa-server & aia healthcheck")
PYEOF
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 11 PASS ($((t1_ms - t0_ms))ms)"

# ---------------------------------------------------------------------------
# Flow 12: Hermetic 5-Harness aia hooks install + Byte-for-Byte --uninstall
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
mkdir -p \
  "${SMOKE_HOME}/.claude" \
  "${SMOKE_HOME}/.codex" \
  "${SMOKE_HOME}/.gemini/config" \
  "${SMOKE_HOME}/.config/opencode"

cat >"${SMOKE_HOME}/.claude/settings.json" <<'EOF'
{
  "env": {
    "CUSTOM_EXISTING": "1"
  },
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "echo existing-claude-hook"
          }
        ]
      }
    ]
  }
}
EOF

cat >"${SMOKE_HOME}/.claude.json" <<'EOF'
{
  "mcpServers": {
    "coderag": {
      "type": "stdio",
      "command": "coderag-mcp",
      "args": []
    }
  }
}
EOF

cat >"${SMOKE_HOME}/.codex/config.toml" <<'EOF'
model = "gpt-5"

[mcp_servers.orca-status]
command = "orca-status-mcp"
args = []
EOF

cat >"${SMOKE_HOME}/.gemini/config/hooks.json" <<'EOF'
{
  "existing-plugin": {
    "PreToolUse": [
      {
        "command": "echo existing-gemini-hook"
      }
    ]
  }
}
EOF

cat >"${SMOKE_HOME}/.config/opencode/opencode.jsonc" <<'EOF'
{
  // Existing OpenCode JSONC config
  "mcp": {
    "coderag": {
      "type": "local",
      "command": ["coderag-mcp"],
      "enabled": true
    }
  }
}
EOF

cp -a "${SMOKE_HOME}/." "${SMOKE_HOME_ORIG}/"

"${AA_BIN}" hooks install --target-home "${SMOKE_HOME}" --json >/dev/null
hooks_status_out="$("${AA_BIN}" hooks status --target-home "${SMOKE_HOME}" --json)"

python3 - "${SMOKE_HOME}" "${hooks_status_out}" <<'PYEOF'
import json
import os
import sys
import tomllib

home = sys.argv[1]
status = json.loads(sys.argv[2])

assert status["claude"]["hooks_installed"] is True, status
assert status["claude"]["mem0_mcp_configured"] is True, status
assert status["codex"]["hooks_installed"] is True, status
assert status["codex"]["mem0_mcp_configured"] is True, status
assert status["antigravity"]["gemini_hooks_installed"] is True, status
assert status["antigravity"]["agents_hooks_installed"] is True, status
assert status["antigravity"]["mem0_mcp_configured"] is True, status
assert status["opencode"]["plugin_installed"] is True, status
assert status["opencode"]["jsonc_configured"] is True, status
assert status["orca"]["plugin_installed"] is True, status

with open(os.path.join(home, ".claude/settings.json"), encoding="utf-8") as fh:
    claude_settings = json.load(fh)
assert "existing-claude-hook" in json.dumps(claude_settings)
assert "aia hook claude " in json.dumps(claude_settings)

with open(os.path.join(home, ".claude.json"), encoding="utf-8") as fh:
    claude_json = json.load(fh)
assert "coderag" in claude_json["mcpServers"]
assert claude_json["mcpServers"]["mem0"]["command"] == "aia"

with open(os.path.join(home, ".codex/config.toml"), "rb") as fh:
    codex_toml = tomllib.load(fh)
assert "orca-status" in codex_toml["mcp_servers"]
assert codex_toml["mcp_servers"]["mem0"]["command"] == "aia"

with open(os.path.join(home, ".gemini/config/hooks.json"), encoding="utf-8") as fh:
    gemini_hooks = json.load(fh)
assert "existing-plugin" in gemini_hooks
assert "agentic-assistant" in gemini_hooks

with open(os.path.join(home, ".config/opencode/opencode.jsonc"), encoding="utf-8") as fh:
    oc = json.load(fh)
assert "coderag" in oc["mcp"]
assert oc["mcp"]["mem0"]["command"] == ["aia", "mcp"]
print("Flow 12 install verified: all 5 harnesses merged cleanly while preserving existing entries")
PYEOF

"${AA_BIN}" hooks uninstall --target-home "${SMOKE_HOME}" --json >/dev/null
diff -ruN --exclude="agentic-assistant" "${SMOKE_HOME_ORIG}" "${SMOKE_HOME}"
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 12 PASS ($((t1_ms - t0_ms))ms, byte-for-byte uninstall diff clean)"

# ---------------------------------------------------------------------------
# Flow 13: Graceful Shutdown + OTel Sink Assertions
# ---------------------------------------------------------------------------
t0_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
stop_pid "${EDGE_PID}" "aa-edge"
EDGE_PID=""
stop_pid "${SERVER_PID}" "aa-server-2"
SERVER_PID=""
stop_pid "${OTLP_PID}" "otlp-collector"
OTLP_PID=""

python3 - "${OTLP_STATS}" <<'PYEOF'
import json, sys

with open(sys.argv[1], encoding="utf-8") as fh:
    s = json.load(fh)

print(
    "OTLP collector counts: "
    f"logs_requests={s['logs_requests']} log_records={s['log_records']} "
    f"metrics_requests={s['metrics_requests']} metric_datapoints={s['metric_datapoints']} "
    f"histogram_datapoints={s['histogram_datapoints']} histogram_names={s['histogram_names']} "
    f"traces_requests={s['traces_requests']} spans={s['spans']}"
)
assert s["log_records"] >= 1, f"expected OTLP log_records >= 1, got {s}"
assert s["metric_datapoints"] >= 1, f"expected OTLP metric_datapoints >= 1, got {s}"
assert s["histogram_datapoints"] >= 1, f"expected OTLP histogram_datapoints >= 1, got {s}"
assert s["spans"] >= 1, f"expected OTLP spans >= 1, got {s}"
PYEOF
t1_ms="$(python3 -c 'import time; print(int(time.monotonic()*1000))')"
log "Flow 13 PASS ($((t1_ms - t0_ms))ms)"
log "ALL 13 SMOKE-TEST FLOWS AND OTEL ASSERTIONS PASSED"
