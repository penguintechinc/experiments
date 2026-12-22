#!/usr/bin/env bash
#
# test-gshell-scripts.sh — Real-execution offline test suite for gshell configs,
# setup-gshell.sh, build-gshell-rootfs.sh, gshell-keychain-env.sh, and check-no-stubs.sh.
#
# Bash 3.2 compatible.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$HERE/.." && pwd)"
SETUP_SCRIPT="${REPO_ROOT}/scripts/setup-gshell.sh"
BUILD_ROOTFS_SCRIPT="${REPO_ROOT}/scripts/build-gshell-rootfs.sh"
KEYCHAIN_SCRIPT="${REPO_ROOT}/scripts/gshell-keychain-env.sh"
CHECK_STUBS_SCRIPT="${REPO_ROOT}/scripts/check-no-stubs.sh"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

PASS=0
FAIL=0
pass() { PASS=$((PASS + 1)); }
fail() { FAIL=$((FAIL + 1)); echo "FAIL: $1" >&2; }

# 1. setup-gshell.sh --help exits 0 and prints usage.
if bash "$SETUP_SCRIPT" --help >"$TMP/help.out" 2>&1 && grep -q "setup-gshell.sh" "$TMP/help.out"; then
  pass
else
  fail "setup-gshell.sh --help failed"
fi

# 2. setup-gshell.sh --dry-run on Linux x86_64.
if GSHELL_INSTALL_DIR="$TMP/dry_bin_x64" GSHELL_CONFIG_DIR="$TMP/dry_cfg_x64" bash -c \
  'uname() { if [ "$1" = -s ]; then echo Linux; else echo x86_64; fi; }; export -f uname; exec bash "$0" --dry-run --skip-rootfs --skip-searxng' \
  "$SETUP_SCRIPT" >"$TMP/dry_x64.out" 2>&1; then
  if [ ! -e "$TMP/dry_bin_x64/runsc" ] && grep -q "gvisor-x86_64.tar.bz2" "$TMP/dry_x64.out" && grep -q "\[dry-run\]" "$TMP/dry_x64.out"; then
    pass
  else
    fail "Linux x86_64 --dry-run missing expected output or created files"
  fi
else
  fail "Linux x86_64 --dry-run exited non-zero"
fi

# 3. setup-gshell.sh --dry-run on Linux aarch64.
if GSHELL_INSTALL_DIR="$TMP/dry_bin_arm" GSHELL_CONFIG_DIR="$TMP/dry_cfg_arm" bash -c \
  'uname() { if [ "$1" = -s ]; then echo Linux; else echo aarch64; fi; }; export -f uname; exec bash "$0" --dry-run --skip-rootfs --skip-searxng' \
  "$SETUP_SCRIPT" >"$TMP/dry_arm.out" 2>&1; then
  if [ ! -e "$TMP/dry_bin_arm/runsc" ] && grep -q "gvisor-aarch64.tar.bz2" "$TMP/dry_arm.out"; then
    pass
  else
    fail "Linux aarch64 --dry-run missing expected output"
  fi
else
  fail "Linux aarch64 --dry-run exited non-zero"
fi

# 4. setup-gshell.sh --dry-run on macOS arm64.
mkdir -p "$TMP/mac_shim"
cat > "$TMP/mac_shim/sysctl" <<'EOF'
#!/bin/sh
echo 1
EOF
chmod +x "$TMP/mac_shim/sysctl"
if PATH="$TMP/mac_shim:$PATH" GSHELL_INSTALL_DIR="$TMP/dry_bin_mac" GSHELL_CONFIG_DIR="$TMP/dry_cfg_mac" bash -c \
  'uname() { if [ "$1" = -s ]; then echo Darwin; else echo arm64; fi; }; export -f uname; exec bash "$0" --dry-run --skip-rootfs --skip-searxng' \
  "$SETUP_SCRIPT" >"$TMP/dry_mac.out" 2>&1; then
  if [ ! -e "$TMP/dry_bin_mac/sentrydarwin" ] && grep -q "sentrydarwin" "$TMP/dry_mac.out" && grep -q "771270e24ac0e0076b9095c56cf96b056290c992" "$TMP/dry_mac.out"; then
    pass
  else
    fail "macOS arm64 --dry-run missing sentrydarwin / pinned commit output"
  fi
