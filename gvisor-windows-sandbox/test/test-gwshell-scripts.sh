#!/usr/bin/env bash
#
# test-gwshell-scripts.sh — Offline tests for gwshell-wsl-entry.sh, setup-wsl-backend.sh,
# setup-orca-windows.py, and config/gwshell/windows-policy.yaml.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${HERE}/.." && pwd)"
PASS=0
FAIL=0

TMP="$(mktemp -d "${TMPDIR:-/tmp}/gwshell-scripts-test.XXXXXX")"
cleanup() { rm -rf "$TMP"; }
trap cleanup EXIT

pass() { PASS=$((PASS + 1)); }
fail() { printf 'FAIL: %s\n' "$1" >&2; FAIL=$((FAIL + 1)); }

# 1. gwshell-wsl-entry.sh --doctor reports arch and tool readiness.
mkdir -p "$TMP/bin"
cat > "$TMP/bin/gshell" <<'EOF'
#!/usr/bin/env bash
printf 'ARGS:%s\n' "$*"
printf 'ENV_API=%s\n' "${ANTHROPIC_API_KEY:-}"
printf 'ENV_GH=%s\n' "${GH_TOKEN:-}"
if [ -t 0 ]; then
  printf 'STDIN_TTY=1\n'
else
  printf 'STDIN=%s\n' "$(cat)"
fi
EOF
cat > "$TMP/bin/runsc" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
chmod 0755 "$TMP/bin/gshell" "$TMP/bin/runsc"

doctor_out="$(PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --doctor)"
if python3 - "$doctor_out" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert d["wsl_ready"] is True, d
assert d["arch"] in ("x86_64", "aarch64"), d
assert d["tools"]["gshell"] and d["tools"]["runsc"], d
PY
then
  pass
else
  fail "gwshell-wsl-entry.sh --doctor output invalid: $doctor_out"
fi

# 2. gwshell-wsl-entry.sh --secrets-stdin-line exports secrets via env, keeps argv clean, and preserves remaining stdin.
entry_out="$(
  printf '{"version":1,"secrets":{"ANTHROPIC_API_KEY":"sk-secret-123","GH_TOKEN":"ghp-tok-456"}}\nhello-interactive\n' \
    | PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --secrets-stdin-line --agent claude -- node /mnt/c/cli.js
)"
if printf '%s\n' "$entry_out" | grep -qxF 'ENV_API=sk-secret-123' \
  && printf '%s\n' "$entry_out" | grep -qxF 'ENV_GH=ghp-tok-456' \
  && printf '%s\n' "$entry_out" | grep -qxF 'STDIN=hello-interactive' \
  && ! printf '%s\n' "$entry_out" | grep '^ARGS:' | grep -qF 'sk-secret-123'; then
  pass
else
  fail "gwshell-wsl-entry.sh --secrets-stdin-line failed: $entry_out"
fi

# 3. Invalid secret envelope fails loudly with non-zero exit.
if printf '{"version":1,"secrets":{"bad-key":"x"}}\n' \
  | PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --secrets-stdin-line -- true >"$TMP/bad.out" 2>&1; then
  fail "gwshell-wsl-entry.sh accepted invalid secret key"
else
  pass
fi

# 3b. Out-of-band --stage-secrets + --consume-secrets preserves raw stdin and unlinks after single use.
stage_tok="$(
  printf '{"version":1,"secrets":{"ANTHROPIC_API_KEY":"sk-staged-999","GH_TOKEN":"ghp-staged-888"}}\n' \
    | XDG_RUNTIME_DIR="$TMP/run" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --stage-secrets
)"
if [ -n "$stage_tok" ]; then
  consume_out="$(
    printf 'hello-tty-stdin\n' \
      | XDG_RUNTIME_DIR="$TMP/run" PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --consume-secrets "$stage_tok" --agent claude -- node /mnt/c/cli.js
  )"
  if printf '%s\n' "$consume_out" | grep -qxF 'ENV_API=sk-staged-999' \
    && printf '%s\n' "$consume_out" | grep -qxF 'ENV_GH=ghp-staged-888' \
    && printf '%s\n' "$consume_out" | grep -qxF 'STDIN=hello-tty-stdin' \
    && ! printf '%s\n' "$consume_out" | grep '^ARGS:' | grep -qF 'sk-staged-999' \
    && ! XDG_RUNTIME_DIR="$TMP/run" PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --consume-secrets "$stage_tok" -- true >/dev/null 2>&1; then
    pass
  else
    fail "gwshell-wsl-entry.sh --stage-secrets/--consume-secrets failed: $consume_out"
  fi
else
  fail "gwshell-wsl-entry.sh --stage-secrets returned empty token"
fi

# 4. setup-wsl-backend.sh --dry-run mentions entrypoint, policy overlay, and wine/box64 check.
dry_out="$(bash "$ROOT/scripts/setup-wsl-backend.sh" --dry-run --with-wine --install-dir "$TMP/inst" --config-dir "$TMP/cfg" 2>&1)"
if printf '%s\n' "$dry_out" | grep -qF "gwshell-wsl-entry" \
  && printf '%s\n' "$dry_out" | grep -qF "50-windows-host.yaml" \
  && printf '%s\n' "$dry_out" | grep -qF "wine64"; then
  pass
