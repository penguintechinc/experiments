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
  if [ ! -e "$TMP/dry_bin_x64/runsc" ] && grep -q "x86_64/gvisor.tar.bz2" "$TMP/dry_x64.out" && grep -q "\[dry-run\]" "$TMP/dry_x64.out"; then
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
  if [ ! -e "$TMP/dry_bin_arm/runsc" ] && grep -q "aarch64/gvisor.tar.bz2" "$TMP/dry_arm.out"; then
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
mkdir -p "$TMP/bad_assets/runsc_src/gvisor-bin"
printf '#!/bin/sh\necho bad-runsc\n' > "$TMP/bad_assets/runsc_src/runsc"
printf '#!/bin/sh\necho bad-sentry\n' > "$TMP/bad_assets/runsc_src/gvisor-bin/gvisor_sentry"
chmod +x "$TMP/bad_assets/runsc_src/runsc" "$TMP/bad_assets/runsc_src/gvisor-bin/gvisor_sentry"
python3 - "$TMP/bad_assets/gvisor-x86_64.tar.bz2" "$TMP/bad_assets/runsc_src/runsc" "$TMP/bad_assets/runsc_src/gvisor-bin/gvisor_sentry" <<'PY'
import sys, tarfile
with tarfile.open(sys.argv[1], "w:bz2") as tf:
    tf.add(sys.argv[2], arcname="runsc")
    tf.add(sys.argv[3], arcname="gvisor-bin/gvisor_sentry")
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

# 6. install_runsc_from_tarbz2 with valid tar.bz2 and matching sha256 installs 0755 runsc + gvisor-bin/gvisor_sentry.
GOOD_RUNSC_SHA="$(sha256sum "$TMP/bad_assets/gvisor-x86_64.tar.bz2" | cut -d' ' -f1)"
if install_runsc_from_tarbz2 "$TMP/bad_assets/gvisor-x86_64.tar.bz2" "$GOOD_RUNSC_SHA" "$TMP/good_runsc_bin" >/dev/null 2>&1 \
  && [ -x "$TMP/good_runsc_bin/runsc" ] \
  && [ -x "$TMP/good_runsc_bin/gvisor-bin/gvisor_sentry" ]; then
  pass
else
  fail "install_runsc_from_tarbz2 failed to extract executable runsc and gvisor-bin/gvisor_sentry"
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

# 9. install_default_config installs configs, keychain helper, safe-docker helper, 4 agent wrappers, and g<agent> symlinks.
install_default_config "$REPO_ROOT" "$TMP/cfg" "$TMP/bin_cfg" 0 0 >/dev/null 2>&1
if [ -f "$TMP/cfg/agent-policy.yaml" ] && [ -f "$TMP/cfg/tools.yaml" ] && [ -f "$TMP/cfg/daemon.toml" ] \
  && [ -x "$TMP/bin_cfg/gshell-keychain-env" ] \
  && [ -f "$TMP/bin_cfg/gshell_safe_docker.py" ] \
  && [ -x "$TMP/bin_cfg/gshell-wrap-claude" ] && [ -x "$TMP/bin_cfg/gshell-wrap-codex" ] \
  && [ -x "$TMP/bin_cfg/gshell-wrap-agy" ] && [ -x "$TMP/bin_cfg/gshell-wrap-opencode" ] \
  && [ "$(readlink "$TMP/bin_cfg/gclaude")" = "gshell-wrap-claude" ] \
  && [ "$(readlink "$TMP/bin_cfg/gcodex")" = "gshell-wrap-codex" ] \
  && [ "$(readlink "$TMP/bin_cfg/gagy")" = "gshell-wrap-agy" ] \
  && [ "$(readlink "$TMP/bin_cfg/gopencode")" = "gshell-wrap-opencode" ]; then
  pass
else
  fail "install_default_config did not install all configs/helpers/wrappers/g-symlinks"
fi

# 10. All gshell-wrap-* wrappers invoke gshell-keychain-env with scoped --keys, --agent, --agent-dot, --mirror-workdir, chat-scratch guard, git author env, and --env-from GH_TOKEN.
if grep -q 'KEYCHAIN_ENV=.*gshell-keychain-env' "$TMP/bin_cfg/gshell-wrap-claude" \
  && grep -q 'GSHELL_BIN=.*gshell' "$TMP/bin_cfg/gshell-wrap-claude" \
  && grep -qF -- '--mirror-workdir' "$TMP/bin_cfg/gshell-wrap-claude" \
  && grep -q 'KEYCHAIN_ENV.*--keys "ANTHROPIC_API_KEY,GITHUB_TOKEN" -- .*GSHELL_BIN.* run --policy .*--agent "claude" --agent-dot "\.claude"' "$TMP/bin_cfg/gshell-wrap-claude" \
  && grep -q 'KEYCHAIN_ENV.*--keys "OPENAI_API_KEY,GITHUB_TOKEN" -- .*GSHELL_BIN.* run --policy .*--agent "codex" --agent-dot "\.codex"' "$TMP/bin_cfg/gshell-wrap-codex" \
  && grep -q 'KEYCHAIN_ENV.*--keys "GEMINI_API_KEY,GITHUB_TOKEN" -- .*GSHELL_BIN.* run --policy .*--agent "agy" --agent-dot "\.gemini"' "$TMP/bin_cfg/gshell-wrap-agy" \
  && grep -q 'KEYCHAIN_ENV.*--keys "ANTHROPIC_API_KEY,OPENAI_API_KEY,GEMINI_API_KEY,GITHUB_TOKEN" -- .*GSHELL_BIN.* run --policy .*--agent "opencode" --agent-dot "\.config/opencode"' "$TMP/bin_cfg/gshell-wrap-opencode" \
  && grep -qF 'GIT_AUTHOR_NAME=' "$TMP/bin_cfg/gshell-wrap-claude" \
  && grep -qF 'GIT_AUTHOR_EMAIL=' "$TMP/bin_cfg/gshell-wrap-claude" \
  && grep -qF -- '--env-from GH_TOKEN' "$TMP/bin_cfg/gshell-wrap-claude" \
  && bash -n "$TMP/bin_cfg/gshell-wrap-claude" \
  && bash -n "$TMP/bin_cfg/gshell-wrap-codex" \
  && bash -n "$TMP/bin_cfg/gshell-wrap-agy" \
  && bash -n "$TMP/bin_cfg/gshell-wrap-opencode"; then
  # Exercise gshell-wrap-claude directly with stubbed gshell/keychain to verify --mirror-workdir & chat-scratch guard.
  mkdir -p "$TMP/wrap_stub" "$TMP/wrap_home/code" "$TMP/wrap_home/orca/workspaces/proj" "$TMP/wrap_home/.ssh" "$TMP/wrap_orca/chat-scratch/abc123" "$TMP/wrap_orca/linux-orca-cli-shim" "$TMP/wrap_orca/claude-hook-plugin" "$TMP/wrap_orca/claude-agent-view" "$TMP/wrap_orca/agy-sessions" "$TMP/wrap_orca/agy-discovery" "$TMP/wrap_secret_ssh"
  ln -sfn "$TMP/wrap_secret_ssh" "$TMP/wrap_orca/chat-scratch/escape-link"
  cat > "$TMP/wrap_stub/gshell" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$@"