else
  fail "macOS arm64 --dry-run exited non-zero"
fi

# 5. Wrong checksum for gvisor-x86_64.tar.bz2 via real entry point must fail loudly and install nothing.
mkdir -p "$TMP/bad_assets/runsc_src"
printf '#!/bin/sh\necho bad-runsc\n' > "$TMP/bad_assets/runsc_src/runsc"
chmod +x "$TMP/bad_assets/runsc_src/runsc"
python3 - "$TMP/bad_assets/gvisor-x86_64.tar.bz2" "$TMP/bad_assets/runsc_src/runsc" <<'PY'
import sys, tarfile
with tarfile.open(sys.argv[1], "w:bz2") as tf:
    tf.add(sys.argv[2], arcname="runsc")
PY
if GSHELL_ASSET_DIR="$TMP/bad_assets" GSHELL_INSTALL_DIR="$TMP/bad_bin" GSHELL_CONFIG_DIR="$TMP/bad_cfg" bash -c \
  'uname() { if [ "$1" = -s ]; then echo Linux; else echo x86_64; fi; }; export -f uname; exec bash "$0" --skip-rootfs --skip-searxng --skip-service --skip-aliases' \
  "$SETUP_SCRIPT" >"$TMP/bad_sha.out" 2>&1; then
  fail "wrong gVisor checksum was accepted"
else
  if grep -q "CHECKSUM MISMATCH" "$TMP/bad_sha.out" && [ ! -e "$TMP/bad_bin/runsc" ]; then
    pass
  else
    fail "wrong gVisor checksum did not fail cleanly without installing"
  fi
fi

# Source setup-gshell.sh for function-level tests.
# shellcheck disable=SC1090
. "$SETUP_SCRIPT"

# 6. install_runsc_from_tarbz2 with valid tar.bz2 and matching sha256 installs 0755 runsc.
GOOD_RUNSC_SHA="$(sha256sum "$TMP/bad_assets/gvisor-x86_64.tar.bz2" | cut -d' ' -f1)"
if install_runsc_from_tarbz2 "$TMP/bad_assets/gvisor-x86_64.tar.bz2" "$GOOD_RUNSC_SHA" "$TMP/good_runsc_bin" >/dev/null 2>&1 \
  && [ -x "$TMP/good_runsc_bin/runsc" ]; then
  pass
else
  fail "install_runsc_from_tarbz2 failed on matching sha256"
fi

# 7. setup_gvisor_darwin offline asset with valid sha256 installs sentrydarwin.
mkdir -p "$TMP/mac_assets"
printf '#!/bin/sh\necho sentrydarwin-fake\n' > "$TMP/mac_assets/sentrydarwin"
chmod +x "$TMP/mac_assets/sentrydarwin"
sha256sum "$TMP/mac_assets/sentrydarwin" | awk '{print $1}' > "$TMP/mac_assets/sentrydarwin.sha256"
if PATH="$TMP/mac_shim:$PATH" GSHELL_ASSET_DIR="$TMP/mac_assets" setup_gvisor_darwin "$TMP/mac_bin_ok" 0 >/dev/null 2>&1 \
  && [ -x "$TMP/mac_bin_ok/sentrydarwin" ]; then
  pass
else
  fail "setup_gvisor_darwin offline valid asset failed"
fi

