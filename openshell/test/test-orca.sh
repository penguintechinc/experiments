#!/usr/bin/env bash
#
# test-orca.sh — offline tests for scripts/setup-orca.sh:
# - refuses to edit profile-state.db when Orca lock PID is alive
# - --dry-run exits 0 and does not modify DB
# - updates agentCmdOverrides, recomputes sha256 content_hash, increments revision, creates backup
# - preserves existing custom override unless --force is passed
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

# Prepare fake Orca config dir + profile-state.db + fake openshell-wrap-* binaries.
CFG="$TMP/orca-cfg"
DB="$CFG/profiles/local-default/profile-state.db"
BIN="$TMP/bin"
mkdir -p "$CFG/profiles/local-default" "$BIN"
for a in claude codex agy opencode; do
  printf '#!/bin/sh\nexit 0\n' > "$BIN/openshell-wrap-$a"
  chmod +x "$BIN/openshell-wrap-$a"
done
printf '#!/bin/sh\nexit 0\n' > "$BIN/orca"
chmod +x "$BIN/orca"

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

# 1. Refuses to edit when orcad.lock has a live PID (our own PID).
printf '{"pid": %d}\n' "$$" > "$CFG/orcad.lock"
if PATH="$BIN:$PATH" ORCA_CONFIG_DIR="$CFG" OPENSHELL_INSTALL_DIR="$BIN" bash "$SCRIPT" >"$TMP/out1" 2>&1; then
  fail "edited DB while Orca lock PID was alive"
else
  grep -q "currently running" "$TMP/out1" && pass || fail "running-Orca refusal message missing"
fi
rm -f "$CFG/orcad.lock"

# 2. --dry-run succeeds and does not modify DB.
if PATH="$BIN:$PATH" ORCA_CONFIG_DIR="$CFG" OPENSHELL_INSTALL_DIR="$BIN" bash "$SCRIPT" --dry-run >"$TMP/out2" 2>&1; then
  grep -q "\[dry-run\]" "$TMP/out2" && pass || fail "--dry-run missing output"
else
  fail "--dry-run exited non-zero"
fi

# 3. Normal run: creates backup, sets claude & antigravity, preserves existing codex, updates sha256 & revision.
if PATH="$BIN:$PATH" ORCA_CONFIG_DIR="$CFG" OPENSHELL_INSTALL_DIR="$BIN" bash "$SCRIPT" >"$TMP/out3" 2>&1; then
  pass
else
  fail "normal run failed"
fi

if ls "$CFG/profiles/local-default"/profile-state.db.pre-openshell.*.bak >/dev/null 2>&1; then
  pass
else
  fail "backup file not created"
fi

if python3 - "$DB" "$BIN" <<'PY'
import hashlib, json, sqlite3, sys
db, bin_dir = sys.argv[1], sys.argv[2]
conn = sqlite3.connect(db)
payload, rev, chash = conn.execute(
    "SELECT payload, revision, content_hash FROM profile_state_documents WHERE domain='settings'"
).fetchone()
data = json.loads(payload)
ovr = data["agentCmdOverrides"]
assert ovr["claude"] == f"{bin_dir}/openshell-wrap-claude", ovr
assert ovr["antigravity"] == f"{bin_dir}/openshell-wrap-agy", ovr
assert ovr["opencode"] == f"{bin_dir}/openshell-wrap-opencode", ovr
assert ovr["codex"] == "/custom/codex", ovr
assert rev == 6, rev
assert chash == hashlib.sha256(payload.encode("utf-8")).hexdigest()
PY
then
  pass
else
  fail "normal run DB state or content_hash invalid"
fi

# 4. --force overwrites existing codex override.
if PATH="$BIN:$PATH" ORCA_CONFIG_DIR="$CFG" OPENSHELL_INSTALL_DIR="$BIN" bash "$SCRIPT" --force >"$TMP/out4" 2>&1; then
  if python3 - "$DB" "$BIN" <<'PY'
import json, sqlite3, sys
db, bin_dir = sys.argv[1], sys.argv[2]
conn = sqlite3.connect(db)
payload, rev = conn.execute(
    "SELECT payload, revision FROM profile_state_documents WHERE domain='settings'"
).fetchone()
ovr = json.loads(payload)["agentCmdOverrides"]
assert ovr["codex"] == f"{bin_dir}/openshell-wrap-codex", ovr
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

echo "setup-orca tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ] && [ "$PASS" -ge 6 ] || exit 1