EOF
  chmod 0755 "$TMP/wrap_stub/gshell"
  wrap_scratch_canon="$(cd "$TMP/wrap_orca/chat-scratch/abc123" && pwd -P)"
  wrap_code_canon="$(cd "$TMP/wrap_home/code" && pwd -P)"
  wrap_ws_canon="$(cd "$TMP/wrap_home/orca/workspaces/proj" && pwd -P)"
  wrap_shim_canon="$(cd "$TMP/wrap_orca/linux-orca-cli-shim" && pwd -P)"
  wrap_hook_canon="$(cd "$TMP/wrap_orca/claude-hook-plugin" && pwd -P)"
  wrap_view_canon="$(cd "$TMP/wrap_orca/claude-agent-view" && pwd -P)"
  wrap_agy_sessions_canon="$(cd "$TMP/wrap_orca/agy-sessions" && pwd -P)"
  wrap_agy_discovery_canon="$(cd "$TMP/wrap_orca/agy-discovery" && pwd -P)"
  wrap_def="$(HOME="$TMP/wrap_home" ORCA_CONFIG_DIR="$TMP/wrap_orca" ORCA_CLI_COMMAND="$wrap_shim_canon/orca" ORCA_WORKTREE_ID="wt-123" ORCA_WORKSPACE_ID="ws-1::${TMP}/wrap_home/orca/workspaces/proj" TERM_PROGRAM="Orca" GSHELL_KEYCHAIN_ENV="$TMP/wrap_stub/no-kc" GSHELL_BIN="$TMP/wrap_stub/gshell" bash "$TMP/bin_cfg/gshell-wrap-claude" --add-dir "$TMP/wrap_orca/chat-scratch/abc123" --add-dir "$TMP/wrap_home/code" --add-dir "$TMP/wrap_home/.ssh" --add-dir "$TMP/wrap_orca/chat-scratch" --add-dir "$TMP/wrap_orca/chat-scratch/escape-link" -- --add-dir "$TMP/wrap_orca/chat-scratch/abc123")"
  wrap_nomirror="$(ORCA_CONFIG_DIR="$TMP/wrap_orca" GSHELL_MIRROR_WORKDIR=0 GSHELL_KEYCHAIN_ENV="$TMP/wrap_stub/no-kc" GSHELL_BIN="$TMP/wrap_stub/gshell" bash "$TMP/bin_cfg/gshell-wrap-claude")"
  agy_wrap_def="$(ORCA_CONFIG_DIR="$TMP/wrap_orca" GSHELL_KEYCHAIN_ENV="$TMP/wrap_stub/no-kc" GSHELL_BIN="$TMP/wrap_stub/gshell" bash "$TMP/bin_cfg/gshell-wrap-agy" --add-dir "$TMP/wrap_orca/chat-scratch/abc123")"
  agy_wrap_acp="$(ORCA_CONFIG_DIR="$TMP/wrap_orca" GSHELL_KEYCHAIN_ENV="$TMP/wrap_stub/no-kc" GSHELL_BIN="$TMP/wrap_stub/gshell" bash "$TMP/bin_cfg/gshell-wrap-agy" acp --stdio)"
  agy_wrap_srv="$(ORCA_CONFIG_DIR="$TMP/wrap_orca" GSHELL_KEYCHAIN_ENV="$TMP/wrap_stub/no-kc" GSHELL_BIN="$TMP/wrap_stub/gshell" bash "$TMP/bin_cfg/gshell-wrap-agy" server status)"
  agy_wrap_flag_srv="$(ORCA_CONFIG_DIR="$TMP/wrap_orca" GSHELL_KEYCHAIN_ENV="$TMP/wrap_stub/no-kc" GSHELL_BIN="$TMP/wrap_stub/gshell" bash "$TMP/bin_cfg/gshell-wrap-agy" --server)"
  agy_wrap_flag_nosrv="$(ORCA_CONFIG_DIR="$TMP/wrap_orca" GSHELL_KEYCHAIN_ENV="$TMP/wrap_stub/no-kc" GSHELL_BIN="$TMP/wrap_stub/gshell" bash "$TMP/bin_cfg/gshell-wrap-agy" --no-server)"
  agy_wrap_shared="$(ORCA_CONFIG_DIR="$TMP/wrap_orca" GSHELL_AGY_SHARED_SERVER=1 GSHELL_KEYCHAIN_ENV="$TMP/wrap_stub/no-kc" GSHELL_BIN="$TMP/wrap_stub/gshell" bash "$TMP/bin_cfg/gshell-wrap-agy" --version)"
  wrap_ok=1
  if ! printf '%s\n' "$wrap_def" | grep -qxF -- '--mirror-workdir' \
    || ! printf '%s\n' "$wrap_def" | grep -qxF -- "${wrap_scratch_canon}:${wrap_scratch_canon}:rw" \
    || ! printf '%s\n' "$wrap_def" | grep -qxF -- "${wrap_code_canon}:${wrap_code_canon}:rw" \
    || ! printf '%s\n' "$wrap_def" | grep -qxF -- "${wrap_ws_canon}:${wrap_ws_canon}:rw" \
    || ! printf '%s\n' "$wrap_def" | grep -qxF -- "${wrap_shim_canon}:${wrap_shim_canon}:ro" \
    || ! printf '%s\n' "$wrap_def" | grep -qxF -- "${wrap_hook_canon}:${wrap_hook_canon}:ro" \
    || ! printf '%s\n' "$wrap_def" | grep -qxF -- "${wrap_view_canon}:${wrap_view_canon}:ro" \
    || printf '%s\n' "$wrap_def" | grep -qF "agy-sessions" \
    || ! printf '%s\n' "$wrap_def" | grep -qxF -- 'ORCA_CLI_COMMAND' \
    || ! printf '%s\n' "$wrap_def" | grep -qxF -- 'ORCA_WORKTREE_ID' \
    || ! printf '%s\n' "$wrap_def" | grep -qxF -- 'TERM_PROGRAM' \
    || [ "$(printf '%s\n' "$wrap_def" | grep -cxF -- "${wrap_scratch_canon}:${wrap_scratch_canon}:rw")" -ne 1 ] \
    || printf '%s\n' "$wrap_def" | grep -qF "wrap_secret_ssh" \
    || printf '%s\n' "$wrap_def" | grep -qF ".ssh:rw" \
    || printf '%s\n' "$wrap_def" | grep -qF "chat-scratch:rw" \
    || printf '%s\n' "$wrap_nomirror" | grep -qxF -- '--mirror-workdir' \
    || ! python3 - "$wrap_scratch_canon" "$wrap_agy_sessions_canon" "$wrap_agy_discovery_canon" "$agy_wrap_def" "$agy_wrap_acp" "$agy_wrap_srv" "$agy_wrap_flag_srv" "$agy_wrap_flag_nosrv" "$agy_wrap_shared" <<'PY'
import sys
scratch, agy_sess, agy_disc, out_def, out_acp, out_srv, out_flag_srv, out_flag_nosrv, out_shared = sys.argv[1:]
lines = lambda s: s.splitlines()
ld = lines(out_def)
assert "--agent" in ld and ld[ld.index("--agent") + 1] == "agy", ld
assert "--agent-dot" in ld and ld[ld.index("--agent-dot") + 1] == ".gemini", ld
assert "--mirror-workdir" in ld, ld
assert f"{scratch}:{scratch}:rw" in ld, ld
assert f"{agy_sess}:{agy_sess}:rw" in ld, ld
assert f"{agy_disc}:{agy_disc}:rw" in ld, ld
sep = ld.index("--")
assert ld[sep + 1 : sep + 4] == ["agy", "--no-server", "--add-dir"], ld
la = lines(out_acp)
assert la[la.index("--") + 1 :] == ["agy", "--no-server", "acp", "--stdio"], la
ls = lines(out_srv)
assert ls[ls.index("--") + 1 :] == ["agy", "server", "status"], ls
lfs = lines(out_flag_srv)
assert lfs[lfs.index("--") + 1 :] == ["agy", "--server"], lfs
lfn = lines(out_flag_nosrv)
assert lfn[lfn.index("--") + 1 :] == ["agy", "--no-server"], lfn
lsh = lines(out_shared)
assert lsh[lsh.index("--") + 1 :] == ["agy", "--version"], lsh
PY
  then
    wrap_ok=0
    fail "gshell-wrap-claude/agy --mirror-workdir, chat-scratch guard, or --no-server behavior failed"
  fi
  if [ "$wrap_ok" -eq 1 ] && command -v shellcheck >/dev/null 2>&1; then
    if ! shellcheck "$TMP/bin_cfg/gshell-wrap-claude" "$TMP/bin_cfg/gshell-wrap-agy" >/dev/null 2>&1; then
      wrap_ok=0
      fail "shellcheck reported issues on generated gshell-wrap-claude or gshell-wrap-agy"
    fi
  fi
  agy_home="$TMP/agy_home"
  mkdir -p "$agy_home/.gemini/antigravity-cli"
  printf '{"trustedWorkspaces":["/tmp/existing"],"colorScheme":"dark","enableTerminalSandbox":true}\n' > "$agy_home/.gemini/antigravity-cli/settings.json"
  HOME="$agy_home" configure_agy_settings 0 >/dev/null 2>&1
  if [ "$wrap_ok" -eq 1 ] && python3 - "$agy_home/.gemini/antigravity-cli/settings.json" <<'PY'
