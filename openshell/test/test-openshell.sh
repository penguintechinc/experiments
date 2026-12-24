#!/usr/bin/env bash
#
# test-openshell.sh — offline tests for scripts/setup-openshell.sh:
# - wrong checksum via the real entry point must fail loudly and install nothing
# - matching checksum installs openshell, openshell-gateway, and openshell-driver-vm
# - unsupported platform fails
# - pinned sha lookup matches constants for all supported platforms
# - --dry-run and --help exit 0 without installing anything
# Bash 3.2 compatible.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$HERE/../scripts/setup-openshell.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
PASS=0
FAIL=0
pass() { PASS=$((PASS + 1)); }
fail() { FAIL=$((FAIL + 1)); echo "FAIL: $1" >&2; }

# Build fake tarballs for cli, gateway, and driver-vm.
mkdir -p "$TMP/assets" "$TMP/src"
for bin in openshell openshell-gateway openshell-driver-vm; do
  mkdir -p "$TMP/src/$bin"
  printf '#!/bin/sh\necho %s-v0.1.12-fake\n' "$bin" > "$TMP/src/$bin/$bin"
  chmod +x "$TMP/src/$bin/$bin"
done
tar -czf "$TMP/assets/openshell-x86_64-unknown-linux-musl.tar.gz" -C "$TMP/src/openshell" openshell
tar -czf "$TMP/assets/openshell-gateway-x86_64-unknown-linux-gnu.tar.gz" -C "$TMP/src/openshell-gateway" openshell-gateway
tar -czf "$TMP/assets/openshell-driver-vm-x86_64-unknown-linux-gnu.tar.gz" -C "$TMP/src/openshell-driver-vm" openshell-driver-vm

# 1. Wrong checksum via the real entry point: must fail, install nothing.
if OPENSHELL_ASSET_DIR="$TMP/assets" OPENSHELL_INSTALL_DIR="$TMP/bin1" bash -c \
  'uname() { if [ "$1" = -s ]; then echo Linux; else echo x86_64; fi; }; export -f uname; exec bash "$0" --skip-vmm-deps' "$SCRIPT" >"$TMP/out1" 2>&1; then
  fail "wrong checksum was accepted"
else
  grep -q "CHECKSUM MISMATCH" "$TMP/out1" && pass || fail "mismatch not reported loudly"
  [ ! -e "$TMP/bin1/openshell" ] && pass || fail "binary installed despite mismatch"
fi

# 2. --help exits 0 and prints usage.
if bash "$SCRIPT" --help >"$TMP/help" 2>&1 && grep -q "setup-openshell.sh" "$TMP/help"; then
  pass
else
  fail "--help failed"
fi

# 3. --dry-run exits 0 and installs nothing.
if OPENSHELL_INSTALL_DIR="$TMP/bin_dry" bash -c \
  'uname() { if [ "$1" = -s ]; then echo Linux; else echo x86_64; fi; }; export -f uname; exec bash "$0" --dry-run --skip-vmm-deps' "$SCRIPT" >"$TMP/dry" 2>&1; then
  [ ! -e "$TMP/bin_dry/openshell" ] && grep -q "\[dry-run\]" "$TMP/dry" && pass || fail "--dry-run modified dest or missed output"
else
  fail "--dry-run exited non-zero"
fi

# 4-8. Function-level checks: matching sha installs all 3 binaries, bad sha fails, unsupported platform fails.
# shellcheck disable=SC1090
. "$SCRIPT"

for pair in \
  "openshell:openshell-x86_64-unknown-linux-musl.tar.gz" \
  "openshell-gateway:openshell-gateway-x86_64-unknown-linux-gnu.tar.gz" \
  "openshell-driver-vm:openshell-driver-vm-x86_64-unknown-linux-gnu.tar.gz"; do
  bin="${pair%%:*}"
  tarball="$TMP/assets/${pair#*:}"
  good="$(sha256sum "$tarball" | cut -d' ' -f1)"
  if (verify_and_install "$tarball" "$good" "$bin" "$TMP/bin2" >/dev/null 2>&1); then
    [ -x "$TMP/bin2/$bin" ] && pass || fail "matching sha did not install $bin"
  else
    fail "matching sha rejected for $bin"
  fi
done

if (verify_and_install "$TMP/assets/openshell-x86_64-unknown-linux-musl.tar.gz" "$(printf '0%.0s' $(seq 64))" openshell "$TMP/bin3" >/dev/null 2>&1); then
  fail "zero sha accepted"
else
  pass
fi

if (pinned_sha cli plan9-mips >/dev/null 2>&1); then
  fail "unsupported platform accepted"
else
  pass
fi

[ "$(pinned_sha cli linux-amd64)" = "$SHA256_CLI_LINUX_AMD64" ] && pass || fail "cli linux-amd64 pin wrong"
[ "$(pinned_sha gateway linux-arm64)" = "$SHA256_GATEWAY_LINUX_ARM64" ] && pass || fail "gateway linux-arm64 pin wrong"
[ "$(pinned_sha driver-vm darwin-arm64)" = "$SHA256_VM_DARWIN_ARM64" ] && pass || fail "driver-vm darwin-arm64 pin wrong"