# 8. setup_gvisor_darwin offline asset with bad sha256 fails loudly and installs nothing.
printf '0000000000000000000000000000000000000000000000000000000000000000\n' > "$TMP/mac_assets/sentrydarwin.sha256"
if PATH="$TMP/mac_shim:$PATH" GSHELL_ASSET_DIR="$TMP/mac_assets" setup_gvisor_darwin "$TMP/mac_bin_bad" 0 >"$TMP/mac_bad.out" 2>&1; then
  fail "setup_gvisor_darwin accepted wrong sha256"
else
  if grep -q "CHECKSUM MISMATCH" "$TMP/mac_bad.out" && [ ! -e "$TMP/mac_bin_bad/sentrydarwin" ]; then
    pass
  else
    fail "setup_gvisor_darwin mismatch error or cleanup missing"
  fi
fi

# 9. install_default_config installs configs, keychain helper, and 4 agent wrappers.
install_default_config "$REPO_ROOT" "$TMP/cfg" "$TMP/bin_cfg" 0 0 >/dev/null 2>&1
if [ -f "$TMP/cfg/agent-policy.yaml" ] && [ -f "$TMP/cfg/tools.yaml" ] && [ -f "$TMP/cfg/daemon.toml" ] \
  && [ -x "$TMP/bin_cfg/gshell-keychain-env" ] \
  && [ -x "$TMP/bin_cfg/gshell-wrap-claude" ] && [ -x "$TMP/bin_cfg/gshell-wrap-codex" ] \
  && [ -x "$TMP/bin_cfg/gshell-wrap-agy" ] && [ -x "$TMP/bin_cfg/gshell-wrap-opencode" ]; then
  pass
else
  fail "install_default_config did not install all configs/helpers/wrappers"
fi

# 10. All gshell-wrap-* wrappers invoke gshell-keychain-env -- gshell run --agent-dot ...
if grep -q 'KEYCHAIN_ENV=.*gshell-keychain-env' "$TMP/bin_cfg/gshell-wrap-claude" \
  && grep -q 'GSHELL_BIN=.*gshell' "$TMP/bin_cfg/gshell-wrap-claude" \
  && grep -q 'KEYCHAIN_ENV.*-- .*GSHELL_BIN.* run --policy .*--agent-dot "\.claude"' "$TMP/bin_cfg/gshell-wrap-claude" \
  && grep -q 'KEYCHAIN_ENV.*-- .*GSHELL_BIN.* run --policy .*--agent-dot "\.codex"' "$TMP/bin_cfg/gshell-wrap-codex" \
  && grep -q 'KEYCHAIN_ENV.*-- .*GSHELL_BIN.* run --policy .*--agent-dot "\.gemini"' "$TMP/bin_cfg/gshell-wrap-agy" \
  && grep -q 'KEYCHAIN_ENV.*-- .*GSHELL_BIN.* run --policy .*--agent-dot "\.config/opencode"' "$TMP/bin_cfg/gshell-wrap-opencode"; then
  pass
else
  fail "gshell-wrap-* missing expected gshell-keychain-env / --agent-dot invocation"
fi

# 11. Existing configs preserved when force=0, overwritten when force=1.
echo "# custom-user-edit" >> "$TMP/cfg/agent-policy.yaml"
install_default_config "$REPO_ROOT" "$TMP/cfg" "$TMP/bin_cfg" 0 0 >/dev/null 2>&1
if grep -q '# custom-user-edit' "$TMP/cfg/agent-policy.yaml"; then
  install_default_config "$REPO_ROOT" "$TMP/cfg" "$TMP/bin_cfg" 1 0 >/dev/null 2>&1
  if grep -q '# custom-user-edit' "$TMP/cfg/agent-policy.yaml"; then
    fail "--force-config did not overwrite existing agent-policy.yaml"
  else
    pass
  fi
else
  fail "existing agent-policy.yaml overwritten without --force-config"
fi