import json, sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
assert "/workspace" in d["trustedWorkspaces"], d
assert "/tmp/existing" in d["trustedWorkspaces"], d
assert d["colorScheme"] == "solarized dark", d
assert d["enableTerminalSandbox"] is True, d
PY
  then
    pass
  elif [ "$wrap_ok" -eq 1 ]; then
    fail "configure_agy_settings did not update trustedWorkspaces/colorScheme while preserving enableTerminalSandbox"
  fi
else
  fail "gshell-wrap-* missing expected scoped --keys / --agent / --agent-dot / git author / --env-from GH_TOKEN"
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

# 15. setup_shell_aliases creates gs-* and g* aliases and is idempotent on repeated runs.
GSHELL_RC_FILE="$TMP/test.bashrc" setup_shell_aliases "$TMP/bin_cfg" "$TMP/cfg" 0 >/dev/null 2>&1
GSHELL_RC_FILE="$TMP/test.bashrc" setup_shell_aliases "$TMP/bin_cfg" "$TMP/cfg" 0 >/dev/null 2>&1
if grep -q "alias gs-claude=" "$TMP/test.bashrc" \
  && grep -q "alias gs-codex=" "$TMP/test.bashrc" \
  && grep -q "alias gs-agy=" "$TMP/test.bashrc" \
  && grep -q "alias gs-opencode=" "$TMP/test.bashrc" \
  && grep -q "alias gclaude=" "$TMP/test.bashrc" \
  && grep -q "alias gcodex=" "$TMP/test.bashrc" \
  && grep -q "alias gagy=" "$TMP/test.bashrc" \
  && grep -q "alias gopencode=" "$TMP/test.bashrc" \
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
if [ -f "$TMP/systemd/penguintech-gshelld.service" ] \
  && grep -q "gshell-keychain-env --keys-file $TMP/cfg/keys.env -- $TMP/bin_cfg/gshelld" "$TMP/systemd/penguintech-gshelld.service" \
  && grep -q "Environment=\"GSHELL_CONFIG_DIR=$TMP/cfg\"" "$TMP/systemd/penguintech-gshelld.service"; then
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

# 19. build-gshell-rootfs.sh --dry-run succeeds and honors explicit --rootfs and GSHELL_ROOTFS_DIR.
if bash "$BUILD_ROOTFS_SCRIPT" --manifest "${REPO_ROOT}/config/gshell/tools.yaml" --rootfs "$TMP/out/rootfs" --arch amd64 --dry-run >"$TMP/rootfs_dry.out" 2>&1 \
  && grep -q "rootfs build --manifest" "$TMP/rootfs_dry.out" \
  && grep -q -- "--rootfs $TMP/out/rootfs" "$TMP/rootfs_dry.out" \
  && GSHELL_ROOTFS_DIR="$TMP/env/rootfs" bash "$BUILD_ROOTFS_SCRIPT" --manifest "${REPO_ROOT}/config/gshell/tools.yaml" --arch amd64 --dry-run >"$TMP/rootfs_dry_env.out" 2>&1 \
  && grep -q -- "--rootfs $TMP/env/rootfs" "$TMP/rootfs_dry_env.out"; then
  pass
else
  fail "build-gshell-rootfs.sh --dry-run or GSHELL_ROOTFS_DIR check failed"
fi

# 20. build-gshell-rootfs.sh fails loudly when gshell binary is missing (no silent fallback).
if bash "$BUILD_ROOTFS_SCRIPT" --manifest "${REPO_ROOT}/config/gshell/tools.yaml" --gshell-bin "$TMP/no_such_gshell" >"$TMP/rootfs_fail.out" 2>&1; then
  fail "build-gshell-rootfs.sh succeeded despite missing gshell binary"
else
  pass
fi

# 21. Validate minimal config/gshell/tools.yaml AND PenguinTech profile overlay YAML syntax, digests, wrappers, and overlays.
if python3 - "${REPO_ROOT}/config/gshell/tools.yaml" "${REPO_ROOT}/config/gshell/profiles/penguintech/tools.yaml" <<'PY'
import re, sys, yaml

with open(sys.argv[1], "r", encoding="utf-8") as fh:
    base = yaml.safe_load(fh)
with open(sys.argv[2], "r", encoding="utf-8") as fh:
    prof = yaml.safe_load(fh)

assert base["version"] == 1
assert base["base_image"]["digest"] == "sha256:83f1b064a50512287718d82b40a56aa22f8bf79d3031aa966cc82ae863bfa01d"
for pkg in ("bubblewrap", "curl", "git", "jq", "nodejs", "npm", "python3", "ripgrep", "socat"):
    assert pkg in base["apt"], pkg
assert base["pip"] == [], f"expected minimal base pip empty, got {base['pip']}"
assert "@anthropic-ai/claude-code" in base["npm"], f"missing claude-code in base npm: {base['npm']}"
assert "@openai/codex" in base["npm"], f"missing codex in base npm: {base['npm']}"
assert base["binaries"] == [], f"expected minimal base binaries empty, got {base['binaries']}"
assert base["wrapper_scripts"] == [], f"expected minimal base wrapper_scripts empty, got {base['wrapper_scripts']}"

base_overlays = {o["name"]: o for o in base["host_overlays"]}
assert base_overlays["gshell-guest"]["required"] is True
assert base_overlays["gshell-safe-fetch-mcp"]["required"] is False
for agent_only in ("agy", "opencode"):
    assert agent_only in base_overlays and base_overlays[agent_only]["required"] is False, (
        f"{agent_only} should be optional in base host_overlays: {base_overlays}"
    )

assert base["agents"] == {}, f"expected empty base agents map for singular rootfs, got {base['agents']}"

# PenguinTech org profile overlay checks.
for pkg in ("cargo", "rustc", "rustfmt", "shellcheck", "python3-yaml"):
    assert pkg in prof["apt"], pkg
for pkg in ("uv", "ruff", "checkov"):
    assert pkg in prof["pip"], pkg
bins = {b["name"]: b for b in prof["binaries"]}
for name in ("hadolint", "trivy", "gitleaks", "doctl", "docker-buildx"):
    assert name in bins, name
    for arch in ("amd64", "arm64"):
        sha = bins[name]["platforms"][arch]["sha256"]
        assert re.fullmatch(r"[0-9a-f]{64}", sha), (name, arch, sha)
assert bins["trivy"]["platforms"]["amd64"]["sha256"] == "1816b632dfe529869c740c0913e36bd1629cb7688bd5634f4a858c1d57c88b75"
assert bins["trivy"]["platforms"]["arm64"]["sha256"] == "7e3924a974e912e57b4a99f65ece7931f8079584dae12eb7845024f97087bdfd"

