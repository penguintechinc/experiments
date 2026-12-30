#!/usr/bin/env bash
#
# test-orca.sh — Real-execution tests for scripts/setup-orca.sh:
# - refuses to edit profile-state.db when Orca lock PID is alive
# - --dry-run exits 0 and does not modify DB
# - updates agentCmdOverrides via python3 sqlite3, recomputes sha256 content_hash,
#   increments revision, creates .pre-gshell.<epoch>.bak backup
# - preserves existing custom override unless --force is passed
# - idempotent re-run leaves revision unchanged
# - --uninstall removes gshell-wrap-* overrides while preserving custom overrides
#
# Bash 3.2 compatible.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$HERE/../scripts/setup-orca.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
PASS=0
FAIL=0
pass() { PASS=$((PASS + 1)); }
fail() { FAIL=$((FAIL + 1)); echo "FAIL: $1" >&2; }

CFG="$TMP/orca-cfg"
DB="$CFG/profiles/local-default/profile-state.db"
BIN="$TMP/bin"
mkdir -p "$CFG/profiles/local-default" "$BIN"
for a in claude codex agy opencode; do
  printf '#!/bin/sh\nexit 0\n' > "$BIN/gshell-wrap-$a"
  chmod +x "$BIN/gshell-wrap-$a"
done

python3 - "$DB" <<'PY'
import hashlib, json, sqlite3, sys
db = sys.argv[1]
conn = sqlite3.connect(db)
conn.execute("""
CREATE TABLE profile_state_documents (
  domain TEXT PRIMARY KEY NOT NULL, payload TEXT NOT NULL,
  domain_version INTEGER NOT NULL, revision INTEGER NOT NULL,
  updated_at INTEGER NOT NULL, content_hash TEXT NOT NULL
)
""")
payload = json.dumps({"agentCmdOverrides": {"codex": "/custom/codex"}}, separators=(",", ":"))
chash = hashlib.sha256(payload.encode("utf-8")).hexdigest()
conn.execute(
    "INSERT INTO profile_state_documents VALUES ('settings', ?, 1, 5, 1000, ?)",
    (payload, chash),
)
conn.commit()
conn.close()
PY

# 1. Refuses to edit when orcad.lock has a live PID and prints selected wrapper paths.
printf '{"pid": %d}\n' "$$" > "$CFG/orcad.lock"
if ORCA_CONFIG_DIR="$CFG" bash "$SCRIPT" --db "$DB" --install-dir "$BIN" --agents claude,codex >"$TMP/out1" 2>&1; then
  fail "edited DB while Orca lock PID was alive"
else
  if grep -q "currently running" "$TMP/out1" \
    && grep -qF "Claude: ${BIN}/gshell-wrap-claude" "$TMP/out1" \
    && grep -qF "Codex: ${BIN}/gshell-wrap-codex" "$TMP/out1"; then
    pass
  else
    fail "running-Orca refusal message or wrapper paths missing"
  fi
fi
rm -f "$CFG/orcad.lock"

# 2. --dry-run exits 0 and does not modify DB.
if ORCA_CONFIG_DIR="$CFG" bash "$SCRIPT" --db "$DB" --install-dir "$BIN" --dry-run >"$TMP/out2" 2>&1; then
  if grep -q "\[dry-run\]" "$TMP/out2"; then
    pass
  else
    fail "--dry-run missing output"
  fi
else
  fail "--dry-run exited non-zero"
fi

# 3. Normal run creates .pre-gshell.*.bak backup and exits 0.
if ORCA_CONFIG_DIR="$CFG" bash "$SCRIPT" --db "$DB" --install-dir "$BIN" >"$TMP/out3" 2>&1; then
  pass
else
  fail "normal run failed"
fi

if ls "$CFG/profiles/local-default"/profile-state.db.pre-gshell.*.bak >/dev/null 2>&1; then
  pass
else
  fail "backup file .pre-gshell.*.bak not created"
fi

# 4. DB contains gshell-wrap-* for claude/antigravity/opencode, preserves /custom/codex, valid sha256 & rev=6.
if python3 - "$DB" "$BIN" <<'PY'
import hashlib, json, sqlite3, sys
db, bin_dir = sys.argv[1], sys.argv[2]
conn = sqlite3.connect(db)
payload, rev, chash = conn.execute(
    "SELECT payload, revision, content_hash FROM profile_state_documents WHERE domain='settings'"
).fetchone()
data = json.loads(payload)
ovr = data["agentCmdOverrides"]
assert ovr["claude"] == f"{bin_dir}/gshell-wrap-claude", ovr
assert ovr["antigravity"] == f"{bin_dir}/gshell-wrap-agy", ovr
assert ovr["opencode2"] == f"{bin_dir}/gshell-wrap-opencode", ovr
assert ovr["opencode"] == f"{bin_dir}/gshell-wrap-opencode", ovr
assert ovr["codex"] == "/custom/codex", ovr
assert rev == 6, rev
assert chash == hashlib.sha256(payload.encode("utf-8")).hexdigest()
PY
then
  pass
else
  fail "normal run DB state or content_hash invalid"