# 12. gshell-keychain-env.sh injects secret via secret-tool without leaking to stdout/stderr.
mkdir -p "$TMP/fakebin"
cat > "$TMP/fakebin/secret-tool" <<'EOF'
#!/bin/sh
if [ "$1" = "lookup" ] && [ "$3" = "penguintech-gshell" ] && [ "$5" = "ANTHROPIC_API_KEY" ]; then
  printf 'sk-ant-gshell-secret-val'
  exit 0
fi
exit 1
EOF
chmod +x "$TMP/fakebin/secret-tool"
if PATH="$TMP/fakebin:$PATH" ANTHROPIC_API_KEY="" bash -c \
  'uname() { echo Linux; }; export -f uname; exec bash "$0" --keys ANTHROPIC_API_KEY -- sh -c "test \"\$ANTHROPIC_API_KEY\" = sk-ant-gshell-secret-val"' \
  "$KEYCHAIN_SCRIPT" >"$TMP/kc_out" 2>"$TMP/kc_err"; then
  if grep -q "sk-ant-gshell-secret-val" "$TMP/kc_out" "$TMP/kc_err"; then
    fail "gshell-keychain-env.sh leaked secret to stdout/stderr"
  else
    pass
  fi
else
  fail "gshell-keychain-env.sh failed to inject keychain secret"
fi

# 13. gshell-keychain-env.sh injects secret via 0600 keys.env fallback without leaking.
cat > "$TMP/test_keys.env" <<'EOF'
OPENAI_API_KEY=sk-openai-gshell-fallback-val
EOF
chmod 0600 "$TMP/test_keys.env"
if PATH="$TMP/fakebin:$PATH" OPENAI_API_KEY="" bash -c \
  'uname() { echo Linux; }; export -f uname; exec bash "$0" --keys OPENAI_API_KEY --keys-file "$1" -- sh -c "test \"\$OPENAI_API_KEY\" = sk-openai-gshell-fallback-val"' \
  "$KEYCHAIN_SCRIPT" "$TMP/test_keys.env" >"$TMP/kf_out" 2>"$TMP/kf_err"; then
  if grep -q "sk-openai-gshell-fallback-val" "$TMP/kf_out" "$TMP/kf_err"; then
    fail "gshell-keychain-env.sh leaked keys.env secret to stdout/stderr"
  else
    pass
  fi
else
  fail "gshell-keychain-env.sh failed to inject keys.env fallback secret"
fi

# 14. setup_keys_and_keychain creates 0600 keys.env.
setup_keys_and_keychain "$TMP/cfg" "$TMP/bin_cfg" 0 >/dev/null 2>&1
if [ -f "$TMP/cfg/keys.env" ] && [ "$(stat -c '%a' "$TMP/cfg/keys.env" 2>/dev/null || stat -f '%Lp' "$TMP/cfg/keys.env")" = "600" ]; then
  pass
else
  fail "keys.env not created with 0600 permissions"
fi

# 15. setup_shell_aliases creates gs-* aliases and is idempotent on repeated runs.
GSHELL_RC_FILE="$TMP/test.bashrc" setup_shell_aliases "$TMP/bin_cfg" "$TMP/cfg" 0 >/dev/null 2>&1
GSHELL_RC_FILE="$TMP/test.bashrc" setup_shell_aliases "$TMP/bin_cfg" "$TMP/cfg" 0 >/dev/null 2>&1
if grep -q "alias gs-claude=" "$TMP/test.bashrc" \
  && grep -q "alias gs-codex=" "$TMP/test.bashrc" \
  && grep -q "alias gs-agy=" "$TMP/test.bashrc" \
  && grep -q "alias gs-opencode=" "$TMP/test.bashrc" \
  && [ "$(grep -c "penguintech-gshell >>>" "$TMP/test.bashrc")" -eq 1 ]; then
  pass
else
  fail "shell aliases missing or duplicated"
fi

