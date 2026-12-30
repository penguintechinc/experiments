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
if [ -f "$TMP/cfg/agent-policy.yaml" ] && [ -f "$TMP/cfg/gateway.toml" ] && [ -f "$TMP/cfg/buildkitd.toml" ] \
  && [ -x "$TMP/bin_cfg/openshell-keychain-env" ] && [ -x "$TMP/bin_cfg/openshell-buildkitd" ] \
  && [ -x "$TMP/bin_cfg/openshell-cleanup" ] \
  && [ -x "$TMP/bin_cfg/openshell-wrap-claude" ] && [ -x "$TMP/bin_cfg/openshell-wrap-codex" ] && [ -x "$TMP/bin_cfg/openshell-wrap-agy" ] && [ -x "$TMP/bin_cfg/openshell-wrap-opencode" ] \
  && grep -q -- '--env "HOME=/sandbox"' "$TMP/bin_cfg/openshell-wrap-claude" \
  && grep -q -- '--env "HOME=/sandbox"' "$TMP/bin_cfg/openshell-wrap-codex" \
  && grep -q -- '--env "HOME=/sandbox"' "$TMP/bin_cfg/openshell-wrap-agy" \
  && grep -q -- '--env "HOME=/sandbox"' "$TMP/bin_cfg/openshell-wrap-opencode" \
  && grep -qF -- '--env "SANDBOX_WORKDIR=${_pwd}"' "$TMP/bin_cfg/openshell-wrap-agy"; then
  pass
else
  fail "default configs, keychain helper, buildkit launcher, or agent wrappers not installed"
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

if awk '/^  kubernetes:/{f=1} /^  [a-z_]+:/ && !/^  kubernetes:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q '\*.k8s.ondigitalocean.com' \
  && awk '/^  kubernetes:/{f=1} /^  [a-z_]+:/ && !/^  kubernetes:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q '192\.168\.8\.41' \
  && awk '/^  kubernetes:/{f=1} /^  [a-z_]+:/ && !/^  kubernetes:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q '/usr/local/bin/kubectl' \
  && awk '/^  kubernetes:/{f=1} /^  [a-z_]+:/ && !/^  kubernetes:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q '/usr/local/bin/helm' \
  && awk '/^  digitalocean:/{f=1} /^  [a-z_]+:/ && !/^  digitalocean:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q 'api.digitalocean.com' \
  && awk '/^  digitalocean:/{f=1} /^  [a-z_]+:/ && !/^  digitalocean:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q '/usr/local/bin/doctl' \
  && awk '/^  github:/{f=1} /^  [a-z_]+:/ && !/^  github:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q 'ghcr.io' \
  && awk '/^  github:/{f=1} /^  [a-z_]+:/ && !/^  github:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q '/usr/local/bin/helm'; then
  pass
else
  fail "agent-policy.yaml missing kubernetes, digitalocean, or github helm policy entries"
fi

# Existing policy and buildkitd.toml must not be overwritten when force=0.
echo "# custom-user-edit" >> "$TMP/cfg/agent-policy.yaml"
echo "# custom-bk-edit" >> "$TMP/cfg/buildkitd.toml"
install_default_config "$REPO_ROOT" "$TMP/cfg" "$TMP/bin_cfg" 0 0 >/dev/null 2>&1
if grep -q '# custom-user-edit' "$TMP/cfg/agent-policy.yaml"; then
  pass
else
  fail "existing agent-policy.yaml was overwritten without --force-config"
fi
if grep -q '# custom-bk-edit' "$TMP/cfg/buildkitd.toml"; then
  pass
else
  fail "existing buildkitd.toml was overwritten without --force-config"
fi

# BuildKit host endpoint is opt-in only: the default policy must NOT allow host.openshell.internal:1234
# (a build RUN step runs with internet egress via slirp4netns, bypassing sandbox egress policy).
if ! grep -q '^  buildkit:' "$TMP/cfg/agent-policy.yaml" \
  && ! grep -q 'port: 1234' "$TMP/cfg/agent-policy.yaml" \
  && awk '/^  github:/{f=1} /^  [a-z_]+:/ && !/^  github:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q '/usr/local/bin/docker-buildx' \
  && awk '/^  github:/{f=1} /^  [a-z_]+:/ && !/^  github:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q '/usr/local/libexec/buildctl'; then
  pass
else
  fail "default agent-policy.yaml allows BuildKit endpoint (must be opt-in) or lost github buildx/buildctl entries"
fi

if grep -q '^- /home$' <(sed 's/^[[:space:]]*//' "$TMP/cfg/agent-policy.yaml") \
  && grep -q '^- /etc/agentic-assistant$' <(sed 's/^[[:space:]]*//' "$TMP/cfg/agent-policy.yaml") \
  && awk '/^  aa_edge:/{f=1} /^  [a-z_]+:/ && !/^  aa_edge:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q 'host.openshell.internal' \
  && awk '/^  aa_edge:/{f=1} /^  [a-z_]+:/ && !/^  aa_edge:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q '3848' \
  && awk '/^  aa_edge:/{f=1} /^  [a-z_]+:/ && !/^  aa_edge:/{f=0} f' "$TMP/cfg/agent-policy.yaml" | grep -q '/usr/local/bin/aia'; then
  pass
else
  fail "agent-policy.yaml missing /home, /etc/agentic-assistant, or aa_edge policy entries"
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
  && grep -q "MemoryMax=32G" "$TMP/systemd/openshell-gateway.service" \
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
if [ -f "$TMP/systemd/openshell-buildkitd.service" ] \
  && grep -q '^Delegate=yes$' "$TMP/systemd/openshell-buildkitd.service" \
  && grep -q 'openshell-buildkitd' "$TMP/systemd/openshell-buildkitd.service"; then
  pass
else
  fail "openshell-buildkitd.service missing or invalid"
fi

# 12. Keychain helper default KEYS_CSV and generated keys.env include DIGITALOCEAN_ACCESS_TOKEN.
if grep -q 'KEYS_CSV=.*DIGITALOCEAN_ACCESS_TOKEN' "$KEYCHAIN_SCRIPT" \
  && grep -q 'DIGITALOCEAN_ACCESS_TOKEN' "$TMP/cfg/keys.env"; then
  pass
else
  fail "DIGITALOCEAN_ACCESS_TOKEN missing from openshell-keychain-env.sh default or keys.env"
fi

# 13-15. Wrapper kubeconfig sync (fallback + scoped override + symlink) and DIGITALOCEAN_ACCESS_TOKEN --env-from.
mkdir -p "$TMP/fakehome/.gemini" "$TMP/fakehome/.kube" "$TMP/fakehome/.config/openshell" "$TMP/wrapcfg" "$TMP/wrapbin"
printf 'host-kube-fallback\n' > "$TMP/fakehome/.kube/config"
cat > "$TMP/fakebin/openshell-cap" <<'EOF'
#!/bin/sh
printf '%s\n' "$@" > "$OPENSHELL_CAP_ARGS"
printf '%s' "${DIGITALOCEAN_ACCESS_TOKEN:-}" > "$OPENSHELL_CAP_DO"
EOF
chmod +x "$TMP/fakebin/openshell-cap"
install_default_config "$REPO_ROOT" "$TMP/wrapcfg" "$TMP/wrapbin" 0 0 >/dev/null 2>&1