wrappers = {w["name"]: w for w in prof["wrapper_scripts"]}
assert "docker" in wrappers and "buildctl" in wrappers
assert wrappers["docker"]["mode"] == "0755"
assert wrappers["buildctl"]["mode"] == "0755"

prof_overlays = {o["name"]: o for o in prof["host_overlays"]}
for opt in ("aia", "penguin", "kubectl", "helm", "buildctl"):
    assert opt in prof_overlays and prof_overlays[opt]["required"] is False
PY
then
  pass
else
  fail "tools.yaml / penguintech profile schema/pin validation failed"
fi

# 22. Validate minimal config/gshell/agent-policy.yaml AND PenguinTech profile overlay YAML syntax and groups.
if python3 - "${REPO_ROOT}/config/gshell/agent-policy.yaml" "${REPO_ROOT}/config/gshell/profiles/penguintech/agent-policy.yaml" <<'PY'
import sys, yaml

with open(sys.argv[1], "r", encoding="utf-8") as fh:
    doc = yaml.safe_load(fh)
with open(sys.argv[2], "r", encoding="utf-8") as fh:
    prof = yaml.safe_load(fh)

assert doc["version"] == 1
assert doc["filesystem_policy"]["include_workdir"] is True
assert doc["filesystem_policy"]["protect_git_hooks"] is True
assert doc["filesystem_policy"]["read_only_root"] is False
assert doc["filesystem_policy"]["mounts"] == []
assert doc["landlock"]["compatibility"] == "best_effort"
assert doc["resources"] == {"cpus": 4, "mem_mib": 4096, "pids_max": 1024, "nofile": 65536}
gv = doc["gvisor"]
assert gv["linux_platform"] == "systrap"
assert gv["rootfs_mode"] == "auto"
assert gv["macos_platform"] == "hvf"
assert gv["overlay"] == "memory"
assert gv["directfs"] is False
assert gv["allow_userns"] is True
assert gv["guest_landlock"] is True
assert gv["enforce_tls_sni"] is True
assert gv["enforce_binary_identity"] is True
assert doc["env"]["pass_through"] == [
    "TERM",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "COLORTERM",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "NO_COLOR",
    "FORCE_COLOR",
    "COLUMNS",
    "LINES",
    "TZ",
    "EDITOR",
    "VISUAL",
    "CLAUDE_CODE_NO_FLICKER",
    "CLAUDE_CODE_FORCE_SYNC_OUTPUT",
    "CLAUDE_CODE_DISABLE_MOUSE",
    "CLAUDE_CODE_ALT_SCREEN_FULL_REPAINT",
]
assert doc["env"]["set"] == {
    "DO_NOT_TRACK": "1",
    "DISABLE_TELEMETRY": "1",
    "DISABLE_ERROR_REPORTING": "1",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
}

np = doc["network_policies"]
for g in ("model_providers", "github", "package_registries", "cdn_releases", "public_docs", "searxng_local", "gemini_google", "claude_auth", "codex_openai", "opencode_upstream"):
    assert g in np, f"missing base group {g}"
assert "penguintech_cloud" not in np
assert "aa_edge" not in np

mp_hosts = {e["host"] for e in np["model_providers"]["endpoints"]}
for h in ("claude.ai", "claude.com", "api.anthropic.com", "api.openai.com", "chatgpt.com", "generativelanguage.googleapis.com", "antigravity.google", "opencode.ai"):
    assert h in mp_hosts, f"missing upstream host {h} in model_providers"
pr_hosts = {e["host"] for e in np["package_registries"]["endpoints"]}
assert "index.crates.io" in pr_hosts, "missing index.crates.io in package_registries"

cdn_hosts = {e["host"] for e in np["cdn_releases"]["endpoints"]}
assert "gvisor.dev" in cdn_hosts and "storage.googleapis.com" in cdn_hosts

searx_eps = {(e["host"], e["port"], e.get("allow_private")) for e in np["searxng_local"]["endpoints"]}
assert ("host.gshell.internal", 18888, True) in searx_eps
assert ("host.openshell.internal", 18888, True) in searx_eps

# Git HTTPS remote helper allowlists and declarative GitHub MCP entry.
for section_name, section_map in (("network_policies", np), ("credentials", doc["credentials"])):
    gh_bins = {b["path"] for b in section_map["github"]["binaries"]}
    for helper in (
        "/usr/lib/git-core/git-remote-http",
        "/usr/lib/git-core/git-remote-https",
        "/usr/libexec/git-core/git-remote-http",
        "/usr/libexec/git-core/git-remote-https",
    ):
        assert helper in gh_bins, f"missing {helper} in {section_name}.github.binaries"

gh_mcp = doc["mcp_servers"]["github"]
assert gh_mcp["transport"] == "http"
assert gh_mcp["url"] == "https://api.githubcopilot.com/mcp/"
assert gh_mcp["auth"]["mode"] == "github_oauth2"

# Terminal capability & TUI pass-through checks.
for env_var in ("TERM_PROGRAM", "LC_CTYPE", "CLAUDE_CODE_NO_FLICKER"):
    assert env_var in doc["env"]["pass_through"], f"missing {env_var} in env.pass_through"

# PenguinTech org policy overlay checks.
assert {
    "host": "~/.agents",
    "guest": "/root/.agents",
    "read_only": True,
    "optional": True,
} in prof["filesystem_policy"]["mounts"]
assert {
    "host": "~/.agents",
    "guest": "/sandbox/.agents",
    "read_only": True,
    "optional": True,
} in prof["filesystem_policy"]["mounts"]
pnp = prof["network_policies"]
assert "penguintech_cloud" in pnp and "aa_edge" in pnp
aa_eps = {(e["host"], e["port"], e.get("allow_private")) for e in pnp["aa_edge"]["endpoints"]}
assert ("host.gshell.internal", 8785, True) in aa_eps
PY
then
  pass
else
  fail "agent-policy.yaml / penguintech profile schema validation failed"
fi

# 23. Validate daemon.toml (TOML) and searxng-settings.yml (YAML).
if python3 - "${REPO_ROOT}/config/gshell/daemon.toml" "${REPO_ROOT}/config/gshell/searxng-settings.yml" <<'PY'
import sys, tomllib, yaml

with open(sys.argv[1], "rb") as fh:
    daemon = tomllib.load(fh)
assert daemon["gshell"]["version"] == 1
assert daemon["gshell"]["daemon"]["compute_driver"] == "gvisor"
assert daemon["gshell"]["daemon"]["auth"]["allow_unauthenticated_users"] is False
assert daemon["gshell"]["daemon"]["auth"]["encrypt_ipc"] is True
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

# 29. Per-agent filtering in setup-gshell.sh installs only requested wrapper/alias and rejects unknown agents.
install_default_config "$REPO_ROOT" "$TMP/cfg_only_claude" "$TMP/bin_only_claude" 0 0 "claude" >/dev/null 2>&1
GSHELL_RC_FILE="$TMP/claude.bashrc" setup_shell_aliases "$TMP/bin_only_claude" "$TMP/cfg_only_claude" 0 "claude" >/dev/null 2>&1
if [ -x "$TMP/bin_only_claude/gshell-wrap-claude" ] \
  && [ ! -e "$TMP/bin_only_claude/gshell-wrap-codex" ] \
  && [ ! -e "$TMP/bin_only_claude/gshell-wrap-agy" ] \
  && [ ! -e "$TMP/bin_only_claude/gshell-wrap-opencode" ] \
  && grep -q "alias gs-claude=" "$TMP/claude.bashrc" \
  && ! grep -q "alias gs-codex=" "$TMP/claude.bashrc" \
  && ! grep -q "alias gs-agy=" "$TMP/claude.bashrc" \
  && ! grep -q "alias gs-opencode=" "$TMP/claude.bashrc" \
  && ! GSHELL_INSTALL_DIR="$TMP/bad_agent_bin" GSHELL_CONFIG_DIR="$TMP/bad_agent_cfg" bash "$SETUP_SCRIPT" --dry-run --agents bogus --skip-rootfs --skip-searxng >"$TMP/bad_agent.out" 2>&1; then
  pass