# 16 & 17. systemd unit (Linux) and launchd plist (macOS) generation.
mkdir -p "$TMP/stubsvc"
printf '#!/bin/sh\nexit 1\n' > "$TMP/stubsvc/systemctl"
printf '#!/bin/sh\nexit 0\n' > "$TMP/stubsvc/launchctl"
chmod +x "$TMP/stubsvc/systemctl" "$TMP/stubsvc/launchctl"
GSHELL_SYSTEMD_DIR="$TMP/systemd" PATH="$TMP/stubsvc:$PATH" setup_service_linux "$TMP/cfg" "$TMP/bin_cfg" 0 >/dev/null 2>&1
if [ -f "$TMP/systemd/penguintech-gshelld.service" ] && grep -q "gshell-keychain-env -- $TMP/bin_cfg/gshelld" "$TMP/systemd/penguintech-gshelld.service"; then
  pass
else
  fail "systemd unit penguintech-gshelld.service missing or malformed"
fi

GSHELL_LAUNCHD_DIR="$TMP/launchd" PATH="$TMP/stubsvc:$PATH" setup_service_darwin "$TMP/cfg" "$TMP/bin_cfg" 0 >/dev/null 2>&1
if [ -f "$TMP/launchd/io.penguintech.gshelld.plist" ] && grep -q "io.penguintech.gshelld" "$TMP/launchd/io.penguintech.gshelld.plist"; then
  pass
else
  fail "launchd plist io.penguintech.gshelld.plist missing or malformed"
fi

# 18. build-gshell-rootfs.sh --help.
if bash "$BUILD_ROOTFS_SCRIPT" --help >"$TMP/rootfs_help.out" 2>&1 && grep -q "build-gshell-rootfs.sh" "$TMP/rootfs_help.out"; then
  pass
else
  fail "build-gshell-rootfs.sh --help failed"
fi

# 19. build-gshell-rootfs.sh --dry-run succeeds and prints gshell rootfs build command.
if bash "$BUILD_ROOTFS_SCRIPT" --manifest "${REPO_ROOT}/config/gshell/tools.yaml" --rootfs "$TMP/out/rootfs.tar.gz" --arch amd64 --dry-run >"$TMP/rootfs_dry.out" 2>&1 \
  && grep -q "rootfs build --manifest" "$TMP/rootfs_dry.out"; then
  pass
else
  fail "build-gshell-rootfs.sh --dry-run failed"
fi

# 20. build-gshell-rootfs.sh fails loudly when gshell binary is missing (no silent fallback).
if bash "$BUILD_ROOTFS_SCRIPT" --manifest "${REPO_ROOT}/config/gshell/tools.yaml" --gshell-bin "$TMP/no_such_gshell" >"$TMP/rootfs_fail.out" 2>&1; then
  fail "build-gshell-rootfs.sh succeeded despite missing gshell binary"
else
  pass
fi

# 21. Validate config/gshell/tools.yaml YAML syntax, base_image digest, all 5 pinned binaries, wrappers, and overlays.
if python3 - "${REPO_ROOT}/config/gshell/tools.yaml" <<'PY'
import re, sys, yaml

with open(sys.argv[1], "r", encoding="utf-8") as fh:
    doc = yaml.safe_load(fh)

assert doc["version"] == 1
assert doc["base_image"]["digest"] == "sha256:83f1b064a50512287718d82b40a56aa22f8bf79d3031aa966cc82ae863bfa01d"
for pkg in ("bubblewrap", "cargo", "rustc", "rustfmt", "shellcheck", "python3-yaml"):
    assert pkg in doc["apt"], pkg
for pkg in ("uv", "ruff", "checkov"):
    assert pkg in doc["pip"], pkg
for pkg in ("@anthropic-ai/claude-code", "@openai/codex"):
    assert pkg in doc["npm"], pkg

bins = {b["name"]: b for b in doc["binaries"]}
for name in ("hadolint", "trivy", "gitleaks", "doctl", "docker-buildx"):
    assert name in bins, name
    for arch in ("amd64", "arm64"):
        sha = bins[name]["platforms"][arch]["sha256"]
        assert re.fullmatch(r"[0-9a-f]{64}", sha), (name, arch, sha)