# 13. No ambient ~/.kube/config fallback: nothing copied into the agent dir, no KUBECONFIG env.
HOME="$TMP/fakehome" XDG_CONFIG_HOME="$TMP/fakehome/.config" XDG_DATA_HOME="$TMP/fakehome/.local/share" \
  OPENSHELL_CONFIG_DIR="$TMP/fakehome/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
  OPENSHELL_KEYS_FILE="$TMP/fakehome/.config/openshell/keys.env" \
  OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$TMP/wrap_args_fb.txt" OPENSHELL_CAP_DO="$TMP/wrap_do_fb.txt" \
  GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="" \
  bash "$TMP/wrapbin/openshell-wrap-agy" >/dev/null 2>&1
if [ ! -e "$TMP/fakehome/.gemini/kube/config" ] \
  && [ -s "$TMP/wrap_args_fb.txt" ] \
  && ! grep -q '^KUBECONFIG=' "$TMP/wrap_args_fb.txt"; then
  pass
else
  fail "wrapper copied ambient ~/.kube/config into the sandbox or set KUBECONFIG without a scoped kubeconfig"
fi

# 14. Scoped ~/.config/openshell/kubeconfig takes precedence over ~/.kube/config.
printf 'scoped-openshell-kube\n' > "$TMP/fakehome/.config/openshell/kubeconfig"
HOME="$TMP/fakehome" XDG_CONFIG_HOME="$TMP/fakehome/.config" XDG_DATA_HOME="$TMP/fakehome/.local/share" \
  OPENSHELL_CONFIG_DIR="$TMP/fakehome/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
  OPENSHELL_KEYS_FILE="$TMP/fakehome/.config/openshell/keys.env" \
  OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$TMP/wrap_args_sc.txt" OPENSHELL_CAP_DO="$TMP/wrap_do_sc.txt" \
  GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="" \
  bash "$TMP/wrapbin/openshell-wrap-agy" >/dev/null 2>&1
if [ -f "$TMP/fakehome/.gemini/kube/config" ] \
  && [ "$(stat -c '%a' "$TMP/fakehome/.gemini/kube/config" 2>/dev/null || stat -f '%Lp' "$TMP/fakehome/.gemini/kube/config")" = "600" ] \
  && grep -qx "scoped-openshell-kube" "$TMP/fakehome/.gemini/kube/config"; then
  pass
else
  fail "wrapper scoped kubeconfig override did not take precedence"
fi

# 15. DIGITALOCEAN_ACCESS_TOKEN injected via --env-from without appearing in argv/stdout/stderr.
HOME="$TMP/fakehome" XDG_CONFIG_HOME="$TMP/fakehome/.config" XDG_DATA_HOME="$TMP/fakehome/.local/share" \
  OPENSHELL_CONFIG_DIR="$TMP/fakehome/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
  OPENSHELL_KEYS_FILE="$TMP/fakehome/.config/openshell/keys.env" \
  OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$TMP/wrap_args_do.txt" OPENSHELL_CAP_DO="$TMP/wrap_do_do.txt" \
  GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="dop_v1_test_secret_token" \
  bash "$TMP/wrapbin/openshell-wrap-agy" >"$TMP/wrap_do_out.txt" 2>"$TMP/wrap_do_err.txt"
if grep -qx -- "--env-from" "$TMP/wrap_args_do.txt" \
  && grep -qx "DIGITALOCEAN_ACCESS_TOKEN" "$TMP/wrap_args_do.txt" \
  && [ "$(cat "$TMP/wrap_do_do.txt")" = "dop_v1_test_secret_token" ] \
  && ! grep -q "dop_v1_test_secret_token" "$TMP/wrap_args_do.txt" "$TMP/wrap_do_out.txt" "$TMP/wrap_do_err.txt"; then
  pass
else
  fail "wrapper DIGITALOCEAN_ACCESS_TOKEN --env-from injection failed or leaked token"
fi

# 16. BuildKit mTLS PKI generation, verification, permissions, and idempotency.
BK_TLS="$TMP/bk-tls"
OPENSHELL_BUILDKIT_TLS_DIR="$BK_TLS" setup_buildkit_tls 0 >/dev/null 2>&1
if [ -f "$BK_TLS/ca.pem" ] && [ -f "$BK_TLS/ca-key.pem" ] \
  && [ -f "$BK_TLS/server-cert.pem" ] && [ -f "$BK_TLS/server-key.pem" ] \
  && [ -f "$BK_TLS/client/ca.pem" ] && [ -f "$BK_TLS/client/cert.pem" ] && [ -f "$BK_TLS/client/key.pem" ] \
  && openssl verify -CAfile "$BK_TLS/ca.pem" "$BK_TLS/server-cert.pem" "$BK_TLS/client/cert.pem" >/dev/null 2>&1 \
  && openssl x509 -in "$BK_TLS/server-cert.pem" -noout -ext subjectAltName | grep -q 'DNS:host.openshell.internal' \
  && [ "$(stat -c '%a' "$BK_TLS/ca-key.pem" 2>/dev/null || stat -f '%Lp' "$BK_TLS/ca-key.pem")" = "600" ] \
  && [ "$(stat -c '%a' "$BK_TLS/server-key.pem" 2>/dev/null || stat -f '%Lp' "$BK_TLS/server-key.pem")" = "600" ] \
  && [ "$(stat -c '%a' "$BK_TLS/client/key.pem" 2>/dev/null || stat -f '%Lp' "$BK_TLS/client/key.pem")" = "600" ]; then
  pass
else
  fail "setup_buildkit_tls failed cert generation, SAN, verify, or key permissions check"
fi
bk_cert_before="$(sha256sum "$BK_TLS/server-cert.pem" | cut -d' ' -f1)"
OPENSHELL_BUILDKIT_TLS_DIR="$BK_TLS" setup_buildkit_tls 0 >/dev/null 2>&1
bk_cert_after="$(sha256sum "$BK_TLS/server-cert.pem" | cut -d' ' -f1)"
if [ "$bk_cert_before" = "$bk_cert_after" ]; then
  pass
else
  fail "setup_buildkit_tls overwrote existing PKI"
fi

# 17. Wrapper BuildKit client cert sync (no CA/server keys), buildx config, env, symlinks, <=3 mounts.
HOME="$TMP/fakehome" XDG_CONFIG_HOME="$TMP/fakehome/.config" XDG_DATA_HOME="$TMP/fakehome/.local/share" \
  OPENSHELL_CONFIG_DIR="$TMP/fakehome/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
  OPENSHELL_KEYS_FILE="$TMP/fakehome/.config/openshell/keys.env" \
  OPENSHELL_BUILDKIT=1 OPENSHELL_BUILDKIT_TLS_DIR="$BK_TLS" \
  OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$TMP/wrap_args_bk.txt" OPENSHELL_CAP_DO="$TMP/wrap_do_bk.txt" \
  GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="" \
  bash "$TMP/wrapbin/openshell-wrap-agy" >/dev/null 2>&1