else
  fail "setup-wsl-backend.sh --dry-run output missing expected entries: $dry_out"
fi

# 5. setup-orca-windows.py updates SQLite DB, creates backup, verifies SHA-256 hash, respects orcad.lock, and uninstalls cleanly.
if python3 - "$ROOT/scripts/setup-orca-windows.py" "$TMP/orca_test" <<'PY'
import hashlib, json, os, sqlite3, subprocess, sys
from pathlib import Path

script = sys.argv[1]
base = Path(sys.argv[2])
db_dir = base / "profiles" / "local-default"
db_dir.mkdir(parents=True, exist_ok=True)
db = db_dir / "profile-state.db"

init_payload = json.dumps({"agentCmdOverrides": {"codex": r"C:\custom\codex.exe"}}, separators=(",", ":"), sort_keys=True)
init_hash = hashlib.sha256(init_payload.encode()).hexdigest()
conn = sqlite3.connect(str(db))
conn.execute(
    "CREATE TABLE profile_state_documents (domain TEXT PRIMARY KEY, payload_json TEXT NOT NULL, content_hash TEXT NOT NULL, revision INTEGER NOT NULL)"
)
conn.execute(
    "INSERT INTO profile_state_documents (domain, payload_json, content_hash, revision) VALUES ('settings', ?, ?, 1)",
    (init_payload, init_hash),
)
conn.commit()
conn.close()

# Active lock must fail without --skip-if-running.
(base / "orcad.lock").write_text(json.dumps({"pid": os.getpid()}), encoding="utf-8")
rc_lock = subprocess.run(
    [sys.executable, script, "--config-dir", str(base), "--install-dir", r"C:\Users\Alice\AppData\Local\gwshell\bin"],
    capture_output=True, text=True
)
assert rc_lock.returncode != 0, "expected lock refusal"
(base / "orcad.lock").unlink()

# Apply without --force preserves existing codex override and wires claude/antigravity/opencode.
rc_ok = subprocess.run(
    [sys.executable, script, "--config-dir", str(base), "--install-dir", r"C:\Users\Alice\AppData\Local\gwshell\bin"],
    capture_output=True, text=True
)
assert rc_ok.returncode == 0, rc_ok.stderr

conn = sqlite3.connect(str(db))
payload, chash, rev = conn.execute(
    "SELECT payload_json, content_hash, revision FROM profile_state_documents WHERE domain='settings'"
).fetchone()
conn.close()
assert rev == 2, rev
assert chash == hashlib.sha256(payload.encode()).hexdigest()
ov = json.loads(payload)["agentCmdOverrides"]
assert ov["codex"] == r"C:\custom\codex.exe", ov
assert ov["claude"] == r"C:\Users\Alice\AppData\Local\gwshell\bin\gwshell-wrap-claude.cmd", ov
assert ov["antigravity"] == r"C:\Users\Alice\AppData\Local\gwshell\bin\gwshell-wrap-agy.cmd", ov
assert list(db_dir.glob("profile-state.db.pre-gwshell.*.bak")), "expected backup file"

# --force overwrites codex, and --uninstall removes only gwshell-wrap-* entries.
assert subprocess.run(
    [sys.executable, script, "--config-dir", str(base), "--install-dir", r"C:\gwshell\bin", "--force"],
    capture_output=True, text=True
).returncode == 0
assert subprocess.run(
    [sys.executable, script, "--config-dir", str(base), "--install-dir", r"C:\gwshell\bin", "--uninstall"],
    capture_output=True, text=True
).returncode == 0
conn = sqlite3.connect(str(db))
payload2, _, rev2 = conn.execute(
    "SELECT payload_json, content_hash, revision FROM profile_state_documents WHERE domain='settings'"
).fetchone()
conn.close()
assert rev2 == 4, rev2
assert json.loads(payload2)["agentCmdOverrides"] == {}, payload2
PY
then
  pass
else
  fail "setup-orca-windows.py SQLite verification failed"
fi

# 6. Validate windows-policy.yaml structure and binary entries (wine64, wine, box64).
if python3 - "$ROOT/config/gwshell/windows-policy.yaml" <<'PY'
import sys, yaml
doc = yaml.safe_load(open(sys.argv[1], encoding="utf-8"))
assert "/run/gwshell/winapp" in doc["filesystem_policy"]["read_only"]
for rule in ("github", "package_registries"):
    bins = {b["path"] for b in doc["network_policies"][rule]["binaries"]}
    for need in ("/usr/bin/wine64", "/usr/bin/wine", "/usr/bin/box64"):
        assert need in bins, f"missing {need} in {rule}"
PY
then
  pass
else
  fail "windows-policy.yaml validation failed"
fi