wrappers = {w["name"]: w for w in doc["wrapper_scripts"]}
assert "docker" in wrappers and "buildctl" in wrappers
assert wrappers["docker"]["mode"] == "0755"
assert wrappers["buildctl"]["mode"] == "0755"

overlays = {o["name"]: o for o in doc["host_overlays"]}
assert overlays["gshell-guest"]["required"] is True
for opt in ("gshell-safe-fetch-mcp", "agy", "opencode", "aia", "penguin", "kubectl", "helm", "buildctl"):
    assert opt in overlays and overlays[opt]["required"] is False
PY
then
  pass
else
  fail "tools.yaml schema/pin validation failed"
fi

# 22. Validate config/gshell/agent-policy.yaml YAML syntax, resources, gvisor, env, and all network policy groups.
if python3 - "${REPO_ROOT}/config/gshell/agent-policy.yaml" <<'PY'
import sys, yaml

with open(sys.argv[1], "r", encoding="utf-8") as fh:
    doc = yaml.safe_load(fh)

assert doc["version"] == 1
assert doc["filesystem_policy"]["include_workdir"] is True
assert doc["landlock"]["compatibility"] == "best_effort"
assert doc["resources"] == {"cpus": 4, "mem_mib": 4096, "pids_max": 1024, "nofile": 65536}
gv = doc["gvisor"]
assert gv["linux_platform"] == "systrap"
assert gv["macos_platform"] == "hvf"
assert gv["overlay"] == "memory"
assert gv["directfs"] is True
assert gv["allow_userns"] is True
assert gv["enforce_tls_sni"] is True
assert gv["enforce_binary_identity"] is True
assert doc["env"]["pass_through"] == ["TERM", "COLORTERM", "LANG", "LC_ALL", "NO_COLOR", "FORCE_COLOR", "TZ", "EDITOR", "VISUAL"]
assert doc["env"]["set"] == {}

np = doc["network_policies"]
required_groups = (
    "penguintech_cloud", "model_providers", "github", "package_registries",
    "cdn_releases", "public_docs", "searxng_local", "aa_edge",
    "gemini_google", "claude_auth", "codex_openai",
)
for g in required_groups:
    assert g in np, f"missing group {g}"

cdn_hosts = {e["host"] for e in np["cdn_releases"]["endpoints"]}
assert "gvisor.dev" in cdn_hosts and "storage.googleapis.com" in cdn_hosts

searx_eps = {(e["host"], e["port"], e.get("allow_private")) for e in np["searxng_local"]["endpoints"]}
assert ("host.gshell.internal", 18888, True) in searx_eps
assert ("host.openshell.internal", 18888, True) in searx_eps

aa_eps = {(e["host"], e["port"], e.get("allow_private")) for e in np["aa_edge"]["endpoints"]}
assert ("host.gshell.internal", 8785, True) in aa_eps
PY
then
  pass
else
  fail "agent-policy.yaml schema validation failed"
fi

# 23. Validate daemon.toml (TOML) and searxng-settings.yml (YAML).
if python3 - "${REPO_ROOT}/config/gshell/daemon.toml" "${REPO_ROOT}/config/gshell/searxng-settings.yml" <<'PY'
import sys, tomllib, yaml

with open(sys.argv[1], "rb") as fh:
    daemon = tomllib.load(fh)
assert daemon["gshell"]["version"] == 1
assert daemon["gshell"]["daemon"]["compute_driver"] == "gvisor"
assert daemon["gshell"]["drivers"]["gvisor"]["linux_platform"] == "systrap"

with open(sys.argv[2], "r", encoding="utf-8") as fh:
    sx = yaml.safe_load(fh)