bk_drv_json="$(awk 'prev=="--driver-config-json"{print; exit} {prev=$0}' "$TMP/wrap_args_bk.txt")"
bk_mount_count="$(printf '%s' "$bk_drv_json" | grep -o '"type":"bind"' | wc -l | tr -d ' ')"
if [ -f "$TMP/fakehome/.gemini/buildkit/ca.pem" ] \
  && [ -f "$TMP/fakehome/.gemini/buildkit/cert.pem" ] \
  && [ -f "$TMP/fakehome/.gemini/buildkit/key.pem" ] \
  && [ "$(stat -c '%a' "$TMP/fakehome/.gemini/buildkit/key.pem" 2>/dev/null || stat -f '%Lp' "$TMP/fakehome/.gemini/buildkit/key.pem")" = "600" ] \
  && [ ! -e "$TMP/fakehome/.gemini/buildkit/ca-key.pem" ] \
  && [ ! -e "$TMP/fakehome/.gemini/buildkit/server-key.pem" ] \
  && [ -f "$TMP/fakehome/.gemini/docker/buildx/current" ] \
  && grep -q '"Name":"openshell-remote"' "$TMP/fakehome/.gemini/docker/buildx/current" \
  && grep -q 'tcp://host.openshell.internal:1234' "$TMP/fakehome/.gemini/docker/buildx/instances/openshell-remote" \
  && grep -q '/sandbox/.buildkit/ca.pem' "$TMP/fakehome/.gemini/docker/buildx/instances/openshell-remote" \
  && grep -q '/sandbox/.buildkit/cert.pem' "$TMP/fakehome/.gemini/docker/buildx/instances/openshell-remote" \
  && grep -q '/sandbox/.buildkit/key.pem' "$TMP/fakehome/.gemini/docker/buildx/instances/openshell-remote" \
  && grep -qx "BUILDKIT_HOST=tcp://host.openshell.internal:1234" "$TMP/wrap_args_bk.txt" \
  && grep -qx "DOCKER_CONFIG=/sandbox/.docker" "$TMP/wrap_args_bk.txt" \
  && grep -qx "BUILDX_BUILDER=openshell-remote" "$TMP/wrap_args_bk.txt" \
  && grep -qF 'ln -sfn "/sandbox/.gemini/buildkit/ca.pem" /sandbox/.buildkit/ca.pem' "$TMP/wrap_args_bk.txt" \
  && grep -qF 'ln -sfn "/sandbox/.gemini/docker/buildx/instances/openshell-remote" /sandbox/.docker/buildx/instances/openshell-remote' "$TMP/wrap_args_bk.txt" \
  && [ "$bk_mount_count" -le 3 ]; then
  pass
else
  fail "wrapper BuildKit sync, env, symlinks, CA/server key exclusion, or <=3 mount limit failed"
fi

# 18. Custom OPENSHELL_BUILDKIT_PORT propagates to BUILDKIT_HOST and buildx instance.
HOME="$TMP/fakehome" XDG_CONFIG_HOME="$TMP/fakehome/.config" XDG_DATA_HOME="$TMP/fakehome/.local/share" \
  OPENSHELL_CONFIG_DIR="$TMP/fakehome/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
  OPENSHELL_KEYS_FILE="$TMP/fakehome/.config/openshell/keys.env" \
  OPENSHELL_BUILDKIT=1 OPENSHELL_BUILDKIT_TLS_DIR="$BK_TLS" OPENSHELL_BUILDKIT_PORT="2345" \
  OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$TMP/wrap_args_bk_port.txt" OPENSHELL_CAP_DO="$TMP/wrap_do_bk_port.txt" \
  GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="" \
  bash "$TMP/wrapbin/openshell-wrap-agy" >/dev/null 2>&1
if grep -qx "BUILDKIT_HOST=tcp://host.openshell.internal:2345" "$TMP/wrap_args_bk_port.txt" \
  && grep -q 'tcp://host.openshell.internal:2345' "$TMP/fakehome/.gemini/docker/buildx/instances/openshell-remote"; then
  pass
else
  fail "OPENSHELL_BUILDKIT_PORT=2345 did not propagate to BUILDKIT_HOST and buildx config"
fi

# 19. OPENSHELL_BUILDKIT=none disables BuildKit env vars.
HOME="$TMP/fakehome" XDG_CONFIG_HOME="$TMP/fakehome/.config" XDG_DATA_HOME="$TMP/fakehome/.local/share" \
  OPENSHELL_CONFIG_DIR="$TMP/fakehome/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
  OPENSHELL_KEYS_FILE="$TMP/fakehome/.config/openshell/keys.env" \
  OPENSHELL_BUILDKIT_TLS_DIR="$BK_TLS" OPENSHELL_BUILDKIT="none" \
  OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$TMP/wrap_args_bk_off.txt" OPENSHELL_CAP_DO="$TMP/wrap_do_bk_off.txt" \
  GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="" \
  bash "$TMP/wrapbin/openshell-wrap-agy" >/dev/null 2>&1
if ! grep -q '^BUILDKIT_HOST=' "$TMP/wrap_args_bk_off.txt" \
  && ! grep -q '^DOCKER_CONFIG=' "$TMP/wrap_args_bk_off.txt" \
  && ! grep -q '^BUILDX_BUILDER=' "$TMP/wrap_args_bk_off.txt"; then
  pass
else
  fail "OPENSHELL_BUILDKIT=none did not omit BUILDKIT_HOST, DOCKER_CONFIG, and BUILDX_BUILDER"
fi

# 20. openshell-buildkitd.sh argument forwarding, missing TLS failure, and missing slirp4netns/pasta failure.
BKD_SCRIPT="$REPO_ROOT/scripts/openshell-buildkitd.sh"
mkdir -p "$TMP/bk_stubs" "$TMP/bk_nonet" "$TMP/bk_cfg" "$TMP/bk_state"
cp "$REPO_ROOT/config/openshell/buildkitd.toml" "$TMP/bk_cfg/buildkitd.toml"
cat > "$TMP/bk_stubs/rootlesskit" <<'EOF'
#!/bin/sh
printf '%s\n' "$@" > "$BK_CAP_ARGS"
EOF
printf '#!/bin/sh\nexit 0\n' > "$TMP/bk_stubs/slirp4netns"
printf '#!/bin/sh\nexit 0\n' > "$TMP/bk_stubs/buildkitd"
chmod +x "$TMP/bk_stubs/rootlesskit" "$TMP/bk_stubs/slirp4netns" "$TMP/bk_stubs/buildkitd"
if PATH="$TMP/bk_stubs:$PATH" BK_CAP_ARGS="$TMP/bkd_args.txt" \
  OPENSHELL_CONFIG_DIR="$TMP/bk_cfg" OPENSHELL_BUILDKIT_TLS_DIR="$BK_TLS" \
  OPENSHELL_BUILDKIT_STATE_DIR="$TMP/bk_state" OPENSHELL_BUILDKIT_LIBEXEC_DIR="$TMP/bk_empty_libexec" \
  bash "$BKD_SCRIPT" >/dev/null 2>&1 \
  && grep -qx -- '--net=slirp4netns' "$TMP/bkd_args.txt" \
  && grep -qx -- '--copy-up=/etc' "$TMP/bkd_args.txt" \
  && grep -qx -- '--disable-host-loopback' "$TMP/bkd_args.txt" \
  && grep -qx -- '--port-driver=builtin' "$TMP/bkd_args.txt" \
  && grep -qx '127.0.0.1:1234:1234/tcp4' "$TMP/bkd_args.txt" \
  && grep -qx -- '--rootless' "$TMP/bkd_args.txt" \
  && grep -qx 'tcp://127.0.0.1:1234' "$TMP/bkd_args.txt" \
  && grep -qx -- '--tlscacert' "$TMP/bkd_args.txt" \
  && grep -qx -- '--tlscert' "$TMP/bkd_args.txt" \
  && grep -qx -- '--tlskey' "$TMP/bkd_args.txt"; then
  pass
