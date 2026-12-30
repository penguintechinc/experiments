#!/usr/bin/env bash
#
# test-safe-docker-setup.sh — Offline tests for scripts/setup-safe-docker.sh (Linux).
# Uses fake uname, id, docker, nerdctl, systemctl, curl and containerd-shim executables,
# fake /proc and /sys files, temp homes, and a stub selftest module (GSHELL_SAFE_DOCKER_MODULE).
# Never runs a container, never touches system settings.
#
# Bash 3.2 compatible.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$HERE/.." && pwd)"
SETUP="${REPO_ROOT}/scripts/setup-safe-docker.sh"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

PASS=0
FAIL=0
pass() { PASS=$((PASS + 1)); }
fail() { FAIL=$((FAIL + 1)); echo "FAIL: $1" >&2; }

PY="$(command -v python3)"
DIGEST="$(printf '%064d' 7)"
PY_REF="docker.io/library/python@sha256:${DIGEST}"
ROOTLESS='{"SecurityOptions":["name=seccomp,profile=builtin","name=rootless"],"Runtimes":{"runc":{},"runsc":{"path":"/usr/local/bin/runsc"}}}'
ROOTFUL='{"SecurityOptions":["name=seccomp,profile=builtin"],"Runtimes":{"runc":{},"runsc":{"path":"/usr/local/bin/runsc"}}}'
NO_RUNSC='{"SecurityOptions":["name=rootless"],"Runtimes":{"runc":{}}}'
# Real `nerdctl info` on rootless containerd lists no Runtimes key.
NERD_ROOTLESS='{"SecurityOptions":["name=rootless"]}'

# ---- fake executables -------------------------------------------------------
cat > "$TMP/fake-engine" <<'EOF'
#!/usr/bin/env bash
name="$(basename "$0")"
printf '%s DOCKER_HOST=%s %s\n' "$name" "${DOCKER_HOST:-}" "$*" >> "${FAKE_LOG:?}"
case "${1:-}" in
  info)
    if [ -n "${FAKE_DOWN:-}" ] && [ -e "$FAKE_DOWN" ]; then exit 1; fi
    # A unix DOCKER_HOST must name an existing socket, as the real client requires.
    case "${DOCKER_HOST:-}" in
      unix://?*) [ -S "${DOCKER_HOST#unix://}" ] || exit 1 ;;
    esac
    if [ "$name" = nerdctl ]; then
      printf '%s\n' "$FAKE_NERDCTL_INFO"
    else
      printf '%s\n' "$FAKE_DOCKER_INFO"
    fi ;;
  pull) exit 0 ;;
  image) printf 'docker.io/library/python@sha256:%s \n' "$FAKE_DIGEST" ;;
esac
exit 0
EOF

cat > "$TMP/fake-uname" <<'EOF'
#!/usr/bin/env bash
case "${1:-}" in
  -s) echo "$FAKE_OS" ;;
  -m) echo "$FAKE_ARCH" ;;
  *) exec /usr/bin/uname "$@" ;;
esac
EOF

cat > "$TMP/fake-systemctl" <<'EOF'
#!/usr/bin/env bash
printf 'systemctl %s\n' "$*" >> "${FAKE_LOG:?}"
case "$*" in
  "--user cat "*) [ -n "${FAKE_UNIT:-}" ] || exit 1 ;;
  "--user start "*)
    if [ -n "${FAKE_DOWN:-}" ]; then rm -f "$FAKE_DOWN"; fi ;;
  "--user show-environment") printf 'PATH=%s\n' "${FAKE_USER_PATH:-}" ;;
  "--user show containerd.service -p Environment --value")
    # A unit drop-in under $HOME overrides the unit's Environment, as systemd would.
    dropin="$HOME/.config/systemd/user/containerd.service.d/gshell-shim.conf"
    if [ -f "$dropin" ]; then sed -n 's/^Environment=//p' "$dropin"; else printf '%s\n' "${FAKE_SERVICE_ENV:-}"; fi ;;
esac
exit 0
EOF