else
  fail "setup-gshell.sh --agents filtering or unknown-agent rejection failed"
fi

# 30. install-apparmor-ubuntu.sh --dry-run emits valid AppArmor 4.0 profile and rejects bad install dirs.
APPARMOR_SCRIPT="${REPO_ROOT}/scripts/install-apparmor-ubuntu.sh"
aa_ok=1
if bash "$APPARMOR_SCRIPT" --dry-run --install-dir "$TMP/bin" >"$TMP/aa_dry.out" 2>&1 \
  && grep -qF "abi <abi/4.0>," "$TMP/aa_dry.out" \
  && grep -qF "profile gshell $TMP/bin/{gshell,runsc,gvisor-bin/*} flags=(unconfined) {" "$TMP/aa_dry.out" \
  && grep -qF "userns," "$TMP/aa_dry.out" \
  && bash "$APPARMOR_SCRIPT" --dry-run --install-dir "/" >"$TMP/aa_root.out" 2>&1 \
  && grep -qF "profile gshell /{gshell,runsc,gvisor-bin/*} flags=(unconfined) {" "$TMP/aa_root.out" \
  && ! bash "$APPARMOR_SCRIPT" --dry-run --install-dir "relative/bin" >"$TMP/aa_bad1.out" 2>&1 \
  && ! bash "$APPARMOR_SCRIPT" --dry-run --install-dir "/tmp/bad dir" >"$TMP/aa_bad2.out" 2>&1 \
  && ! bash "$APPARMOR_SCRIPT" --dry-run --install-dir "/tmp/bad{glob}" >"$TMP/aa_bad3.out" 2>&1; then
  if command -v apparmor_parser >/dev/null 2>&1 && [ -f /etc/apparmor.d/abi/4.0 ]; then
    if ! apparmor_parser -Q -T -K "$TMP/aa_dry.out" >"$TMP/aa_parse.out" 2>&1; then
      aa_ok=0
    fi
  fi
else
  aa_ok=0
fi
if [ "$aa_ok" -eq 1 ]; then
  pass
else
  fail "install-apparmor-ubuntu.sh --dry-run or validation failed"
fi

# 31. verify-tools-digests.sh checks real manifest count, rejects file:// by default, verifies, updates, and fails on missing URL.
VERIFY_DIGESTS_SCRIPT="${REPO_ROOT}/scripts/verify-tools-digests.sh"
printf 'gshell-digest-fixture-v1\n' > "$TMP/fixture.bin"
fixture_sha="$(python3 -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$TMP/fixture.bin")"
bad_sha="0000000000000000000000000000000000000000000000000000000000000000"
cat > "$TMP/tools-fixture.yaml" <<EOF
# preserve this comment
version: 1
binaries:
  - name: fixture
    version: v1.0.0
    install_path: /usr/local/bin/fixture
    archive: raw
    platforms:
      amd64:
        url: file://${TMP}/fixture.bin
        sha256: ${fixture_sha}
EOF
cat > "$TMP/tools-bad-sha.yaml" <<EOF
# keep-comment
version: 1
binaries:
  - name: fixture
    version: v1.0.0
    install_path: /usr/local/bin/fixture
    archive: raw
    targets:
      amd64:
        url: file://${TMP}/fixture.bin
        sha256: ${bad_sha}
EOF
cat > "$TMP/tools-missing-url.yaml" <<EOF
# untouched-comment
version: 1
binaries:
  - name: fixture
    version: v1.0.0
    install_path: /usr/local/bin/fixture
    archive: raw
    platforms:
      amd64:
        url: file://${TMP}/does-not-exist.bin
        sha256: ${bad_sha}
EOF
if bash "$VERIFY_DIGESTS_SCRIPT" --dry-run >"$TMP/vd_dry.out" 2>&1 \
  && grep -qF "verify-tools-digests: examined=10 (dry-run)" "$TMP/vd_dry.out" \
  && ! bash "$VERIFY_DIGESTS_SCRIPT" --manifest "$TMP/tools-fixture.yaml" >"$TMP/vd_nofile.out" 2>&1 \
  && bash "$VERIFY_DIGESTS_SCRIPT" --allow-file-urls --manifest "$TMP/tools-fixture.yaml" >"$TMP/vd_ok.out" 2>&1 \
  && grep -qF "verify-tools-digests: examined=1 passed=1 failed=0" "$TMP/vd_ok.out" \
  && ! bash "$VERIFY_DIGESTS_SCRIPT" --allow-file-urls --manifest "$TMP/tools-bad-sha.yaml" >"$TMP/vd_mismatch.out" 2>&1 \
  && grep -qF "[MISMATCH]" "$TMP/vd_mismatch.out" \
  && grep -qF "pinned=${bad_sha}" "$TMP/vd_mismatch.out" \
  && grep -qF "actual=${fixture_sha}" "$TMP/vd_mismatch.out" \
  && bash "$VERIFY_DIGESTS_SCRIPT" --allow-file-urls --update --manifest "$TMP/tools-bad-sha.yaml" >"$TMP/vd_upd.out" 2>&1 \
  && grep -qF "[UPDATED]" "$TMP/vd_upd.out" \
  && grep -qF "# keep-comment" "$TMP/tools-bad-sha.yaml" \
  && bash "$VERIFY_DIGESTS_SCRIPT" --allow-file-urls --manifest "$TMP/tools-bad-sha.yaml" >"$TMP/vd_reverify.out" 2>&1 \
  && grep -qF "verify-tools-digests: examined=1 passed=1 failed=0" "$TMP/vd_reverify.out" \
  && ! bash "$VERIFY_DIGESTS_SCRIPT" --allow-file-urls --update --manifest "$TMP/tools-missing-url.yaml" >"$TMP/vd_missing.out" 2>&1 \
  && grep -qF "failed=1" "$TMP/vd_missing.out" \
  && grep -qF "$bad_sha" "$TMP/tools-missing-url.yaml"; then
  pass
else
  fail "verify-tools-digests.sh verification or update test failed"
fi

# 32. setup-gshell.sh --profile penguintech installs drop-ins, rejects unknown profile, and build-gshell-rootfs.sh forwards --overlay.
install_default_config "$REPO_ROOT" "$TMP/cfg_prof" "$TMP/bin_prof" 0 0 "claude" "penguintech" >/dev/null 2>&1
if [ -f "$TMP/cfg_prof/tools.d/10-profile-penguintech.yaml" ] \
  && [ -f "$TMP/cfg_prof/policy.d/10-profile-penguintech.yaml" ] \
  && ! install_default_config "$REPO_ROOT" "$TMP/cfg_bad_prof" "$TMP/bin_bad_prof" 0 0 "claude" "bogus" >/dev/null 2>&1 \
  && bash "$BUILD_ROOTFS_SCRIPT" --manifest "${REPO_ROOT}/config/gshell/tools.yaml" --overlay "${REPO_ROOT}/config/gshell/profiles/penguintech/tools.yaml" --rootfs "$TMP/ov/rootfs" --arch amd64 --dry-run >"$TMP/rootfs_ov.out" 2>&1 \
  && grep -qF -- "--overlay ${REPO_ROOT}/config/gshell/profiles/penguintech/tools.yaml" "$TMP/rootfs_ov.out"; then
  pass