else
  fail "openshell-buildkitd.sh did not pass expected rootlesskit/buildkitd args"
fi

if PATH="$TMP/bk_stubs:$PATH" \
  OPENSHELL_CONFIG_DIR="$TMP/bk_cfg" OPENSHELL_BUILDKIT_TLS_DIR="$TMP/bk_missing_tls" \
  OPENSHELL_BUILDKIT_STATE_DIR="$TMP/bk_state" OPENSHELL_BUILDKIT_LIBEXEC_DIR="$TMP/bk_empty_libexec" \
  bash "$BKD_SCRIPT" >"$TMP/bkd_notls.out" 2>&1; then
  fail "openshell-buildkitd.sh succeeded with missing TLS certs"
else
  grep -q "missing required readable file" "$TMP/bkd_notls.out" && pass || fail "missing TLS error not descriptive"
fi

cp "$TMP/bk_stubs/rootlesskit" "$TMP/bk_stubs/buildkitd" "$TMP/bk_nonet/"
ln -sfn "$(command -v mkdir)" "$TMP/bk_nonet/mkdir"
ln -sfn "$(command -v chmod)" "$TMP/bk_nonet/chmod"
if PATH="$TMP/bk_nonet" \
  OPENSHELL_CONFIG_DIR="$TMP/bk_cfg" OPENSHELL_BUILDKIT_TLS_DIR="$BK_TLS" \
  OPENSHELL_BUILDKIT_STATE_DIR="$TMP/bk_state" OPENSHELL_BUILDKIT_LIBEXEC_DIR="$TMP/bk_empty_libexec" \
  OPENSHELL_BUILDKIT_ALLOW_HOST_NET="" \
  "$BASH" "$BKD_SCRIPT" >"$TMP/bkd_nonet.out" 2>&1; then
  fail "openshell-buildkitd.sh succeeded without slirp4netns/pasta"
else
  grep -q "neither slirp4netns nor pasta found" "$TMP/bkd_nonet.out" && pass || fail "missing slirp4netns/pasta error not descriptive"
fi

# 21. setup-buildkit-host.sh --help, --dry-run, bad checksum, and matching checksum extraction.
BK_SETUP_SCRIPT="$REPO_ROOT/scripts/setup-buildkit-host.sh"
if bash "$BK_SETUP_SCRIPT" --help >"$TMP/bk_help.txt" 2>&1 && grep -q "setup-buildkit-host.sh" "$TMP/bk_help.txt"; then
  pass
else
  fail "setup-buildkit-host.sh --help failed"
fi

if OPENSHELL_BUILDKIT_LIBEXEC_DIR="$TMP/bk_dry_libexec" OPENSHELL_BUILDKIT_TLS_DIR="$TMP/bk_dry_tls" \
  OPENSHELL_CONFIG_DIR="$TMP/bk_dry_cfg" OPENSHELL_INSTALL_DIR="$TMP/bk_dry_bin" \
  bash -c 'uname() { if [ "$1" = -s ]; then echo Linux; else echo x86_64; fi; }; export -f uname; exec bash "$0" --dry-run' \
  "$BK_SETUP_SCRIPT" >"$TMP/bk_dry.txt" 2>&1 \
  && [ ! -e "$TMP/bk_dry_libexec" ] && [ ! -e "$TMP/bk_dry_tls" ] && grep -q '\[dry-run\]' "$TMP/bk_dry.txt"; then
  pass
else
  fail "setup-buildkit-host.sh --dry-run failed or modified dest"
fi

mkdir -p "$TMP/bk_assets/bin"
for b in buildkitd buildctl buildkit-runc; do
  printf '#!/bin/sh\necho %s-fake\n' "$b" > "$TMP/bk_assets/bin/$b"
  chmod +x "$TMP/bk_assets/bin/$b"
done
tar -czf "$TMP/bk_assets/buildkit-v0.35.2.linux-amd64.tar.gz" -C "$TMP/bk_assets" bin
if OPENSHELL_BUILDKIT_ASSET_DIR="$TMP/bk_assets" OPENSHELL_BUILDKIT_LIBEXEC_DIR="$TMP/bk_bad_libexec" \
  OPENSHELL_BUILDKIT_TLS_DIR="$TMP/bk_bad_tls" OPENSHELL_CONFIG_DIR="$TMP/bk_bad_cfg" OPENSHELL_INSTALL_DIR="$TMP/bk_bad_bin" \
  bash -c 'uname() { if [ "$1" = -s ]; then echo Linux; else echo x86_64; fi; }; export -f uname; exec bash "$0" --skip-service' \
  "$BK_SETUP_SCRIPT" >"$TMP/bk_bad.out" 2>&1; then
  fail "setup-buildkit-host.sh accepted wrong BuildKit checksum"
else
  grep -q "CHECKSUM MISMATCH" "$TMP/bk_bad.out" && [ ! -e "$TMP/bk_bad_libexec/buildkitd" ] && pass || fail "bad BuildKit checksum not rejected cleanly"
fi

bk_good_sha="$(sha256sum "$TMP/bk_assets/buildkit-v0.35.2.linux-amd64.tar.gz" | cut -d' ' -f1)"
if (
  # shellcheck disable=SC1090
  . "$BK_SETUP_SCRIPT"
  verify_and_extract_buildkit "$TMP/bk_assets/buildkit-v0.35.2.linux-amd64.tar.gz" "$bk_good_sha" "$TMP/bk_good_libexec" >/dev/null 2>&1
) && [ -x "$TMP/bk_good_libexec/buildkitd" ] && [ -x "$TMP/bk_good_libexec/buildctl" ] && [ -x "$TMP/bk_good_libexec/buildkit-runc" ]; then
  pass
else
  fail "verify_and_extract_buildkit failed for matching checksum"
fi