# 9. Default policy & keychain helper installation (and no-overwrite guarantee).
REPO_ROOT="$(cd "$HERE/.." && pwd)"
install_default_config "$REPO_ROOT" "$TMP/cfg" "$TMP/bin_cfg" 0 0 >/dev/null 2>&1
if [ -f "$TMP/cfg/agent-policy.yaml" ] && [ -f "$TMP/cfg/gateway.toml" ] && [ -x "$TMP/bin_cfg/openshell-keychain-env" ] \
  && [ -x "$TMP/bin_cfg/openshell-cleanup" ] \
  && [ -x "$TMP/bin_cfg/openshell-wrap-claude" ] && [ -x "$TMP/bin_cfg/openshell-wrap-codex" ] && [ -x "$TMP/bin_cfg/openshell-wrap-agy" ]; then
  pass
else
  fail "default configs, keychain helper, or agent wrappers not installed"
fi
if grep -q '\*.penguintech.cloud' "$TMP/cfg/agent-policy.yaml" \
  && grep -q 'filesystem_policy:' "$TMP/cfg/agent-policy.yaml" \
  && grep -q 'include_workdir: true' "$TMP/cfg/agent-policy.yaml" \
  && grep -q 'network_policies:' "$TMP/cfg/agent-policy.yaml" \
  && grep -q '\*.githubusercontent.com' "$TMP/cfg/agent-policy.yaml" \
  && grep -q '/tmp' "$TMP/cfg/agent-policy.yaml"; then
  pass
else
  fail "agent-policy.yaml missing required defaults"
fi

# Existing policy must not be overwritten when force=0.
echo "# custom-user-edit" >> "$TMP/cfg/agent-policy.yaml"
install_default_config "$REPO_ROOT" "$TMP/cfg" "$TMP/bin_cfg" 0 0 >/dev/null 2>&1
if grep -q '# custom-user-edit' "$TMP/cfg/agent-policy.yaml"; then
  pass
else
  fail "existing agent-policy.yaml was overwritten without --force-config"
fi

# 10. Keychain helper injects secret into child env without leaking value to stderr.
mkdir -p "$TMP/fakebin"
cat > "$TMP/fakebin/secret-tool" <<'EOF'
#!/bin/sh
if [ "$1" = "lookup" ] && [ "$3" = "penguintech-openshell" ] && [ "$5" = "ANTHROPIC_API_KEY" ]; then
  printf 'sk-ant-test-secret-value'
  exit 0
fi
exit 1
EOF
chmod +x "$TMP/fakebin/secret-tool"
KEYCHAIN_SCRIPT="$REPO_ROOT/scripts/openshell-keychain-env.sh"
if PATH="$TMP/fakebin:$PATH" ANTHROPIC_API_KEY="" bash -c \
  'uname() { echo Linux; }; export -f uname; exec bash "$0" --keys ANTHROPIC_API_KEY -- sh -c "test \"\$ANTHROPIC_API_KEY\" = sk-ant-test-secret-value"' \
  "$KEYCHAIN_SCRIPT" >"$TMP/kc_out" 2>"$TMP/kc_err"; then
  if grep -q "sk-ant-test-secret-value" "$TMP/kc_err" "$TMP/kc_out"; then
    fail "keychain helper leaked secret to stdout/stderr"
  else
    pass
  fi
else
  fail "keychain helper did not inject secret into child env"
fi

# 11. Local 0600 keys.env creation, systemd/launchd unit generation, and idempotent shell aliases.
setup_keys_and_keychain "$TMP/cfg" "$TMP/bin_cfg" 0 >/dev/null 2>&1
if [ -f "$TMP/cfg/keys.env" ] && [ "$(stat -c '%a' "$TMP/cfg/keys.env" 2>/dev/null || stat -f '%Lp' "$TMP/cfg/keys.env")" = "600" ]; then
  pass
else
  fail "keys.env not created with 0600 permissions"
fi

OPENSHELL_RC_FILE="$TMP/test.bashrc" setup_shell_aliases "$TMP/bin_cfg" "$TMP/cfg" 0 >/dev/null 2>&1
OPENSHELL_RC_FILE="$TMP/test.bashrc" setup_shell_aliases "$TMP/bin_cfg" "$TMP/cfg" 0 >/dev/null 2>&1
if grep -q "alias os-claude=.*--policy .* -- claude" "$TMP/test.bashrc" \
  && grep -q "alias os-codex=.*--policy .* -- codex" "$TMP/test.bashrc" \
  && grep -q "alias os-agy=.*--policy .* -- agy" "$TMP/test.bashrc" \
  && ! grep -q -- "--no-keep" "$TMP/test.bashrc" \
  && [ "$(grep -c "penguintech-openshell >>>" "$TMP/test.bashrc")" -eq 1 ]; then
  pass
else
  fail "shell aliases missing or duplicated"
fi