else
  fail "setup-gshell.sh --profile or build-gshell-rootfs.sh --overlay forwarding failed"
fi

# 33. package-gshell.sh builds real .tar.gz + .deb + SHA256SUMS, fails loud on missing rpm packager, and weekly workflow YAML passes static audit.
PACKAGE_SCRIPT="${REPO_ROOT}/scripts/package-gshell.sh"
mkdir -p "$TMP/stub_bins" "$TMP/pkg_out" "$TMP/empty_path_bin"
for sb in gshell gshelld gshell-guest; do
  printf '#!/bin/sh\necho %s\n' "$sb" > "$TMP/stub_bins/$sb"
  chmod 0755 "$TMP/stub_bins/$sb"
done
pkg_ok=1
if bash "$PACKAGE_SCRIPT" --version "0.1.0-weekly.20261222" --os linux --arch amd64 --bin-dir "$TMP/stub_bins" --out-dir "$TMP/pkg_out" --formats tar.gz,deb >"$TMP/pkg.out" 2>&1 \
  && tar -tzf "$TMP/pkg_out/gshell-0.1.0-weekly.20261222-linux-amd64.tar.gz" >"$TMP/tar.list" \
  && grep -qF "bin/gshell" "$TMP/tar.list" \
  && grep -qF "config/profiles/penguintech/tools.yaml" "$TMP/tar.list" \
  && grep -qF "apparmor/gshell" "$TMP/tar.list" \
  && tar -xOzf "$TMP/pkg_out/gshell-0.1.0-weekly.20261222-linux-amd64.tar.gz" "gshell-0.1.0-weekly.20261222-linux-amd64/apparmor/gshell" >"$TMP/tar_aa.out" \
  && grep -qF "gvisor-bin/*" "$TMP/tar_aa.out" \
  && dpkg-deb --info "$TMP/pkg_out/gshell_0.1.0~weekly.20261222_amd64.deb" >"$TMP/deb.info" \
  && dpkg-deb --contents "$TMP/pkg_out/gshell_0.1.0~weekly.20261222_amd64.deb" >"$TMP/deb.list" \
  && grep -qF "./usr/bin/gshell" "$TMP/deb.list" \
  && grep -qF "./etc/apparmor.d/gshell" "$TMP/deb.list" \
  && grep -qF "./usr/lib/systemd/user/penguintech-gshelld.service" "$TMP/deb.list" \
  && grep -qF "./usr/share/gshell/config/profiles/penguintech/tools.yaml" "$TMP/deb.list" \
  && (cd "$TMP/pkg_out" && sha256sum -c SHA256SUMS-linux-amd64.txt >"$TMP/pkg_sum.out" 2>&1) \
  && ! env PATH="/usr/bin:/bin" NFPM_BIN="" bash "$PACKAGE_SCRIPT" --version "0.1.0" --os linux --arch amd64 --bin-dir "$TMP/stub_bins" --out-dir "$TMP/pkg_out_rpm" --formats rpm >"$TMP/pkg_rpm_fail.out" 2>&1 \
  && ! bash "$PACKAGE_SCRIPT" --version "0.1.0" --os darwin --arch amd64 --bin-dir "$TMP/stub_bins" --out-dir "$TMP/pkg_out_mac" --formats tar.gz >"$TMP/pkg_mac_fail.out" 2>&1; then
  if ! python3 - "${REPO_ROOT}/../.github/workflows/gshell-weekly-packages.yml" <<'PY'
import re, sys, yaml

path = sys.argv[1]
raw = open(path, "r", encoding="utf-8").read()
assert "sudo " not in raw, "workflow must not use sudo"
doc = yaml.safe_load(raw)
assert "schedule" in doc.get("on", doc.get(True, {}))
jobs = doc["jobs"]
for name in ("prepare", "build-linux", "build-macos-arm64", "publish"):
    assert name in jobs, f"missing job {name}"
assert jobs["prepare"]["runs-on"]["group"] == "dal2alpha"
assert jobs["publish"]["runs-on"]["group"] == "dal2alpha"
assert "dal2alpha" in str(jobs["build-linux"]["runs-on"])
assert "dal2-alpha-arm64" in str(jobs["build-linux"]["runs-on"])
assert jobs["build-macos-arm64"]["runs-on"] == "macos-15"

uses_count = 0
for jname, job in jobs.items():
    for step in job.get("steps", []):
        uses = step.get("uses")
        if uses:
            uses_count += 1
            assert re.fullmatch(r"[^@]+@[0-9a-f]{40}", uses), f"unpinned action in {jname}: {uses}"
assert uses_count >= 5, f"expected >=5 pinned uses entries, got {uses_count}"
PY
  then
    pkg_ok=0
  fi
else
  pkg_ok=0
fi
if [ "$pkg_ok" -eq 1 ]; then
  pass
else
  fail "package-gshell.sh or gshell-weekly-packages.yml validation failed"
fi

# 34. Validate test/live-sandbox-test.sh CLI help, dry-run output, CapEff check, one_line log stripping, and unknown-flag failure.
LIVE_TEST_SCRIPT="${REPO_ROOT}/test/live-sandbox-test.sh"
one_line_check_out="$(bash -c '
  set -euo pipefail
  eval "$(sed -n "/^one_line() {/,/^}/p" "$1")"
  sample="$(printf "%s\n%s\n%s\n%s\n" \
    "{\"fields\":{\"base\":\"/tmp/a\",\"count\":1},\"level\":\"DEBUG\",\"message\":\"discovered manifest overlay files\"}" \
    "{\"fields\":{\"base\":\"/tmp/a\",\"overlays\":1},\"level\":\"DEBUG\",\"message\":\"loaded layered YAML manifest\"}" \
    "Running as unit: run-p123.scope; invocation ID: abc" \
    "gshell-guest error: failed to spawn command: EPERM")"
  one_line "$sample"
' _ "$LIVE_TEST_SCRIPT" 2>&1)"
if [ -x "$LIVE_TEST_SCRIPT" ] \
  && bash "$LIVE_TEST_SCRIPT" --help >"$TMP/live_help.out" 2>&1 \
  && grep -qF -- "--prefix" "$TMP/live_help.out" \
  && grep -qF -- "--refresh" "$TMP/live_help.out" \
  && grep -qF -- "--standalone" "$TMP/live_help.out" \
  && bash "$LIVE_TEST_SCRIPT" --dry-run --prefix /tmp/gshell-try --refresh --agent claude >"$TMP/live_dry.out" 2>&1 \
  && grep -qF "/tmp/gshell-try/bin/gshell" "$TMP/live_dry.out" \
  && grep -qF -- "--skip-aliases" "$TMP/live_dry.out" \
  && grep -qF -- "--skip-mcp" "$TMP/live_dry.out" \
  && grep -qF "safe_fetch_mcp" "$TMP/live_dry.out" \
  && grep -qF "git_subdir_and_https" "$TMP/live_dry.out" \
  && grep -qF "github_mcp_gateway" "$TMP/live_dry.out" \
  && grep -qF "bwrap" "$TMP/live_dry.out" \
  && grep -qF "landlock" "$TMP/live_dry.out" \
  && grep -qF "daemon stop" "${REPO_ROOT}/scripts/setup-gshell.sh" \
  && grep -qF "MainPID" "${REPO_ROOT}/scripts/setup-gshell.sh" \
  && grep -qF "evil.example.org" "$TMP/live_dry.out" \
  && grep -qF "egress_allow" "$TMP/live_dry.out" \
  && grep -qF "api.anthropic.com" "$TMP/live_dry.out" \
  && bash "$LIVE_TEST_SCRIPT" --dry-run --prefix /tmp/gshell-try --refresh --agent agy >"$TMP/live_agy_dry.out" 2>&1 \
  && grep -qF "generativelanguage.googleapis.com" "$TMP/live_agy_dry.out" \
  && grep -qF "dbus_keyring" "$TMP/live_agy_dry.out" \
  && grep -qF "git_hooks_and_sign" "$TMP/live_agy_dry.out" \
  && ( [ "$(uname -s)" != "Linux" ] || ( grep -qF "rootfs_mode: host" "$TMP/live_dry.out" && ! grep -qF "rootfs build" "$TMP/live_dry.out" ) ) \
  && bash "$LIVE_TEST_SCRIPT" --dry-run --prefix /tmp/gshell-try --rootfs-mode image --refresh --agent claude >"$TMP/live_img_dry.out" 2>&1 \
  && grep -qF "rootfs_mode: image" "$TMP/live_img_dry.out" \
  && grep -qF "tools sync" "$TMP/live_img_dry.out" \
  && bash "$LIVE_TEST_SCRIPT" --dry-run --prefix /tmp/gshell-try --rebuild-rootfs --agent claude >"$TMP/live_rebuild_dry.out" 2>&1 \
  && grep -qF "rootfs build" "$TMP/live_rebuild_dry.out" \
  && grep -qF "rootfs_needs_rebuild" "$LIVE_TEST_SCRIPT" \
  && grep -qF "CapEff:" "$LIVE_TEST_SCRIPT" \
  && grep -qF "0000000000000000" "$LIVE_TEST_SCRIPT" \
  && [ "$one_line_check_out" = "gshell-guest error: failed to spawn command: EPERM" ] \
  && ! bash "$LIVE_TEST_SCRIPT" --bogus-flag >"$TMP/live_bad.out" 2>&1; then
  pass