# 22. openshell-wrap-agy rewrites Orca chat session host paths, mounts $PWD at $PWD, and drops unmounted log flags.
_cur_pwd="$(pwd -P)"
HOME="$TMP/fakehome" XDG_CONFIG_HOME="$TMP/fakehome/.config" XDG_DATA_HOME="$TMP/fakehome/.local/share" \
  OPENSHELL_CONFIG_DIR="$TMP/fakehome/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
  OPENSHELL_KEYS_FILE="$TMP/fakehome/.config/openshell/keys.env" \
  OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$TMP/wrap_args_orca_chat.txt" OPENSHELL_CAP_DO="$TMP/wrap_do_orca_chat.txt" \
  GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="" \
  bash "$TMP/wrapbin/openshell-wrap-agy" acp \
    --gemini-dir "$TMP/fakehome/.gemini" \
    --app-data-dir "../.config/orca/agy-sessions/deadbeef" \
    --log-file "/home/example-host/.config/orca/acp.log" \
    --log_file "/home/example-host/.config/orca/acp2.log" \
    --log-dir "/home/example-host/.config/orca/logs" \
    --add-dir "$_cur_pwd" \
    --add-dir "$TMP/fakehome/.gemini" >/dev/null 2>&1
if awk 'prev=="--gemini-dir"{print; exit} {prev=$0}' "$TMP/wrap_args_orca_chat.txt" | grep -qx '/sandbox/.gemini' \
  && awk 'prev=="--app-data-dir"{print; exit} {prev=$0}' "$TMP/wrap_args_orca_chat.txt" | grep -qx 'antigravity-cli' \
  && awk 'prev=="--add-dir"{print} {prev=$0}' "$TMP/wrap_args_orca_chat.txt" | grep -qxF "$_cur_pwd" \
  && awk 'prev=="--add-dir"{print} {prev=$0}' "$TMP/wrap_args_orca_chat.txt" | grep -qx '/sandbox/.gemini' \
  && grep -qx "HOME=/sandbox" "$TMP/wrap_args_orca_chat.txt" \
  && grep -qxF "SANDBOX_WORKDIR=${_cur_pwd}" "$TMP/wrap_args_orca_chat.txt" \
  && grep -qF "\"target\":\"${_cur_pwd}\"" "$TMP/wrap_args_orca_chat.txt" \
  && grep -qF 'ln -sfn "$SANDBOX_WORKDIR" /workspace/project' "$TMP/wrap_args_orca_chat.txt" \
  && ! grep -q '\.\./\.config/orca' "$TMP/wrap_args_orca_chat.txt" \
  && ! grep -q 'acp\.log' "$TMP/wrap_args_orca_chat.txt" \
  && ! grep -q 'acp2\.log' "$TMP/wrap_args_orca_chat.txt" \
  && ! grep -q -- '--log-file' "$TMP/wrap_args_orca_chat.txt" \
  && ! grep -q -- '--log_file' "$TMP/wrap_args_orca_chat.txt" \
  && ! grep -q -- '--log-dir' "$TMP/wrap_args_orca_chat.txt" \
  && ! awk 'seen_sep{print} $0=="--"{seen_sep=1}' "$TMP/wrap_args_orca_chat.txt" | grep -qF "/home/example-host"; then
  pass
else
  fail "openshell-wrap-agy did not rewrite Orca chat session args, mount \$PWD at \$PWD, or drop unmounted log flags"
fi

# 23. openshell-wrap-agy handles = syntax, safe relative --app-data-dir, mounted --log-file/--log-dir, and post--- passthrough.
HOME="$TMP/fakehome" XDG_CONFIG_HOME="$TMP/fakehome/.config" XDG_DATA_HOME="$TMP/fakehome/.local/share" \
  OPENSHELL_CONFIG_DIR="$TMP/fakehome/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
  OPENSHELL_KEYS_FILE="$TMP/fakehome/.config/openshell/keys.env" \
  OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$TMP/wrap_args_orca_disc.txt" OPENSHELL_CAP_DO="$TMP/wrap_do_orca_disc.txt" \
  GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="" \
  bash "$TMP/wrapbin/openshell-wrap-agy" acp \
    --gemini-dir="$TMP/fakehome/.config/orca/acp-listing-sessions/antigravity/agy-discovery/run-1/agy-home" \
    --app-data-dir=antigravity-cli \
    --log-file="$TMP/fakehome/.gemini/antigravity-cli/log/test.log" \
    --log-dir="${_cur_pwd}/logs" \
    -- --gemini-dir /literal/after/sep >/dev/null 2>&1
if grep -qx -- '--gemini-dir=/sandbox/.gemini' "$TMP/wrap_args_orca_disc.txt" \
  && grep -qx -- '--app-data-dir=antigravity-cli' "$TMP/wrap_args_orca_disc.txt" \
  && grep -qx -- '--log-file=/sandbox/.gemini/antigravity-cli/log/test.log' "$TMP/wrap_args_orca_disc.txt" \
  && grep -qxF -- "--log-dir=${_cur_pwd}/logs" "$TMP/wrap_args_orca_disc.txt" \
  && grep -qx '/literal/after/sep' "$TMP/wrap_args_orca_disc.txt"; then
  pass
else
  fail "openshell-wrap-agy failed = syntax, mounted --log-file/--log-dir rewrite, or post--- passthrough"
fi

# 24. openshell-wrap-agy restores missing Orca-migrated conversation DB and brain dir without overwriting existing DB.
mkdir -p "$TMP/fakehome/.gemini/antigravity-cli/conversations" \
  "$TMP/fakehome/.config/orca/agy-sessions/slot1/conversations" \
  "$TMP/fakehome/.config/orca/agy-sessions/slot1/brain/migrated"
printf 'canonical' > "$TMP/fakehome/.gemini/antigravity-cli/conversations/existing.db"
printf 'stale' > "$TMP/fakehome/.config/orca/agy-sessions/slot1/conversations/existing.db"
printf 'from-orca' > "$TMP/fakehome/.config/orca/agy-sessions/slot1/conversations/migrated.db"
printf 'note' > "$TMP/fakehome/.config/orca/agy-sessions/slot1/brain/migrated/note.txt"
HOME="$TMP/fakehome" XDG_CONFIG_HOME="$TMP/fakehome/.config" XDG_DATA_HOME="$TMP/fakehome/.local/share" \
  OPENSHELL_CONFIG_DIR="$TMP/fakehome/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
  OPENSHELL_KEYS_FILE="$TMP/fakehome/.config/openshell/keys.env" \
  OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$TMP/wrap_args_orca_sync.txt" OPENSHELL_CAP_DO="$TMP/wrap_do_orca_sync.txt" \
  GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="" \
  bash "$TMP/wrapbin/openshell-wrap-agy" acp \
    --gemini-dir "$TMP/fakehome/.gemini" \
    --app-data-dir "../.config/orca/agy-sessions/slot1" >/dev/null 2>&1
if [ "$(cat "$TMP/fakehome/.gemini/antigravity-cli/conversations/existing.db")" = "canonical" ] \
  && [ "$(cat "$TMP/fakehome/.gemini/antigravity-cli/conversations/migrated.db")" = "from-orca" ] \
  && [ "$(cat "$TMP/fakehome/.gemini/antigravity-cli/brain/migrated/note.txt")" = "note" ]; then
  pass