mkdir -p "$TMP/stubsvc"
printf '#!/bin/sh\nexit 1\n' > "$TMP/stubsvc/systemctl"
printf '#!/bin/sh\nexit 0\n' > "$TMP/stubsvc/launchctl"
chmod +x "$TMP/stubsvc/systemctl" "$TMP/stubsvc/launchctl"
OPENSHELL_SYSTEMD_DIR="$TMP/systemd" PATH="$TMP/stubsvc:$PATH" setup_service_linux "$TMP/cfg" "$TMP/bin_cfg" 0 >/dev/null 2>&1
OPENSHELL_LAUNCHD_DIR="$TMP/launchd" PATH="$TMP/stubsvc:$PATH" setup_service_darwin "$TMP/cfg" "$TMP/bin_cfg" 0 >/dev/null 2>&1
if [ -f "$TMP/systemd/openshell-gateway.service" ] \
  && [ -f "$TMP/systemd/openshell-cleanup.service" ] \
  && [ -f "$TMP/systemd/openshell-cleanup.timer" ] \
  && [ -f "$TMP/launchd/io.penguintech.openshell-gateway.plist" ] \
  && [ -f "$TMP/launchd/io.penguintech.openshell-cleanup.plist" ]; then
  pass
else
  fail "systemd unit/timer or launchd plist not generated"
fi

# 12. openshell-cleanup.sh cleans errored/stopped/old (>24h) sandboxes and preserves fresh ones.
CLEANUP_SCRIPT="$REPO_ROOT/scripts/openshell-cleanup.sh"
cat > "$TMP/fakebin/openshell" <<'EOF'
#!/usr/bin/env python3
import datetime, json, os, sys
log_path = os.environ["FAKE_OPENSHELL_LOG"]
args = sys.argv[1:]
if args[:2] == ["sandbox", "list"]:
    now = datetime.datetime.now(datetime.timezone.utc)
    def ts(hours=0, mins=0):
        return (now - datetime.timedelta(hours=hours, minutes=mins)).strftime("%Y-%m-%d %H:%M:%S")
    print(json.dumps([
        {"id": "1", "name": "sb-errored", "phase": "Error", "created_at": ts(mins=1)},
        {"id": "2", "name": "sb-stopped", "phase": "Stopped", "created_at": ts(mins=10)},
        {"id": "3", "name": "sb-stale",   "phase": "Ready",   "created_at": ts(hours=25)},
        {"id": "4", "name": "sb-fresh",   "phase": "Ready",   "created_at": ts(hours=2)},
    ]))
    sys.exit(0)
if args[:1] == ["sandbox"] and len(args) == 3 and args[1] in ("delete", "stop"):
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(f"{args[1]} {args[2]}\n")
    sys.exit(0)
sys.exit(1)
EOF
chmod +x "$TMP/fakebin/openshell"

# Dry-run should record nothing.
: > "$TMP/cleanup.log"
if FAKE_OPENSHELL_LOG="$TMP/cleanup.log" OPENSHELL_BIN="$TMP/fakebin/openshell" \
  bash "$CLEANUP_SCRIPT" --dry-run >"$TMP/cleanup_dry" 2>&1 \
  && [ ! -s "$TMP/cleanup.log" ] \
  && grep -q "cleaned=3 skipped=1" "$TMP/cleanup_dry"; then
  pass
else
  fail "openshell-cleanup --dry-run modified sandboxes or miscounted"
fi

# Default run: deletes sb-errored, sb-stopped, sb-stale; leaves sb-fresh.
: > "$TMP/cleanup.log"
if FAKE_OPENSHELL_LOG="$TMP/cleanup.log" OPENSHELL_BIN="$TMP/fakebin/openshell" \
  bash "$CLEANUP_SCRIPT" >"$TMP/cleanup_run" 2>&1 \
  && grep -qx "delete sb-errored" "$TMP/cleanup.log" \
  && grep -qx "delete sb-stopped" "$TMP/cleanup.log" \
  && grep -qx "delete sb-stale" "$TMP/cleanup.log" \
  && ! grep -q "sb-fresh" "$TMP/cleanup.log"; then
  pass
else
  fail "openshell-cleanup default delete behavior incorrect"
fi

# --action stop: deletes errored/stopped, stops stale running sandbox.
: > "$TMP/cleanup.log"
if FAKE_OPENSHELL_LOG="$TMP/cleanup.log" OPENSHELL_BIN="$TMP/fakebin/openshell" \
  bash "$CLEANUP_SCRIPT" --action stop >"$TMP/cleanup_stop" 2>&1 \
  && grep -qx "delete sb-errored" "$TMP/cleanup.log" \
  && grep -qx "delete sb-stopped" "$TMP/cleanup.log" \
  && grep -qx "stop sb-stale" "$TMP/cleanup.log" \
  && ! grep -q "sb-fresh" "$TMP/cleanup.log"; then
  pass
else
  fail "openshell-cleanup --action stop behavior incorrect"
fi

echo "setup-openshell tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ] && [ "$PASS" -ge 22 ] || exit 1