else
  fail "live-sandbox-test.sh CLI/dry-run/CapEff/one_line validation failed (one_line='$one_line_check_out')"
fi

# 35. configure_agent_mcp_servers registers penguintech-safe-fetch and github across all 4 agents without clobbering existing config and honors force_cfg.
FAKE_MCP_HOME="$TMP/fake_mcp_home"
mkdir -p "$FAKE_MCP_HOME/.codex" "$FAKE_MCP_HOME/.gemini/config" "$FAKE_MCP_HOME/.config/opencode"
printf '{"oauthAccount":{"id":"keep-me"},"mcpServers":{"other":{"command":"x","args":[]}}}\n' > "$FAKE_MCP_HOME/.claude.json"
printf '[model]\nname = "gpt"\n\n[mcp_servers.existing]\ncommand = "keep"\nargs = []\n' > "$FAKE_MCP_HOME/.codex/config.toml"
printf '{"mcpServers":{"other":{"command":"y","args":[]}}}\n' > "$FAKE_MCP_HOME/.gemini/config/mcp_config.json"
printf '{"mcp":{"other":{"type":"local","command":["z"],"enabled":true}}}\n' > "$FAKE_MCP_HOME/.config/opencode/opencode.json"
mcp_cfg_ok=1
if HOME="$FAKE_MCP_HOME" bash -c '
  set -euo pipefail
  source "$1"
  configure_agent_mcp_servers "/tmp/bin" 0 0 "claude,codex,agy,opencode"
  # Re-run with force=0 should preserve custom overrides.
  python3 - "$HOME/.claude.json" <<'\''PY'\''
import json, sys
p = sys.argv[1]
d = json.load(open(p, "r", encoding="utf-8"))
d["mcpServers"]["penguintech-safe-fetch"] = {"type": "stdio", "command": "custom-mcp", "args": []}
d["mcpServers"]["github"] = {"type": "stdio", "command": "custom-gh", "args": []}
json.dump(d, open(p, "w", encoding="utf-8"))
PY
  configure_agent_mcp_servers "/tmp/bin" 0 0 "claude,codex,agy,opencode"
' _ "$SETUP_SCRIPT" >"$TMP/mcp_cfg.out" 2>&1; then
  if ! python3 - "$FAKE_MCP_HOME" <<'PY'
import json, os, sys
home = sys.argv[1]
c = json.load(open(os.path.join(home, ".claude.json"), encoding="utf-8"))
assert c["oauthAccount"]["id"] == "keep-me"
assert c["mcpServers"]["other"]["command"] == "x"
assert c["mcpServers"]["penguintech-safe-fetch"]["command"] == "custom-mcp", c
assert c["mcpServers"]["github"]["command"] == "custom-gh", c
a = json.load(open(os.path.join(home, ".gemini/config/mcp_config.json"), encoding="utf-8"))
assert a["mcpServers"]["other"]["command"] == "y"
assert a["mcpServers"]["penguintech-safe-fetch"] == {"command": "gshell-safe-fetch-mcp", "args": []}
assert a["mcpServers"]["github"] == {"command": "gshell-mcp-bridge", "args": ["--server", "github"]}
o = json.load(open(os.path.join(home, ".config/opencode/opencode.json"), encoding="utf-8"))
assert o["mcp"]["other"]["command"] == ["z"]
assert o["mcp"]["penguintech-safe-fetch"] == {"type": "local", "command": ["gshell-safe-fetch-mcp"], "enabled": True}
assert o["mcp"]["github"] == {"type": "local", "command": ["gshell-mcp-bridge", "--server", "github"], "enabled": True}
t = open(os.path.join(home, ".codex/config.toml"), encoding="utf-8").read()
assert "[mcp_servers.existing]" in t and "[mcp_servers.penguintech-safe-fetch]" in t and "[mcp_servers.github]" in t
PY
  then
    mcp_cfg_ok=0
  fi
  if [ "$mcp_cfg_ok" -eq 1 ] && HOME="$FAKE_MCP_HOME" bash -c '
    set -euo pipefail
    source "$1"
    configure_agent_mcp_servers "/tmp/bin" 0 1 "claude,codex"
  ' _ "$SETUP_SCRIPT" >"$TMP/mcp_cfg_force.out" 2>&1; then
    if ! python3 - "$FAKE_MCP_HOME" <<'PY'
import json, os, sys
home = sys.argv[1]
c = json.load(open(os.path.join(home, ".claude.json"), encoding="utf-8"))
assert c["mcpServers"]["penguintech-safe-fetch"]["command"] == "gshell-safe-fetch-mcp", c
assert c["mcpServers"]["github"] == {"type": "stdio", "command": "gshell-mcp-bridge", "args": ["--server", "github"]}, c
t = open(os.path.join(home, ".codex/config.toml"), encoding="utf-8").read()
assert t.count("[mcp_servers.penguintech-safe-fetch]") == 1, t
assert t.count("[mcp_servers.github]") == 1, t
assert "command = \"gshell-safe-fetch-mcp\"" in t, t
assert "command = \"gshell-mcp-bridge\"" in t, t
PY
    then
      mcp_cfg_ok=0
    fi
  else
    mcp_cfg_ok=0
  fi
else
  mcp_cfg_ok=0
fi
if [ "$mcp_cfg_ok" -eq 1 ]; then
  pass
else
  fail "configure_agent_mcp_servers failed validation"
fi

# 23. `make firecrawl` runs only the Firecrawl step, and a dry run writes nothing.
FC_DRY_CFG="$TMP/dry_cfg_fc"
if GSHELL_INSTALL_DIR="$TMP/dry_bin_fc" GSHELL_CONFIG_DIR="$FC_DRY_CFG" \
  make --no-print-directory -C "$REPO_ROOT" firecrawl FIRECRAWL_ARGS=--dry-run >"$TMP/dry_fc.out" 2>&1 \
  && grep -q "\[dry-run\] Would install opt-in Firecrawl" "$TMP/dry_fc.out" \
  && ! grep -qiE "gvisor|searxng|rootfs|Install directory" "$TMP/dry_fc.out" \
  && [ ! -e "$FC_DRY_CFG" ] && [ ! -e "$TMP/dry_bin_fc" ]; then
  pass