else
  fail "openshell-wrap-agy failed to restore missing Orca-migrated DB/brain without overwriting canonical DB"
fi

# 25. Dockerfile aligns sandbox user to UID/GID 1000:1000, installs make, copies edge CA, and policy allows /workspace.
if grep -qE '^[[:space:]]+make[[:space:]]+\\$' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'useradd -o -u 1000 -g 1000' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'chown -R 1000:1000 /workspace /sandbox' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'COPY etc-agentic-assistant/ /etc/agentic-assistant/' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q '^USER sandbox$' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q '^- /workspace$' <(sed 's/^[[:space:]]*//' "$REPO_ROOT/config/openshell/agent-policy.yaml"); then
  pass
else
  fail "Dockerfile UID/GID 1000 alignment, edge CA copy, or /workspace policy entry missing"
fi

# 26. build-openshell-image.sh stage_host_bin and stage_edge_ca stage allowed files without private keys.
IMG_BUILD_SCRIPT="$REPO_ROOT/scripts/build-openshell-image.sh"
mkdir -p "$TMP/img_path" "$TMP/img_fb" "$TMP/img_out/bin" "$TMP/img_out/etc" "$TMP/img_state/agentic-assistant/tls"
printf '#!/bin/sh\necho from-path\n' > "$TMP/img_path/demo-path-bin"
chmod 0755 "$TMP/img_path/demo-path-bin"
printf '#!/bin/sh\necho from-fb\n' > "$TMP/img_fb/demo-fb-bin"
chmod 0755 "$TMP/img_fb/demo-fb-bin"
printf 'PUBLIC-CA\n' > "$TMP/img_state/agentic-assistant/tls/edge-ca.pem"
printf 'PRIVATE-KEY\n' > "$TMP/img_state/agentic-assistant/tls/edge-key.pem"
if (
  # shellcheck disable=SC1090
  . "$IMG_BUILD_SCRIPT"
  PATH="$TMP/img_path:$PATH" stage_host_bin demo-path-bin "$TMP/img_out/bin" >/dev/null 2>&1
  stage_host_bin demo-fb-bin "$TMP/img_out/bin" "$TMP/img_fb/demo-fb-bin" >/dev/null 2>&1
  stage_host_bin missing-demo-bin "$TMP/img_out/bin" "$TMP/img_fb/nope" >/dev/null 2>&1
  AA_EDGE_TLS_CA="" XDG_STATE_HOME="$TMP/img_state" stage_edge_ca "$TMP/img_out/etc" >/dev/null 2>&1
) && [ -x "$TMP/img_out/bin/demo-path-bin" ] \
  && [ "$(stat -c '%a' "$TMP/img_out/bin/demo-path-bin" 2>/dev/null || stat -f '%Lp' "$TMP/img_out/bin/demo-path-bin")" = "755" ] \
  && [ -x "$TMP/img_out/bin/demo-fb-bin" ] \
  && [ ! -e "$TMP/img_out/bin/missing-demo-bin" ] \
  && [ -f "$TMP/img_out/etc/edge-ca.pem" ] \
  && [ "$(stat -c '%a' "$TMP/img_out/etc/edge-ca.pem" 2>/dev/null || stat -f '%Lp' "$TMP/img_out/etc/edge-ca.pem")" = "644" ] \
  && [ ! -e "$TMP/img_out/etc/edge-key.pem" ]; then
  pass
else
  fail "build-openshell-image.sh staging helpers failed or copied private key"
fi

# 27. build-openshell-image.sh filters macOS Mach-O and wrong-arch ELFs and prefers OPENSHELL_LINUX_BIN_DIR.
mkdir -p "$TMP/img_mac_path" "$TMP/img_linux_dir" "$TMP/img_arch_out"
python3 - "$TMP/img_mac_path/mock-bin" "$TMP/img_mac_path/mock-amd64" "$TMP/img_linux_dir/mock-bin" <<'PY'
import os, sys
macho_path, amd64_path, arm64_path = sys.argv[1:]
for path, data in [
    (macho_path, b"\xcf\xfa\xed\xfe" + b"\x00" * 32),
    (amd64_path, b"\x7fELF" + b"\x00" * 14 + b"\x3e\x00" + b"\x00" * 16),
    (arm64_path, b"\x7fELF" + b"\x00" * 14 + b"\xb7\x00" + b"\x00" * 16),
]:
    with open(path, "wb") as f:
        f.write(data)
    os.chmod(path, 0o755)
PY
if (
  # shellcheck disable=SC1090
  . "$IMG_BUILD_SCRIPT"
  OPENSHELL_TARGET_ARCH=arm64 PATH="$TMP/img_mac_path:$PATH" stage_host_bin mock-bin "$TMP/img_arch_out" >/dev/null 2>&1
  OPENSHELL_TARGET_ARCH=arm64 PATH="$TMP/img_mac_path:$PATH" stage_host_bin mock-amd64 "$TMP/img_arch_out" >/dev/null 2>&1
  [ ! -e "$TMP/img_arch_out/mock-bin" ] && [ ! -e "$TMP/img_arch_out/mock-amd64" ]
  OPENSHELL_TARGET_ARCH=arm64 OPENSHELL_LINUX_BIN_DIR="$TMP/img_linux_dir" PATH="$TMP/img_mac_path:$PATH" stage_host_bin mock-bin "$TMP/img_arch_out" >/dev/null 2>&1
  [ -x "$TMP/img_arch_out/mock-bin" ]
  is_linux_guest_executable "$TMP/img_arch_out/mock-bin" arm64
); then
  pass
else
  fail "build-openshell-image.sh failed Mach-O/wrong-arch filtering or OPENSHELL_LINUX_BIN_DIR staging"
fi

# 28. Apple Containerization CLI (container) is preferred on darwin across image build, BuildKit, and SearXNG.
mkdir -p "$TMP/darwin_bin" "$TMP/darwin_cfg"
cat > "$TMP/darwin_bin/container" <<'EOF'
#!/bin/sh
if [ "${1:-}" = "ls" ]; then
  exit 0
fi
printf '%s\n' "$@" > "$CONTAINER_CAP_ARGS"
EOF
printf '#!/bin/sh\nexit 1\n' > "$TMP/darwin_bin/docker"
printf '#!/bin/sh\nexit 1\n' > "$TMP/darwin_bin/curl"
chmod 0755 "$TMP/darwin_bin/container" "$TMP/darwin_bin/docker" "$TMP/darwin_bin/curl"
_bk_darwin_out="$TMP/bk_darwin.txt"
OPENSHELL_BUILDKIT_TLS_DIR="$TMP/bk_darwin_tls" OPENSHELL_CONFIG_DIR="$TMP/darwin_cfg" \
  OPENSHELL_INSTALL_DIR="$TMP/darwin_install" \
  bash -c 'uname() { if [ "$1" = -s ]; then echo Darwin; else echo arm64; fi; }; export -f uname; exec bash "$0" --dry-run' \
  "$BK_SETUP_SCRIPT" >"$_bk_darwin_out" 2>&1