cat > "$TMP/fake-curl" <<'EOF'
#!/usr/bin/env bash
# Writes junk to the -o target: the checksum must fail and the script must print manual steps.
while [ $# -gt 0 ]; do
  if [ "$1" = -o ]; then printf 'not a tarball' > "$2"; fi
  shift
done
exit 0
EOF

cat > "$TMP/fake-shim" <<'EOF'
#!/bin/sh
exit 0
EOF

cat > "$TMP/stub_module.py" <<'EOF'
import json, os, sys
if sys.argv[1:3] != ["selftest", "--config"] or len(sys.argv) != 4:
    sys.exit(2)
cfg = json.load(open(sys.argv[3]))
with open(os.environ["STUB_LOG"], "a") as f:
    f.write(sys.argv[3] + " " + str(cfg.get("engine_kind")) + "\n")
sys.exit(int(os.environ.get("STUB_RC", "0")))
EOF

cat > "$TMP/check.py" <<'EOF'
import json, os, stat, sys
BUILDER = "ghcr.io/osscontainertools/kaniko@sha256:2084151adcfcc56b8809a229d21511e799c90b13f10bc8ecc8c4e2a010367bc5"
REGISTRIES = ["docker.io", "ghcr.io", "quay.io", "gcr.io", "public.ecr.aws", "mcr.microsoft.com", "registry.k8s.io"]
cmd = sys.argv[1]
if cmd == "mode":
    got = stat.S_IMODE(os.stat(sys.argv[2]).st_mode)
    sys.exit(0 if got == int(sys.argv[3], 8) else 1)
if cmd == "happy":
    cfg, engine, kind, sock, xdg, project, state, digest = sys.argv[2:10]
    want = {"version": 1, "engine": engine, "engine_kind": kind,
            "runtime": "runsc" if kind == "docker" else "io.containerd.runsc.v1",
            "xdg_runtime_dir": xdg, "project_root": project, "state_dir": state,
            "egress_proxy": state + "/egress_proxy.py", "python_image": digest,
            "builder_image": BUILDER, "registries": REGISTRIES}
    if kind == "docker":
        want["socket"] = sock
    sys.exit(0 if json.load(open(cfg)) == want else 1)
EOF
chmod 0755 "$TMP/fake-engine" "$TMP/fake-uname" "$TMP/fake-systemctl" "$TMP/fake-curl" "$TMP/fake-shim" "$TMP/check.py" "$TMP/stub_module.py"

# ---- helpers ----------------------------------------------------------------
new_case() {
  CASE_DIR="$(mktemp -d "$TMP/case.XXXXXX")"
  HOME_T="$CASE_DIR/home"; mkdir -p "$HOME_T"
  PROJ="$CASE_DIR/project"; mkdir -p "$PROJ"; PROJ="$(cd "$PROJ" && pwd -P)"
  BIN="$CASE_DIR/bin"; mkdir -p "$BIN"
  # Only fakes are created and made executable; the python3 symlink points at the real binary,
  # which must never be chmod'ed or written.
  ln -s "$PY" "$BIN/python3"
  printf '%s\n' '#!/bin/sh' 'exit 0' > "$BIN/runsc"
  cp "$TMP/fake-uname" "$BIN/uname"
  cp "$TMP/fake-systemctl" "$BIN/systemctl"
  cp "$TMP/fake-curl" "$BIN/curl"
  cp "$TMP/fake-shim" "$BIN/containerd-shim-runsc-v1"
  printf '#!/bin/sh\necho 1000\n' > "$BIN/id"
  # sudo must never run; this fake only records the attempt.
  cat > "$BIN/sudo" <<'EOF'
#!/bin/sh
echo "sudo $*" >> "${FAKE_LOG:?}"
exit 1
EOF
  chmod 0755 "$BIN/uname" "$BIN/systemctl" "$BIN/curl" "$BIN/containerd-shim-runsc-v1" "$BIN/id" "$BIN/sudo" "$BIN/runsc"
  XDG="$CASE_DIR/xdg"; mkdir -p "$XDG"; chmod 700 "$XDG"
  python3 -I -c 'import socket,sys; s=socket.socket(socket.AF_UNIX); s.bind(sys.argv[1])' "$XDG/docker.sock"
  INST="$CASE_DIR/install"; LOG="$CASE_DIR/engine.log"; : > "$LOG"
  STUB="$TMP/stub_module.py"; STUB_LOG="$CASE_DIR/stub.log"; STUB_RC=0
  CG="$CASE_DIR/cg"; mkdir -p "$CG/user.slice/user-1000.slice/user@1000.service"
  echo "cpuset cpu io memory pids" > "$CG/cgroup.controllers"
  echo "cpuset cpu io memory pids" > "$CG/user.slice/user-1000.slice/user@1000.service/cgroup.controllers"
  APP="$CASE_DIR/apparmor"; echo 0 > "$APP"
  FAKE_OS=Linux; FAKE_ARCH=x86_64; FAKE_DIGEST="$DIGEST"
  FAKE_DOCKER_INFO="$ROOTLESS"; FAKE_NERDCTL_INFO="$NERD_ROOTLESS"; FAKE_SERVICE_ENV=""
  FAKE_USER_PATH="$BIN:/usr/bin:/bin"
  FAKE_DOWN=""; FAKE_UNIT=""; DOCKER_HOST_VAL=""
  CFG="$HOME_T/.config/gshell/safe-docker.json"
  STATE="$HOME_T/.local/state/gshell/safe-docker"
  RC=0
}

use_engine() { # <docker|nerdctl> ...
  local e
  for e in "$@"; do cp "$TMP/fake-engine" "$BIN/$e"; chmod 0755 "$BIN/$e"; done
}

run_setup() { # args -> RC, $CASE_DIR/out
  RC=0
  env -i PATH="$BIN:/usr/bin:/bin" HOME="$HOME_T" GSHELL_SAFE_DOCKER_HOME="$HOME_T" \
    GSHELL_INSTALL_DIR="$INST" XDG_RUNTIME_DIR="$XDG" FAKE_LOG="$LOG" \
    FAKE_OS="$FAKE_OS" FAKE_ARCH="$FAKE_ARCH" FAKE_DIGEST="$FAKE_DIGEST" \
    FAKE_DOCKER_INFO="$FAKE_DOCKER_INFO" FAKE_NERDCTL_INFO="$FAKE_NERDCTL_INFO" \
    FAKE_DOWN="$FAKE_DOWN" FAKE_UNIT="$FAKE_UNIT" FAKE_USER_PATH="$FAKE_USER_PATH" FAKE_SERVICE_ENV="$FAKE_SERVICE_ENV" \
    STUB_RC="$STUB_RC" STUB_LOG="$STUB_LOG" GSHELL_SAFE_DOCKER_MODULE="$STUB" \
    GSHELL_SAFE_DOCKER_WAIT_SECONDS=0 \
    GSHELL_SAFE_DOCKER_CGROUP_ROOT="$CG" GSHELL_SAFE_DOCKER_PROC_APPARMOR="$APP" \
    ${DOCKER_HOST_VAL:+"DOCKER_HOST=$DOCKER_HOST_VAL"} \
    bash "$SETUP" "$@" >"$CASE_DIR/out" 2>&1 || RC=$?
}

expect_refused() { # <name> <pattern>: non-zero exit, message matches, no config written
  if [ "$RC" -ne 0 ] && grep -q -- "$2" "$CASE_DIR/out" && [ ! -e "$CFG" ]; then
    pass
  else
    cat "$CASE_DIR/out" >&2
    fail "$1 (rc=$RC, expected refusal matching '$2' and no config)"
  fi
}

expect_happy() { # <name> <engine kind> <socket|->
  local eng="$BIN/$2"
  if [ "$RC" = 0 ] && python3 -I "$TMP/check.py" happy "$CFG" "$eng" "$2" "$3" "$XDG" "$PROJ" "$STATE" "$PY_REF" \
     && python3 -I "$TMP/check.py" mode "$CFG" 600 \
     && python3 -I "$TMP/check.py" mode "$INST/gshell_safe_docker.py" 644 \
     && python3 -I "$TMP/check.py" mode "$STATE/egress_proxy.py" 644 \
     && python3 -I "$TMP/check.py" mode "$STATE" 700 \
     && cmp -s "$STUB" "$INST/gshell_safe_docker.py" \
     && grep -q " $2\$" "$STUB_LOG"; then
    pass
  else
    cat "$CASE_DIR/out" >&2
    fail "$1: happy path config/modes/selftest mismatch (rc=$RC)"
  fi
}

# ---- 1. help ----------------------------------------------------------------
if bash "$SETUP" --help >"$TMP/help.out" 2>&1 && grep -q -- "--root" "$TMP/help.out"; then
  pass
else
  fail "--help does not print usage"
fi

# ---- 2. docker only, rootless socket: happy path ------------------------------
new_case; use_engine docker
run_setup --root "$PROJ"
expect_happy "docker-only happy path" docker "$XDG/docker.sock"

# ---- 3. nerdctl only: happy path (no socket key) ------------------------------
new_case; use_engine nerdctl
run_setup --root "$PROJ"
expect_happy "nerdctl-only happy path" nerdctl -

# ---- 4. both qualify: nerdctl is the default -----------------------------------
new_case; use_engine docker nerdctl
run_setup --root "$PROJ"
if [ "$RC" = 0 ] && grep -q 'chose nerdctl' "$CASE_DIR/out" && grep -q '"engine_kind": "nerdctl"' "$CFG"; then
  pass
else
  cat "$CASE_DIR/out" >&2; fail "both engines qualify: nerdctl not chosen by default (rc=$RC)"
fi

# ---- 5. both qualify: existing config wins ------------------------------------
new_case; use_engine docker nerdctl
run_setup --root "$PROJ" --engine docker
run_setup --root "$PROJ"
if [ "$RC" = 0 ] && grep -q '"engine_kind": "docker"' "$CFG"; then
  pass
else
  cat "$CASE_DIR/out" >&2; fail "existing config engine did not win when both qualify (rc=$RC)"
fi

# ---- 6. docker rootful/absent, rootless nerdctl: nerdctl chosen ---------------
new_case; use_engine docker nerdctl
rm -f "$XDG/docker.sock"
FAKE_DOCKER_INFO="$ROOTFUL"
run_setup --root "$PROJ"
expect_happy "rootless nerdctl when docker has no rootless socket" nerdctl -

# ---- 7. rootless socket used even when default docker is rootful -------------
new_case; use_engine docker
FAKE_DOCKER_INFO="$ROOTFUL"
DOCKER_HOST_VAL=""
run_setup --root "$PROJ"
if [ "$RC" != 0 ] && ! grep -q 'DOCKER_HOST=tcp' "$LOG"; then pass; else fail "rootless socket must not be used when it reports rootful (rc=$RC)"; fi
new_case; use_engine docker
DOCKER_HOST_VAL="unix://$XDG/docker.sock"
run_setup --root "$PROJ"
expect_happy "DOCKER_HOST unix rootless socket used" docker "$XDG/docker.sock"

# ---- 8. tcp DOCKER_HOST disqualifies only that value --------------------------
new_case; use_engine docker
DOCKER_HOST_VAL="tcp://127.0.0.1:2375"
run_setup --root "$PROJ"
expect_happy "tcp DOCKER_HOST ignored, rootless socket used" docker "$XDG/docker.sock"
if grep -q 'DOCKER_HOST=tcp' "$LOG"; then fail "tcp DOCKER_HOST was contacted"; else pass; fi

# ---- 9. stopped rootless user service is started and re-checked --------------
new_case; use_engine docker
FAKE_DOWN="$CASE_DIR/down"; : > "$FAKE_DOWN"; FAKE_UNIT=1
run_setup --root "$PROJ"
if [ "$RC" = 0 ] && grep -q 'systemctl --user start docker' "$LOG" && [ ! -e "$FAKE_DOWN" ] && [ -e "$CFG" ]; then
  pass
else
  cat "$CASE_DIR/out" >&2; fail "stopped docker user service was not started (rc=$RC)"
fi

# ---- 10. dry-run never starts services ---------------------------------------
new_case; use_engine docker
FAKE_DOWN="$CASE_DIR/down"; : > "$FAKE_DOWN"; FAKE_UNIT=1
run_setup --root "$PROJ" --dry-run
if [ "$RC" != 0 ] && ! grep -q 'systemctl --user start' "$LOG" && [ -e "$FAKE_DOWN" ] && [ ! -e "$CFG" ]; then
  pass
else
  cat "$CASE_DIR/out" >&2; fail "dry-run started a service or changed state (rc=$RC)"
fi

# ---- 11. no rootless install: exact setuptool command printed ----------------
new_case; use_engine docker
rm -f "$XDG/docker.sock"
run_setup --root "$PROJ"
expect_refused "docker without rootless install" "dockerd-rootless-setuptool.sh install"

# ---- 12. rootless docker without runsc registered ----------------------------
new_case; use_engine docker
FAKE_DOCKER_INFO="$NO_RUNSC"
run_setup --root "$PROJ"
expect_refused "docker without runsc runtime" "daemon.json"
if [ -e "$HOME_T/.config/docker" ]; then fail "daemon.json was created"; else pass; fi

# ---- 13. nerdctl without shim: install fails checksum, manual steps printed ---
new_case; use_engine nerdctl
rm -f "$BIN/containerd-shim-runsc-v1"
run_setup --root "$PROJ"
expect_refused "nerdctl without shim" "containerd-shim-runsc-v1"
if grep -q 'Manual steps' "$CASE_DIR/out" && grep -q 'sha256sum -c' "$CASE_DIR/out"; then pass; else fail "shim fetch failure printed no manual steps"; fi
if [ -e "$INST/containerd-shim-runsc-v1" ]; then fail "unverified shim was installed"; else pass; fi

# ---- 14. shim present but not on the systemd user PATH: fix printed ----------
new_case; use_engine nerdctl
FAKE_USER_PATH="/usr/bin:/bin"
run_setup --root "$PROJ"
expect_refused "shim missing from user-manager PATH" "Environment=PATH="

# ---- 15. rootful nerdctl is never used, even when strictly requested ----------
new_case; use_engine docker nerdctl
FAKE_NERDCTL_INFO="$ROOTFUL"
run_setup --root "$PROJ" --engine nerdctl
expect_refused "strict --engine nerdctl with rootful nerdctl" "rootless"

# ---- 16. no engines at all: per-engine reasons, non-zero ----------------------
new_case
run_setup --root "$PROJ"
if [ "$RC" != 0 ] && grep -q 'docker:' "$CASE_DIR/out" && grep -q 'nerdctl:' "$CASE_DIR/out" && [ ! -e "$CFG" ]; then
  pass
else
  cat "$CASE_DIR/out" >&2; fail "no engines: missing per-engine reasons (rc=$RC)"
fi

# ---- 17. bad roots and uid 0 --------------------------------------------------
new_case; use_engine docker
mkdir -p "$HOME_T/.cache"
run_setup; expect_refused "missing --root" "--root is required"
run_setup --root project; expect_refused "relative root" "absolute"
run_setup --root "$CASE_DIR/nope"; expect_refused "nonexistent root" "not an existing directory"
run_setup --root /; expect_refused "root /" "refusing --root /"
run_setup --root "$HOME_T"; expect_refused "root is home" "home directory"
run_setup --root "$CASE_DIR"; expect_refused "root is ancestor of home" "ancestor"
run_setup --root "$HOME_T/.cache"; expect_refused "dot-directory under home" "dot-directory"
printf '#!/bin/sh\necho 0\n' > "$BIN/id"; chmod 0755 "$BIN/id"
run_setup --root "$PROJ"; expect_refused "uid 0" "uid 0"

# ---- 18. bad --engine value ---------------------------------------------------
new_case; use_engine docker
run_setup --root "$PROJ" --engine podman
expect_refused "unknown --engine value" "--engine must be"

# ---- 19. selftest failure leaves the feature off and removes old config -------
new_case; use_engine docker
run_setup --root "$PROJ"
STUB_RC=1
run_setup --root "$PROJ"
if [ "$RC" != 0 ] && grep -q 'selftest failed' "$CASE_DIR/out" && [ ! -e "$CFG" ] \
   && [ -z "$(find "$HOME_T/.config/gshell" -name '.safe-docker.json.*' 2>/dev/null)" ]; then
  pass
else
  cat "$CASE_DIR/out" >&2; fail "selftest failure did not leave feature off (rc=$RC)"
fi
new_case; use_engine docker
run_setup --root "$PROJ"; rm -f "$CFG"
STUB_RC=3
run_setup --root "$PROJ"
if [ "$RC" != 0 ] && grep -q 'exit 3' "$CASE_DIR/out" && grep -q 'can reach services on this computer' "$CASE_DIR/out" && ! grep -q 'cannot reach' "$CASE_DIR/out" && [ ! -e "$CFG" ]; then
  pass
else
  cat "$CASE_DIR/out" >&2; fail "selftest exit 3 not reported clearly (rc=$RC)"
fi

# ---- 20. dry-run writes nothing ------------------------------------------------
new_case; use_engine docker
run_setup --root "$PROJ" --dry-run
if [ "$RC" = 0 ] && grep -q '\[dry-run\]' "$CASE_DIR/out" && [ ! -e "$HOME_T/.config" ] \
   && [ ! -e "$HOME_T/.local" ] && [ ! -e "$INST" ] && ! grep -q ' pull ' "$LOG"; then
  pass
else
  cat "$CASE_DIR/out" >&2; fail "dry-run changed the filesystem or pulled images (rc=$RC)"
fi

# ---- 21. reruns reuse the pinned python digest unless --refresh-images --------
new_case; use_engine docker
run_setup --root "$PROJ"
FAKE_DIGEST="$(printf '%064d' 9)"
run_setup --root "$PROJ"
if [ "$RC" = 0 ] && python3 -I "$TMP/check.py" happy "$CFG" "$BIN/docker" docker "$XDG/docker.sock" "$XDG" "$PROJ" "$STATE" "$PY_REF"; then
  pass
else
  fail "rerun did not reuse pinned python digest"
fi
run_setup --root "$PROJ" --refresh-images
if [ "$RC" = 0 ] && python3 -I "$TMP/check.py" happy "$CFG" "$BIN/docker" docker "$XDG/docker.sock" "$XDG" "$PROJ" "$STATE" "docker.io/library/python@sha256:$(printf '%064d' 9)"; then
  pass
else
  fail "--refresh-images did not re-pin python digest"
fi

# ---- 22. --disable removes only the config -------------------------------------
new_case; use_engine docker
run_setup --root "$PROJ"
RC=0; env -i PATH="$BIN:/usr/bin:/bin" HOME="$HOME_T" GSHELL_SAFE_DOCKER_HOME="$HOME_T" GSHELL_INSTALL_DIR="$INST" \
  FAKE_OS=Linux FAKE_ARCH=x86_64 bash "$SETUP" --disable >"$CASE_DIR/out" 2>&1 || RC=$?
if [ "$RC" = 0 ] && [ ! -e "$CFG" ] && [ -e "$INST/gshell_safe_docker.py" ] && [ -e "$STATE/egress_proxy.py" ] && [ -d "$STATE" ]; then
  pass
else
  cat "$CASE_DIR/out" >&2; fail "--disable removed more than the config (rc=$RC)"
fi

# ---- 23. make wiring: setup never mentions safe-docker; targets pass flags ------
if make -C "$REPO_ROOT" -n setup 2>&1 | grep -qi 'safe.docker'; then
  fail "make setup mentions safe-docker"
else
  pass
fi
if make -C "$REPO_ROOT" -n safe-docker SAFE_DOCKER_ROOT=/tmp/x 2>&1 | grep -q 'setup-safe-docker.sh --root "/tmp/x"'; then
  pass
else
  fail "make safe-docker does not pass SAFE_DOCKER_ROOT as --root"
fi
if make -C "$REPO_ROOT" -n safe-docker SAFE_DOCKER_ROOT=/tmp/x SAFE_DOCKER_ENGINE=nerdctl 2>&1 | grep -q -- '--engine nerdctl'; then
  pass
else
  fail "make safe-docker does not map SAFE_DOCKER_ENGINE to --engine"
fi
if make -C "$REPO_ROOT" -n safe-docker-off 2>&1 | grep -q -- '--disable'; then pass; else fail "make safe-docker-off does not pass --disable"; fi

# ---- 24. macOS is not available yet ----------------------------------------------
new_case; use_engine docker
FAKE_OS=Darwin; FAKE_ARCH=arm64
run_setup --root "$PROJ"
expect_refused "macOS refused for now" "macOS support is coming; not available yet"

# ---- 25. cgroup v2 missing: refused --------------------------------------------
new_case; use_engine docker
rm -f "$CG/cgroup.controllers"
run_setup --root "$PROJ"
expect_refused "cgroup v2 missing" "cgroup v2 is not active"

# ---- 26. cgroup controllers not delegated: refused with drop-in fix ----------------
new_case; use_engine docker
echo "cpuset io" > "$CG/user.slice/user-1000.slice/user@1000.service/cgroup.controllers"
run_setup --root "$PROJ"
expect_refused "cpu/memory/pids not delegated" "not delegated"
if grep -q 'Delegate=cpu cpuset io memory pids' "$CASE_DIR/out" && grep -q 'daemon-reload' "$CASE_DIR/out"; then pass; else fail "delegation fix not printed"; fi

# ---- 27. AppArmor restriction on: rootlesskit path and profile printed, no sysctl off -
new_case; use_engine docker
echo 1 > "$APP"
rm -f "$XDG/docker.sock"
mkdir -p "$BIN/rk"; printf '#!/bin/sh\n' > "$BIN/rk/rootlesskit-real"; chmod 0755 "$BIN/rk/rootlesskit-real"
ln -s "$BIN/rk/rootlesskit-real" "$BIN/rootlesskit"
run_setup --root "$PROJ"
RK_REAL="$(readlink -f "$BIN/rootlesskit")"
if [ "$RC" != 0 ] && grep -q 'Ubuntu blocks unprivileged user namespaces' "$CASE_DIR/out" \
   && grep -q "profile gshell-rootlesskit $RK_REAL " "$CASE_DIR/out" \
   && ! grep -q 'unprivileged_userns=0' "$CASE_DIR/out" && ! grep -q 'sysctl -w' "$CASE_DIR/out"; then
  pass
else
  cat "$CASE_DIR/out" >&2; fail "AppArmor diagnostic missing or suggests disabling the sysctl (rc=$RC)"
fi
new_case; use_engine docker
echo 0 > "$APP"; rm -f "$XDG/docker.sock"
run_setup --root "$PROJ"
if ! grep -q 'Ubuntu blocks' "$CASE_DIR/out"; then pass; else fail "AppArmor note printed while restriction is 0"; fi

# ---- 28. rootless engines absent: no install performed, prerequisites printed -----
new_case
run_setup --root "$PROJ"
if [ ! -e "$INST" ] && ! grep -q '^sudo ' "$LOG"; then pass; else fail "diagnostics changed the system or ran sudo"; fi

# ---- 29. nerdctl qualifies without a Runtimes key (real nerdctl omits it) ----
new_case; use_engine nerdctl
FAKE_NERDCTL_INFO='{"SecurityOptions":["name=rootless"],"Runtimes":null}'
run_setup --root "$PROJ"
expect_happy "nerdctl with null Runtimes qualifies" nerdctl -
new_case; use_engine nerdctl
run_setup --root "$PROJ"
expect_happy "nerdctl with no Runtimes key qualifies" nerdctl -

# ---- 30. runsc missing from the containerd service PATH: points to make setup ----
new_case; use_engine nerdctl
rm -f "$BIN/runsc"
run_setup --root "$PROJ"
expect_refused "runsc missing for nerdctl" "make setup"

# ---- 31. service PATH (not manager PATH) decides; printed drop-in keeps the existing PATH -----
new_case; use_engine nerdctl
mkdir -p "$BIN/brew" "$INST"; mv "$BIN/runsc" "$BIN/brew/runsc"
mv "$BIN/containerd-shim-runsc-v1" "$INST/containerd-shim-runsc-v1"
FAKE_SERVICE_ENV="PATH=$BIN/brew:/usr/bin:/bin"
run_setup --root "$PROJ"
if [ "$RC" != 0 ] && grep -q "$INST:$BIN/brew:/usr/bin:/bin" "$CASE_DIR/out" && ! grep -q 'Environment=PATH=/usr/local/bin' "$CASE_DIR/out" \
   && grep -q 'Warning\|interrupt' "$CASE_DIR/out" && [ ! -e "$CFG" ]; then
  pass
else
  cat "$CASE_DIR/out" >&2; fail "service PATH check or printed PATH fix wrong (rc=$RC)"
fi
# Apply the printed drop-in write line exactly as printed, then rerun: must pass.
fix_line="$(grep -F 'gshell-shim.conf' "$CASE_DIR/out" | grep -F 'mkdir -p' | sed 's/^ *//' || true)"
if [ -n "$fix_line" ] && HOME="$HOME_T" bash -c "$fix_line" && [ -f "$HOME_T/.config/systemd/user/containerd.service.d/gshell-shim.conf" ]; then
  pass
else
  fail "printed drop-in command did not apply: $fix_line"
fi
run_setup --root "$PROJ"
expect_happy "nerdctl passes after applying printed PATH drop-in" nerdctl -

# ---- 32. docker runsc snippet uses the runsc actually found and says to merge ----
new_case; use_engine docker
FAKE_DOCKER_INFO="$NO_RUNSC"
run_setup --root "$PROJ"
if [ "$RC" != 0 ] && grep -qF "\"path\":\"$BIN/runsc\"" "$CASE_DIR/out" && ! grep -q '/usr/local/bin/runsc' "$CASE_DIR/out" \
   && grep -q 'merge' "$CASE_DIR/out" && grep -q 'do not replace' "$CASE_DIR/out"; then
  pass
else
  cat "$CASE_DIR/out" >&2; fail "docker runsc advice hard-codes path or replaces daemon.json (rc=$RC)"
fi

echo "safe docker setup tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ] && [ "$PASS" -ge 25 ] || exit 1