# 7. gwshell-wsl-entry.sh --gshell-subcommand forwards plugin/mcp/harness with OS/arch & Windows home env vars.
sub_out="$(
  PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" \
    --gshell-subcommand plugin --host-arch arm64 \
    --win-userprofile-wsl /mnt/c/Users/Alice \
    --win-appdata-wsl /mnt/c/Users/Alice/AppData/Roaming \
    -- list --available
)"
if printf '%s\n' "$sub_out" | grep -qxF 'ARGS:plugin list --available'; then
  pass
else
  fail "gwshell-wsl-entry.sh --gshell-subcommand failed: $sub_out"
fi

# 8. gwshell-wsl-entry.sh --gshell-subcommand forwards kube/ps/stop/clean/daemon/session/upgrade for the Orca plugin and persistent sessions.
sub_ok=1
for sc in kube ps stop clean daemon session upgrade; do
  sc_out="$(PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --gshell-subcommand "$sc" -- --json 2>&1)" || sub_ok=0
  printf '%s\n' "$sc_out" | grep -qxF "ARGS:$sc --json" || { echo "mismatch for $sc: $sc_out" >&2; sub_ok=0; }
done
if [ "$sub_ok" -eq 1 ]; then
  pass
else
  fail "gwshell-wsl-entry.sh lifecycle subcommands failed"
fi

# 9. gwshell-wsl-entry.sh --service forwards show/start/stop/restart to penguintech-gshelld.service and rejects invalid verbs.
cat > "$TMP/bin/systemctl" <<'FAKE_SC'
#!/usr/bin/env bash
printf 'SC:%s\n' "$*"
FAKE_SC
chmod +x "$TMP/bin/systemctl"
svc_ok=1
show_out="$(PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --service show 2>&1)" || svc_ok=0
printf '%s\n' "$show_out" | grep -qxF 'SC:--user show -p LoadState,ActiveState,MainPID penguintech-gshelld.service' || svc_ok=0
for verb in start stop restart; do
  v_out="$(PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --service "$verb" 2>&1)" || svc_ok=0
  printf '%s\n' "$v_out" | grep -qxF "SC:--user $verb penguintech-gshelld.service" || svc_ok=0
done
if PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --service enable >/dev/null 2>&1; then
  svc_ok=0
fi
if [ "$svc_ok" -eq 1 ]; then
  pass
else
  fail "gwshell-wsl-entry.sh --service checks failed"
fi

# 10. Windows Orca plugin PowerShell installer exists and is wired into setup-windows.ps1.
if [ -f "$ROOT/scripts/setup-orca-plugin.ps1" ] \
  && grep -qF 'setup-orca-plugin.ps1' "$ROOT/scripts/setup-windows.ps1" \
  && grep -qF 'SkipOrcaPlugin' "$ROOT/scripts/setup-windows.ps1"; then
  pass
else
  fail "setup-orca-plugin.ps1 missing or not wired into setup-windows.ps1"
fi

# 11. Windows Hermes setup PowerShell script exists and covers DryRun, Uninstall, --exec, harness-hermes, install-shims, persist, and hermes-agent.cmd.
if [ -f "$ROOT/scripts/setup-hermes-windows.ps1" ] \
  && grep -qF 'DryRun' "$ROOT/scripts/setup-hermes-windows.ps1" \
  && grep -qF 'Uninstall' "$ROOT/scripts/setup-hermes-windows.ps1" \
  && grep -qF -- '--exec' "$ROOT/scripts/setup-hermes-windows.ps1" \
  && grep -qF 'harness-hermes' "$ROOT/scripts/setup-hermes-windows.ps1" \
  && grep -qF 'install-shims' "$ROOT/scripts/setup-hermes-windows.ps1" \
  && grep -qF -- '--persist' "$ROOT/scripts/setup-hermes-windows.ps1" \
  && grep -qF 'hermes-windows' "$ROOT/scripts/setup-hermes-windows.ps1" \
  && grep -qF 'hermes-agent.cmd' "$ROOT/scripts/setup-hermes-windows.ps1"; then
  pass
else
  fail "setup-hermes-windows.ps1 missing or missing required flags/wiring"
fi

# 12. gwshell-wsl-entry.sh forwards --persist <name> before -- to gshell run.
pers_out="$(PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --agent hermes --persist hermes-win -- hermes -q hi)"
if printf '%s\n' "$pers_out" | grep -qxF 'ARGS:run --persist hermes-win --agent hermes -- hermes -q hi'; then
  pass
else
  fail "gwshell-wsl-entry.sh --persist forwarding failed: $pers_out"
fi

# 13. gwshell-wsl-entry.sh forwards --git-parent-repo <mode> before -- and rejects missing value.
gp_out="$(PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --agent claude --git-parent-repo ro -- claude -p hi)"
if printf '%s\n' "$gp_out" | grep -qxF 'ARGS:run --agent claude --git-parent-repo ro -- claude -p hi' \
  && ! PATH="$TMP/bin:$PATH" bash "$ROOT/scripts/gwshell-wsl-entry.sh" --git-parent-repo >/dev/null 2>&1; then
  pass
else
  fail "gwshell-wsl-entry.sh --git-parent-repo forwarding/validation failed: $gp_out"
fi

printf 'gwshell scripts tests: %d passed, %d failed\n' "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ]