else
  cat "$TMP/dry_fc.out" >&2
  fail "make firecrawl did not run the Firecrawl step alone"
fi

# 24. `make setup` never touches Firecrawl.
if make -n -C "$REPO_ROOT" setup >"$TMP/make_setup.out" 2>&1 \
  && GSHELL_INSTALL_DIR="$TMP/dry_bin_nofc" GSHELL_CONFIG_DIR="$TMP/dry_cfg_nofc" bash -c \
  'uname() { if [ "$1" = -s ]; then echo Linux; else echo x86_64; fi; }; export -f uname; exec bash "$0" --dry-run --skip-rootfs --skip-searxng --skip-gvisor' \
  "$SETUP_SCRIPT" >"$TMP/dry_nofc.out" 2>&1 \
  && ! grep -qi "firecrawl" "$TMP/make_setup.out" "$TMP/dry_nofc.out"; then
  pass
else
  fail "make setup failed or mentions Firecrawl"
fi

# 25. compose.yaml structure: egress/ingress only on edge, backend internal, single loopback port,
#     every image digest-pinned or a required variable, required secrets have no defaults.
if python3 - "${REPO_ROOT}/config/gshell/firecrawl/compose.yaml" >"$TMP/fc_compose.out" 2>&1 <<'PY'
import re, sys
import yaml

with open(sys.argv[1], encoding="utf-8") as fh:
    doc = yaml.safe_load(fh)

assert doc.get("name") == "penguintech-firecrawl", "project name"
nets = doc["networks"]
assert nets["backend"].get("internal") is True, "backend must be internal"
assert not nets["edge"].get("internal", False), "edge must be a normal bridge"

services = doc["services"]
for absent in ("foundationdb", "foundationdb-init"):
    assert absent not in services, absent
for name in ("api", "playwright-service", "redis", "rabbitmq", "nuq-postgres", "egress-proxy", "ingress"):
    assert name in services, name

on_edge = {n for n, s in services.items() if "edge" in (s.get("networks") or [])}
assert on_edge == {"egress-proxy", "ingress"}, on_edge
for name, svc in services.items():
    assert "backend" in (svc.get("networks") or []), name + " must join backend"
    if name not in on_edge:
        assert "ports" not in svc and "extra_hosts" not in svc, name + " has host ports or extra_hosts"

published = []
for name, svc in services.items():
    for p in svc.get("ports") or []:
        published.append((name, str(p)))
assert published == [("ingress", "127.0.0.1:18889:3002")], published

digest = re.compile(r"^[a-z0-9./-]+(:[A-Za-z0-9._-]+)?@sha256:[0-9a-f]{64}$")
required = re.compile(r"^\$\{[A-Z_][A-Z0-9_]*:\?[^}]*\}$")
for name, svc in services.items():
    image = svc.get("image")
    if image is None:
        continue
    assert digest.match(image) or required.match(image), name + " image not pinned: " + image

for key in ("POSTGRES_PASSWORD", "BULL_AUTH_KEY"):
    seen = False
    for name, svc in services.items():
        env = svc.get("environment") or {}
        if isinstance(env, dict) and key in env:
            seen = True
            assert str(env[key]).strip('"') == "${%s:?}" % key, (name, key, env[key])
    assert seen, key

for name in ("egress-proxy", "ingress"):
    svc = services[name]
    assert svc.get("read_only") is True, name + " read_only"
    assert str(svc.get("user")) == "65534:65534", name + " user"
    assert svc.get("cap_drop") == ["ALL"], name + " cap_drop"
    assert "no-new-privileges:true" in (svc.get("security_opt") or []), name + " no-new-privileges"
    assert svc.get("healthcheck"), name + " healthcheck"
PY
then
  pass
else
  cat "$TMP/fc_compose.out" >&2
  fail "firecrawl compose.yaml structural check failed"
fi

# 26. setup_firecrawl keeps the stack only when direct egress is proven blocked.
FC_BIN="$TMP/fc_bin"
mkdir -p "$FC_BIN"
cat > "$FC_BIN/nerdctl" <<'FAKE_RT'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_LOG"
case "$*" in
  "image inspect"*) echo "docker.io/library/x@sha256:abc " ;;
  *" exec "*playwright-service*) printf '%s\n' "$FAKE_PLAYWRIGHT" ;;
  *" exec "*) printf '%s\n' "$FAKE_API" ;;
esac
FAKE_RT
chmod +x "$FC_BIN/nerdctl"
fc_case() { # <name> <api probe> <playwright probe> <expected rc: 0|1> <expected down calls>
  local rc=0 downs
  FAKE_API="$2" FAKE_PLAYWRIGHT="$3" FAKE_LOG="$TMP/fc_$1.log" PATH="$FC_BIN:$PATH" GSHELL_FIRECRAWL_PROBE_DELAY=0 \
    bash -c 'source "$1"; setup_firecrawl "$2" "$3" 0' fc-test "$SETUP_SCRIPT" "$REPO_ROOT" "$TMP/fc_$1_cfg" \
    >"$TMP/fc_$1.out" 2>&1 || rc=1
  downs="$(grep -c ' down' "$TMP/fc_$1.log" || true)"
  if [ "$rc" = "$4" ] && [ "$downs" = "$5" ]; then
    pass
  else
    cat "$TMP/fc_$1.out" >&2
    fail "firecrawl egress check '$1': rc=$rc downs=$downs (expected rc=$4 downs=$5)"
  fi
}
fc_case blocked egress-blocked egress-blocked 0 0
fc_case api_open egress-open egress-blocked 1 1
fc_case browser_open egress-blocked egress-open 1 1
fc_case unknown "" "" 1 1

# 27. update-gshell.sh --help, --dry-run, selective --agents/--skip-* flags, and invalid agent rejection.
UPDATE_SCRIPT="${REPO_ROOT}/scripts/update-gshell.sh"
if [ -x "$UPDATE_SCRIPT" ] \
  && bash "$UPDATE_SCRIPT" --help >"$TMP/upd_help.out" 2>&1 \
  && grep -qF "update-gshell.sh" "$TMP/upd_help.out" \
  && bash "$UPDATE_SCRIPT" --dry-run --profile penguintech --agents claude,codex,agy --install-dir "$TMP/upd_bin" --config-dir "$TMP/upd_cfg" >"$TMP/upd_dry.out" 2>&1 \
  && grep -qF "setup-gshell.sh --profile penguintech --force-config --skip-rootfs --skip-searxng" "$TMP/upd_dry.out" \
  && grep -qF "install-apparmor-ubuntu.sh --install-dir $TMP/upd_bin" "$TMP/upd_dry.out" \
  && grep -qF "live-sandbox-test.sh --agent agy" "$TMP/upd_dry.out" \
  && grep -qF "setup-orca.sh --install-dir $TMP/upd_bin --agents claude,codex,agy --force --skip-if-running --dry-run" "$TMP/upd_dry.out" \
  && bash "$UPDATE_SCRIPT" --dry-run --skip-live --skip-orca --skip-apparmor --install-dir "$TMP/upd_bin" --config-dir "$TMP/upd_cfg" >"$TMP/upd_skip.out" 2>&1 \
  && ! grep -qF "live-sandbox-test.sh" "$TMP/upd_skip.out" \
  && ! grep -qF "setup-orca.sh" "$TMP/upd_skip.out" \
  && ! bash "$UPDATE_SCRIPT" --dry-run --agents bogus >"$TMP/upd_bad.out" 2>&1; then
  pass
else
  fail "update-gshell.sh --help / --dry-run / --skip-* / invalid agent validation failed"
fi

echo "gshell scripts tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ] && [ "$PASS" -ge 25 ] || exit 1