_bk_container_block="$(awk '/container run -d --name openshell-buildkitd/{f=1} f{print} f && /server-key\.pem/{exit}' "$_bk_darwin_out")"
if (
  rt_darwin="$(PATH="$TMP/darwin_bin:$PATH" bash -c 'uname() { if [ "$1" = -s ]; then echo Darwin; else echo arm64; fi; }; export -f uname; . "$1"; detect_runtime' _ "$IMG_BUILD_SCRIPT")"
  [ "$rt_darwin" = "container" ]
) && [ -n "$_bk_container_block" ] \
  && ! printf '%s\n' "$_bk_container_block" | grep -qE -- '--restart|--security-opt' \
  && grep -q 'docker run -d --name openshell-buildkitd' "$_bk_darwin_out" \
  && PATH="$TMP/darwin_bin:$PATH" CONTAINER_CAP_ARGS="$TMP/searx_container_args.txt" bash -c \
    'uname() { if [ "$1" = -s ]; then echo Darwin; else echo arm64; fi; }; export -f uname; . "$1"; setup_searxng "$2" "$3" 0' \
    _ "$SCRIPT" "$REPO_ROOT" "$TMP/darwin_cfg" >/dev/null 2>&1 \
  && grep -qx 'run' "$TMP/searx_container_args.txt" \
  && grep -qx 'penguintech-searxng' "$TMP/searx_container_args.txt" \
  && ! grep -qx -- '--restart' "$TMP/searx_container_args.txt"; then
  pass
else
  fail "Apple container CLI preference failed for darwin image build, BuildKit instructions, or SearXNG"
fi

# 29. Bash 3.2 empty-"$@" guard in non-agy wrappers works with 0 args.
if grep -qF 'if [ "$#" -gt 0 ]; then' "$TMP/wrapbin/openshell-wrap-claude" \
  && grep -qF 'if [ "$#" -gt 0 ]; then' "$TMP/wrapbin/openshell-wrap-codex" \
  && grep -qF 'if [ "$#" -gt 0 ]; then' "$TMP/wrapbin/openshell-wrap-opencode" \
  && HOME="$TMP/fakehome" XDG_CONFIG_HOME="$TMP/fakehome/.config" XDG_DATA_HOME="$TMP/fakehome/.local/share" \
    OPENSHELL_CONFIG_DIR="$TMP/fakehome/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
    OPENSHELL_KEYS_FILE="$TMP/fakehome/.config/openshell/keys.env" \
    OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$TMP/wrap_args_claude0.txt" OPENSHELL_CAP_DO="$TMP/wrap_do_claude0.txt" \
    GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="" \
    bash "$TMP/wrapbin/openshell-wrap-claude" >/dev/null 2>&1 \
  && grep -qx "HOME=/sandbox" "$TMP/wrap_args_claude0.txt"; then
  pass
else
  fail "non-agy wrapper missing Bash 3.2 empty-\"\$@\" guard or failed with 0 args"
fi

# 30. Dockerfile includes security-auditor tools and pinned rustup, and agent-policy.yaml allows scanner/cargo egress.
if grep -q 'UV_TOOL_DIR=/usr/local/share/uv-tools' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'SEMGREP_SEND_METRICS=off' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'RUSTUP_HOME=/usr/local/rustup' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'RUST_VERSION=1.100.1' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'PATH="/usr/local/cargo/bin:${PATH}"' "$REPO_ROOT/config/openshell/Dockerfile" \
  && ! awk '/^ENV /{f=1} f{print} f && !/\\$/{f=0}' "$REPO_ROOT/config/openshell/Dockerfile" | grep -q 'CARGO_HOME=' \
  && grep -q 'rustup_sha=' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q -- '--component rustfmt' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q -- '--component clippy' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q '/usr/local/bin/${bin}' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q -- '--env SEMGREP_SEND_METRICS=off' "$TMP/bin_cfg/openshell-wrap-agy" \
  && grep -q -- '--env RUSTUP_HOME=/usr/local/rustup' "$TMP/bin_cfg/openshell-wrap-agy" \
  && grep -q '^mem_mib = 4096$' "$REPO_ROOT/config/openshell/gateway.toml" \
  && grep -q 'bandit==' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'checkov==' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'mypy==' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'pip-audit==' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'semgrep==' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'yamllint==' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'trufflehog_sha=' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'osv_scanner_sha=' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'zizmor_sha=' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'kube_score_sha=' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'kubesec_sha=' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'cargo_deny_sha=' "$REPO_ROOT/config/openshell/Dockerfile" \
  && grep -q 'cargo_audit_sha=' "$REPO_ROOT/config/openshell/Dockerfile" \
  && awk '/^  security_scanners:/{f=1} /^  [a-z_]+:/ && !/^  security_scanners:/{f=0} f' "$REPO_ROOT/config/openshell/agent-policy.yaml" | grep -q 'api.osv.dev' \
  && awk '/^  security_scanners:/{f=1} /^  [a-z_]+:/ && !/^  security_scanners:/{f=0} f' "$REPO_ROOT/config/openshell/agent-policy.yaml" | grep -q '/usr/local/bin/osv-scanner' \
  && awk '/^  security_scanners:/{f=1} /^  [a-z_]+:/ && !/^  security_scanners:/{f=0} f' "$REPO_ROOT/config/openshell/agent-policy.yaml" | grep -q '/usr/local/bin/trivy' \
  && awk '/^  github:/{f=1} /^  [a-z_]+:/ && !/^  github:/{f=0} f' "$REPO_ROOT/config/openshell/agent-policy.yaml" | grep -q '/usr/local/bin/trivy' \
  && awk '/^  github:/{f=1} /^  [a-z_]+:/ && !/^  github:/{f=0} f' "$REPO_ROOT/config/openshell/agent-policy.yaml" | grep -q '/usr/local/bin/cargo-deny' \
  && awk '/^  github:/{f=1} /^  [a-z_]+:/ && !/^  github:/{f=0} f' "$REPO_ROOT/config/openshell/agent-policy.yaml" | grep -q '/usr/local/bin/cargo-audit' \
  && awk '/^  package_registries:/{f=1} /^  [a-z_]+:/ && !/^  package_registries:/{f=0} f' "$REPO_ROOT/config/openshell/agent-policy.yaml" | grep -q 'index.crates.io' \
  && awk '/^  package_registries:/{f=1} /^  [a-z_]+:/ && !/^  package_registries:/{f=0} f' "$REPO_ROOT/config/openshell/agent-policy.yaml" | grep -q '/usr/local/bin/cargo' \
  && awk '/^  package_registries:/{f=1} /^  [a-z_]+:/ && !/^  package_registries:/{f=0} f' "$REPO_ROOT/config/openshell/agent-policy.yaml" | grep -q '/usr/local/cargo/bin/cargo' \
  && awk '/^  package_registries:/{f=1} /^  [a-z_]+:/ && !/^  package_registries:/{f=0} f' "$REPO_ROOT/config/openshell/agent-policy.yaml" | grep -q '/usr/local/rustup/toolchains/1.100.1-x86_64-unknown-linux-gnu/bin/cargo'; then
  pass