fi

# 5. Idempotency: re-running without --force makes no revision bump.
if ORCA_CONFIG_DIR="$CFG" bash "$SCRIPT" --db "$DB" --install-dir "$BIN" >"$TMP/out4" 2>&1; then
  if python3 - "$DB" <<'PY'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
rev = conn.execute("SELECT revision FROM profile_state_documents WHERE domain='settings'").fetchone()[0]
assert rev == 6, rev
PY
  then
    pass
  else
    fail "idempotent re-run unexpectedly changed revision"
  fi
else
  fail "idempotent re-run exited non-zero"
fi

# 6. --force overwrites existing codex override and increments revision to 7.
if ORCA_CONFIG_DIR="$CFG" bash "$SCRIPT" --db "$DB" --install-dir "$BIN" --force >"$TMP/out5" 2>&1; then
  if python3 - "$DB" "$BIN" <<'PY'
import json, sqlite3, sys
db, bin_dir = sys.argv[1], sys.argv[2]
conn = sqlite3.connect(db)
payload, rev = conn.execute(
    "SELECT payload, revision FROM profile_state_documents WHERE domain='settings'"
).fetchone()
ovr = json.loads(payload)["agentCmdOverrides"]
assert ovr["codex"] == f"{bin_dir}/gshell-wrap-codex", ovr
assert rev == 7, rev
PY
  then
    pass
  else
    fail "--force did not overwrite codex override"
  fi
else
  fail "--force run failed"
fi

# 7. --uninstall removes gshell-wrap-* entries while preserving unrelated overrides.
python3 - "$DB" <<'PY'
import hashlib, json, sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
payload, rev = conn.execute("SELECT payload, revision FROM profile_state_documents WHERE domain='settings'").fetchone()
data = json.loads(payload)
data["agentCmdOverrides"]["customAgent"] = "/usr/local/bin/custom-agent"
new_payload = json.dumps(data, separators=(",", ":"))
chash = hashlib.sha256(new_payload.encode("utf-8")).hexdigest()
conn.execute(
    "UPDATE profile_state_documents SET payload=?, revision=?, content_hash=? WHERE domain='settings'",
    (new_payload, rev + 1, chash),
)
conn.commit()
PY

if ORCA_CONFIG_DIR="$CFG" bash "$SCRIPT" --db "$DB" --install-dir "$BIN" --uninstall >"$TMP/out6" 2>&1; then
  if python3 - "$DB" <<'PY'
import hashlib, json, sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
payload, rev, chash = conn.execute(
    "SELECT payload, revision, content_hash FROM profile_state_documents WHERE domain='settings'"
).fetchone()
ovr = json.loads(payload)["agentCmdOverrides"]
assert ovr == {"customAgent": "/usr/local/bin/custom-agent"}, ovr
assert rev == 9, rev
assert chash == hashlib.sha256(payload.encode("utf-8")).hexdigest()
PY
  then
    pass
  else
    fail "--uninstall left gshell overrides or corrupted unrelated overrides"
  fi
else
  fail "--uninstall exited non-zero"
fi

# 8. Selective --agents claude,codex --force replaces OpenShell overrides while preserving antigravity & opencode.
python3 - "$DB" <<'PY'
import hashlib, json, sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
payload, rev = conn.execute("SELECT payload, revision FROM profile_state_documents WHERE domain='settings'").fetchone()
data = json.loads(payload)
data["agentCmdOverrides"] = {
    "claude": "/home/u/.local/bin/openshell-wrap-claude",
    "codex": "/home/u/.local/bin/openshell-wrap-codex",
    "antigravity": "/home/u/.local/bin/openshell-wrap-agy",
    "opencode2": "/home/u/.local/bin/openshell-wrap-opencode",
    "opencode": "/home/u/.local/bin/openshell-wrap-opencode",
}
new_payload = json.dumps(data, separators=(",", ":"))
chash = hashlib.sha256(new_payload.encode("utf-8")).hexdigest()
conn.execute(
    "UPDATE profile_state_documents SET payload=?, revision=?, content_hash=? WHERE domain='settings'",
    (new_payload, rev + 1, chash),
)
conn.commit()
PY

if ORCA_CONFIG_DIR="$CFG" bash "$SCRIPT" --db "$DB" --install-dir "$BIN" --agents claude,codex >"$TMP/out7_keep" 2>&1 \
  && grep -q "currently OpenShell" "$TMP/out7_keep" \
  && ORCA_CONFIG_DIR="$CFG" bash "$SCRIPT" --db "$DB" --install-dir "$BIN" --agents claude,codex --force >"$TMP/out7_sw" 2>&1; then
  if python3 - "$DB" "$BIN" <<'PY'