assert sx["use_default_settings"] is True
assert sx["server"]["port"] == 8080
assert "json" in sx["search"]["formats"]
PY
then
  pass
else
  fail "daemon.toml or searxng-settings.yml validation failed"
fi

# 24. check-no-stubs.sh positive test on clean synthetic workspace.
SYNTH="$TMP/synth_clean"
mkdir -p "$SYNTH/crates/gshell-core/src" "$SYNTH/crates/gshelld/src" "$SYNTH/scripts" "$SYNTH/mcp"
cat > "$SYNTH/crates/gshell-core/src/lib.rs" <<'EOF'
pub fn ok() {
    tracing::info!("core ready");
}
EOF
cat > "$SYNTH/crates/gshelld/src/main.rs" <<'EOF'
fn main() {
    tracing::info!("daemon ready");
}
#[cfg(test)]
mod tests {
    #[test]
    fn prints_ok_in_tests() {
        println!("debug in test");
    }
}
EOF
printf '#!/usr/bin/env bash\necho clean\n' > "$SYNTH/scripts/helper.sh"
printf 'def clean():\n    return 1\n' > "$SYNTH/mcp/tool.py"

if bash "$CHECK_STUBS_SCRIPT" "$SYNTH" >"$TMP/stubs_clean.out" 2>&1 \
  && grep -q "rust=2 python=1 shell=1 total=4" "$TMP/stubs_clean.out"; then
  pass
else
  fail "check-no-stubs.sh failed on clean synthetic workspace"
fi

# 25. check-no-stubs.sh negative test: synthetic Rust stub macro fails loudly.
cp -r "$SYNTH" "$TMP/synth_bad_rust"
printf 'pub fn broken() { %s%s!(); }\n' 'to' 'do' > "$TMP/synth_bad_rust/crates/gshell-core/src/stub.rs"
if bash "$CHECK_STUBS_SCRIPT" "$TMP/synth_bad_rust" >"$TMP/stubs_bad_rust.out" 2>&1; then
  fail "check-no-stubs.sh accepted synthetic Rust stub macro"
else
  pass
fi

# 26. check-no-stubs.sh negative test: synthetic Shell stub comment fails loudly.
cp -r "$SYNTH" "$TMP/synth_bad_sh"
printf '#!/usr/bin/env bash\n# %s: fix later\necho x\n' 'TODO' > "$TMP/synth_bad_sh/scripts/stub.sh"
if bash "$CHECK_STUBS_SCRIPT" "$TMP/synth_bad_sh" >"$TMP/stubs_bad_sh.out" 2>&1; then
  fail "check-no-stubs.sh accepted synthetic Shell stub comment"
else
  pass
fi

# 27. check-no-stubs.sh negative test: println! outside #[cfg(test)] in gshelld fails loudly.
cp -r "$SYNTH" "$TMP/synth_bad_print"
cat > "$TMP/synth_bad_print/crates/gshelld/src/main.rs" <<'EOF'
fn main() {
    tracing::info!("daemon ready");
    println!("hand-rolled print");
}
EOF
if bash "$CHECK_STUBS_SCRIPT" "$TMP/synth_bad_print" >"$TMP/stubs_bad_print.out" 2>&1; then
  fail "check-no-stubs.sh accepted println! outside #[cfg(test)] in gshelld"
else
  pass
fi

# 28. check-no-stubs.sh negative test: missing tracing import in gshelld fails loudly.
cp -r "$SYNTH" "$TMP/synth_no_trace"
cat > "$TMP/synth_no_trace/crates/gshelld/src/main.rs" <<'EOF'
fn main() {}
EOF
if bash "$CHECK_STUBS_SCRIPT" "$TMP/synth_no_trace" >"$TMP/stubs_no_trace.out" 2>&1; then
  fail "check-no-stubs.sh accepted gshelld without tracing import"
else
  pass
fi

echo "gshell scripts tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ] && [ "$PASS" -ge 22 ] || exit 1