else
  fail "Dockerfile security-auditor tools / rustup or agent-policy.yaml scanner/cargo entries missing"
fi

# 31. BuildKit default OFF: no certs synced, no BUILDKIT_HOST/DOCKER_CONFIG/BUILDX_BUILDER, stale copies removed.
HOME_OFF="$TMP/home_off"
mkdir -p "$HOME_OFF/.gemini/buildkit" "$HOME_OFF/.gemini/docker/buildx/instances" "$HOME_OFF/.config/openshell"
printf 'stale-ca\n' > "$HOME_OFF/.gemini/buildkit/ca.pem"
printf 'stale-cert\n' > "$HOME_OFF/.gemini/buildkit/cert.pem"
printf 'stale-key\n' > "$HOME_OFF/.gemini/buildkit/key.pem"
printf '{"Name":"openshell-remote"}\n' > "$HOME_OFF/.gemini/docker/buildx/current"
printf 'stale-instance\n' > "$HOME_OFF/.gemini/docker/buildx/instances/openshell-remote"
env -u OPENSHELL_BUILDKIT HOME="$HOME_OFF" XDG_CONFIG_HOME="$HOME_OFF/.config" XDG_DATA_HOME="$HOME_OFF/.local/share" \
  OPENSHELL_CONFIG_DIR="$HOME_OFF/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
  OPENSHELL_KEYS_FILE="$HOME_OFF/.config/openshell/keys.env" OPENSHELL_BUILDKIT_TLS_DIR="$BK_TLS" \
  OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$TMP/wrap_args_off.txt" OPENSHELL_CAP_DO="$TMP/wrap_do_off.txt" \
  GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="" \
  bash "$TMP/wrapbin/openshell-wrap-agy" >/dev/null 2>&1 || off_wrap_failed=1
if [ "${off_wrap_failed:-0}" = 0 ] && [ -s "$TMP/wrap_args_off.txt" ] \
  && [ ! -e "$HOME_OFF/.gemini/buildkit/ca.pem" ] && [ ! -e "$HOME_OFF/.gemini/buildkit/cert.pem" ] \
  && [ ! -e "$HOME_OFF/.gemini/buildkit/key.pem" ] \
  && [ ! -e "$HOME_OFF/.gemini/docker/buildx/current" ] \
  && [ ! -e "$HOME_OFF/.gemini/docker/buildx/instances/openshell-remote" ] \
  && ! grep -q '^BUILDKIT_HOST=' "$TMP/wrap_args_off.txt" \
  && ! grep -q '^DOCKER_CONFIG=' "$TMP/wrap_args_off.txt" \
  && ! grep -q '^BUILDX_BUILDER=' "$TMP/wrap_args_off.txt"; then
  pass
else
  fail "BuildKit not default-off: certs synced, BUILDKIT_HOST/DOCKER_CONFIG/BUILDX_BUILDER set, or stale copies left behind"
fi

# 32. BuildKit opt-in with missing client PKI must fail loudly (no silent skip, no launch).
HOME_NOPKI="$TMP/home_nopki"
mkdir -p "$HOME_NOPKI/.gemini" "$HOME_NOPKI/.config/openshell"
if env HOME="$HOME_NOPKI" XDG_CONFIG_HOME="$HOME_NOPKI/.config" XDG_DATA_HOME="$HOME_NOPKI/.local/share" \
  OPENSHELL_CONFIG_DIR="$HOME_NOPKI/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
  OPENSHELL_KEYS_FILE="$HOME_NOPKI/.config/openshell/keys.env" OPENSHELL_BUILDKIT=1 \
  OPENSHELL_BUILDKIT_TLS_DIR="$TMP/no-such-pki" \
  OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$TMP/wrap_args_nopki.txt" OPENSHELL_CAP_DO="$TMP/wrap_do_nopki.txt" \
  GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="" \
  bash "$TMP/wrapbin/openshell-wrap-agy" >"$TMP/nopki_out.txt" 2>&1; then
  nopki_rc=0
else
  nopki_rc=$?
fi
if [ "$nopki_rc" -ne 0 ] && [ ! -e "$TMP/wrap_args_nopki.txt" ] && grep -q 'OPENSHELL_BUILDKIT=1' "$TMP/nopki_out.txt"; then
  pass
else
  fail "OPENSHELL_BUILDKIT=1 with missing client PKI did not fail loudly (rc=$nopki_rc)"
fi

# 33. Stale host-side kubeconfig copy is deleted when no source is selected (unset or OPENSHELL_KUBECONFIG=none).
kube_stale_ok=1
for kmode in unset none; do
  h="$TMP/home_stale_$kmode"
  rm -rf "$h"
  mkdir -p "$h/.gemini/kube" "$h/.kube" "$h/.config/openshell"
  printf 'stale-host-kube\n' > "$h/.gemini/kube/config"
  printf 'ambient-kube\n' > "$h/.kube/config"
  kval=""
  if [ "$kmode" = none ]; then kval=none; fi
  a="$TMP/wrap_args_stale_$kmode.txt"
  env HOME="$h" XDG_CONFIG_HOME="$h/.config" XDG_DATA_HOME="$h/.local/share" \
    OPENSHELL_CONFIG_DIR="$h/.config/openshell" OPENSHELL_KEYCHAIN_SERVICE="test-unused-svc" \
    OPENSHELL_KEYS_FILE="$h/.config/openshell/keys.env" OPENSHELL_KUBECONFIG="$kval" \
    OPENSHELL_BIN="$TMP/fakebin/openshell-cap" OPENSHELL_CAP_ARGS="$a" OPENSHELL_CAP_DO="$TMP/wrap_do_stale_$kmode.txt" \
    GH_TOKEN="" GITHUB_TOKEN="" DIGITALOCEAN_ACCESS_TOKEN="" \
    bash "$TMP/wrapbin/openshell-wrap-agy" >/dev/null 2>&1 || kube_stale_ok=0
  if [ -e "$h/.gemini/kube/config" ] || [ ! -s "$a" ] || grep -q '^KUBECONFIG=' "$a"; then
    kube_stale_ok=0
  fi
done
if [ "$kube_stale_ok" = 1 ]; then pass; else fail "stale host kubeconfig copy survived with no source, or ambient ~/.kube/config was used"; fi

# 34. Documentation: README describes the BuildKit opt-in, the policy block to add, the egress-bypass warning,
# and that the kubeconfig fallback is gone.
if grep -q 'OPENSHELL_BUILDKIT=1' "$REPO_ROOT/README.md" \
  && grep -q 'bypass' "$REPO_ROOT/README.md" \
  && grep -q 'host.openshell.internal' "$REPO_ROOT/README.md" \
  && ! grep -q 'fallback `~/.kube/config`' "$REPO_ROOT/README.md"; then
  pass
else
  fail "README missing BuildKit opt-in/bypass warning or still documents ~/.kube/config fallback"
fi

echo "setup-openshell tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ] && [ "$PASS" -ge 56 ] || exit 1