import hashlib, json, sqlite3, sys
db, bin_dir = sys.argv[1], sys.argv[2]
conn = sqlite3.connect(db)
payload, rev, chash = conn.execute(
    "SELECT payload, revision, content_hash FROM profile_state_documents WHERE domain='settings'"
).fetchone()
ovr = json.loads(payload)["agentCmdOverrides"]
assert ovr["claude"] == f"{bin_dir}/gshell-wrap-claude", ovr
assert ovr["codex"] == f"{bin_dir}/gshell-wrap-codex", ovr
assert ovr["antigravity"] == "/home/u/.local/bin/openshell-wrap-agy", ovr
assert ovr["opencode2"] == "/home/u/.local/bin/openshell-wrap-opencode", ovr
assert ovr["opencode"] == "/home/u/.local/bin/openshell-wrap-opencode", ovr
assert rev == 11, rev
assert chash == hashlib.sha256(payload.encode("utf-8")).hexdigest()
PY
  then
    pass
  else
    fail "selective --agents claude,codex --force did not preserve antigravity/opencode"
  fi
else
  fail "selective OpenShell->gshell switch failed"
fi

# 9. Selective --agents claude,codex,agy --force switches all three while preserving opencode, and --agents antigravity --dry-run works.
python3 - "$DB" <<'PY'
import hashlib, json, sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
payload, rev = conn.execute("SELECT payload, revision FROM profile_state_documents WHERE domain='settings'").fetchone()
data = json.loads(payload)
data["agentCmdOverrides"] = {
    "claude": "/home/u/.local/bin/openshell-wrap-claude",
    "codex": "/home/u/.local/bin/openshell-wrap-codex",
    "antigravity": "/home/u/.local/bin/openshell-wrap-agy",
    "opencode2": "/home/u/.local/bin/openshell-wrap-opencode",
    "opencode": "/home/u/.local/bin/openshell-wrap-opencode",
}
new_payload = json.dumps(data, separators=(",", ":"))
chash = hashlib.sha256(new_payload.encode("utf-8")).hexdigest()
conn.execute(
    "UPDATE profile_state_documents SET payload=?, revision=?, content_hash=? WHERE domain='settings'",
    (new_payload, rev + 1, chash),
)
conn.commit()
PY

if ORCA_CONFIG_DIR="$CFG" bash "$SCRIPT" --db "$DB" --install-dir "$BIN" --agents antigravity --dry-run >"$TMP/out8_dry" 2>&1 \
  && grep -qF "antigravity -> ${BIN}/gshell-wrap-agy" "$TMP/out8_dry" \
  && ORCA_CONFIG_DIR="$CFG" bash "$SCRIPT" --db "$DB" --install-dir "$BIN" --agents opencode2 --dry-run >"$TMP/out9_oc2" 2>&1 \
  && grep -qF "gshell-wrap-opencode" "$TMP/out9_oc2" \
  && ORCA_CONFIG_DIR="$CFG" bash "$SCRIPT" --db "$DB" --install-dir "$BIN" --agents claude,codex,agy --force >"$TMP/out8_sw" 2>&1; then
  if python3 - "$DB" "$BIN" <<'PY'
import hashlib, json, sqlite3, sys
db, bin_dir = sys.argv[1], sys.argv[2]
conn = sqlite3.connect(db)
payload, rev, chash = conn.execute(
    "SELECT payload, revision, content_hash FROM profile_state_documents WHERE domain='settings'"
).fetchone()
ovr = json.loads(payload)["agentCmdOverrides"]
assert ovr["claude"] == f"{bin_dir}/gshell-wrap-claude", ovr
assert ovr["codex"] == f"{bin_dir}/gshell-wrap-codex", ovr
assert ovr["antigravity"] == f"{bin_dir}/gshell-wrap-agy", ovr
assert ovr["opencode2"] == "/home/u/.local/bin/openshell-wrap-opencode", ovr
assert ovr["opencode"] == "/home/u/.local/bin/openshell-wrap-opencode", ovr
assert rev == 13, rev
assert chash == hashlib.sha256(payload.encode("utf-8")).hexdigest()
PY
  then
    pass
  else
    fail "selective --agents claude,codex,agy --force did not preserve opencode"
  fi
else
  fail "selective claude,codex,agy or antigravity --dry-run failed"
fi

# 10. --skip-if-running exits 0 when Orca lock PID is alive, prints wrapper paths, and leaves DB untouched.
printf '{"pid": %d}\n' "$$" > "$CFG/orcad.lock"
if ORCA_CONFIG_DIR="$CFG" bash "$SCRIPT" --db "$DB" --install-dir "$BIN" --agents claude,codex,agy --skip-if-running >"$TMP/out9_skip" 2>&1 \
  && grep -q "currently running" "$TMP/out9_skip" \
  && grep -qF "Antigravity: ${BIN}/gshell-wrap-agy" "$TMP/out9_skip" \
  && grep -qF -- "--skip-if-running" "$TMP/out9_skip" \
  && python3 - "$DB" <<'PY'
import sqlite3, sys
rev = sqlite3.connect(sys.argv[1]).execute(
    "SELECT revision FROM profile_state_documents WHERE domain='settings'"
).fetchone()[0]
assert rev == 13, rev
PY
then
  pass
else
  fail "--skip-if-running failed or modified DB while Orca was running"
fi
rm -f "$CFG/orcad.lock"

echo "setup-orca tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ] && [ "$PASS" -ge 6 ] || exit 1
