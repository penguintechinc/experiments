#!/usr/bin/env bash
#
# gwshell-wsl-entry.sh — WSL2/WSL3 entrypoint invoked by Windows gwshell.exe (or directly inside WSL).
#
# Supports:
#   --doctor              Emit JSON readiness report (arch, runsc, gshell, gshelld, wine, wine64, box64).
#   --secrets-stdin-line  Read exactly one JSON secret envelope line from stdin, export into env in
#                         memory, and exec `gshell run` directly so fd 0 stays open for interactive I/O.
#
# All remaining flags/args are forwarded to `gshell run`.

set -euo pipefail

GSHELL_BIN="${GSHELL_BIN:-gshell}"
RUNSC_BIN="${RUNSC_BIN:-runsc}"

report_tool() {
  local name="$1"
  if command -v "$name" >/dev/null 2>&1; then
    command -v "$name"
  else
    printf ''
  fi
}

cmd_doctor() {
  local arch kernel gshell_p gshelld_p runsc_p wine_p wine64_p box64_p
  arch="$(uname -m)"
  kernel="$(uname -r)"
  gshell_p="$(report_tool "$GSHELL_BIN")"
  gshelld_p="$(report_tool gshelld)"
  runsc_p="$(report_tool "$RUNSC_BIN")"
  wine_p="$(report_tool wine)"
  wine64_p="$(report_tool wine64)"
  box64_p="$(report_tool box64)"
  python3 - "$arch" "$kernel" "$gshell_p" "$gshelld_p" "$runsc_p" "$wine_p" "$wine64_p" "$box64_p" <<'PY'
import json
import sys

arch, kernel, gshell_p, gshelld_p, runsc_p, wine_p, wine64_p, box64_p = sys.argv[1:]
print(json.dumps({
    "arch": arch,
    "kernel": kernel,
    "wsl_ready": bool(gshell_p and runsc_p),
    "tools": {
        "gshell": gshell_p or None,
        "gshelld": gshelld_p or None,
        "runsc": runsc_p or None,
        "wine": wine_p or None,
        "wine64": wine64_p or None,
        "box64": box64_p or None,
    },
}))
PY
}

main() {
  if [ "$#" -gt 0 ] && [ "$1" = "--doctor" ]; then
    cmd_doctor
    exit 0
  fi

  if [ "$#" -ge 2 ] && [ "$1" = "--service" ]; then
    shift
    local svc_verb="$1"
    if [ "$#" -ne 1 ]; then
      printf 'gwshell-wsl-entry: --service accepts exactly one verb (show, start, stop, or restart)\n' >&2
      exit 2
    fi
    case "$svc_verb" in
      show)
        exec systemctl --user show -p LoadState,ActiveState,MainPID penguintech-gshelld.service
        ;;
      start|stop|restart)
        exec systemctl --user "$svc_verb" penguintech-gshelld.service
        ;;
      *)
        printf 'gwshell-wsl-entry: invalid --service verb %s (expected show, start, stop, or restart)\n' "$svc_verb" >&2
        exit 2
        ;;
    esac
  fi

  if [ "$#" -ge 2 ] && [ "$1" = "--gshell-subcommand" ]; then
    shift
    local subcmd="$1"
    shift
    case "$subcmd" in
      plugin|mcp|harness|kube|ps|stop|clean|daemon|session|upgrade) ;;
      cleanup|prune) subcmd="clean" ;;
      *)
        printf 'gwshell-wsl-entry: unsupported subcommand %s (expected plugin, mcp, harness, kube, ps, stop, clean, cleanup, prune, daemon, session, or upgrade)\n' "$subcmd" >&2
        exit 2
        ;;
    esac
    local host_arch="" win_profile="" win_appdata=""
    while [ "$#" -gt 0 ]; do
      case "$1" in
        --host-arch)
          [ "$#" -ge 2 ] || { printf 'gwshell-wsl-entry: --host-arch requires a value\n' >&2; exit 2; }
          case "$2" in
            amd64|arm64) host_arch="$2" ;;
            *) printf 'gwshell-wsl-entry: invalid --host-arch %s\n' "$2" >&2; exit 2 ;;
          esac
          shift 2
          ;;
        --win-userprofile-wsl)
          [ "$#" -ge 2 ] || { printf 'gwshell-wsl-entry: --win-userprofile-wsl requires a path\n' >&2; exit 2; }
          case "$2" in
            /*) win_profile="$2" ;;
            *) printf 'gwshell-wsl-entry: --win-userprofile-wsl must start with /\n' >&2; exit 2 ;;
          esac
          shift 2
          ;;
        --win-appdata-wsl)
          [ "$#" -ge 2 ] || { printf 'gwshell-wsl-entry: --win-appdata-wsl requires a path\n' >&2; exit 2; }
          case "$2" in
            /*) win_appdata="$2" ;;
            *) printf 'gwshell-wsl-entry: --win-appdata-wsl must start with /\n' >&2; exit 2 ;;
          esac
          shift 2
          ;;
        --)
          shift
          break
          ;;
        *)
          break
          ;;
      esac
    done
    export GSHELL_HOST_OS="windows"
    if [ -n "$host_arch" ]; then
      export GSHELL_HOST_ARCH="$host_arch"
    fi
    if [ -n "$win_profile" ]; then
      export GSHELL_WINDOWS_USERPROFILE_WSL="$win_profile"
    fi
    if [ -n "$win_appdata" ]; then
      export GSHELL_WINDOWS_APPDATA_WSL="$win_appdata"
    fi
    exec "$GSHELL_BIN" "$subcmd" "$@"
  fi

  if [ "$#" -gt 0 ] && [ "$1" = "--stage-secrets" ]; then
    local py_stage
    py_stage='import json, os, re, secrets, stat, sys, time
def staging_dir():
    uid = os.getuid()
    run_user = f"/run/user/{uid}"
    if os.path.isdir(run_user) and not os.path.islink(run_user) and os.lstat(run_user).st_uid == uid:
        d = os.path.join(run_user, "gwshell-secrets")
    else:
        d = f"/dev/shm/gwshell-secrets-{uid}"
    os.makedirs(d, mode=0o700, exist_ok=True)
    st = os.lstat(d)
    if not stat.S_ISDIR(st.st_mode) or stat.S_ISLNK(st.st_mode) or st.st_uid != uid:
        sys.stderr.write(f"gwshell-wsl-entry: unsafe staging dir {d}\n")
        sys.exit(2)
    os.chmod(d, 0o700)
    return d

def validate_envelope(raw_bytes):
    if len(raw_bytes) >= 1048576 and not raw_bytes.endswith(b"\n"):
        sys.stderr.write("gwshell-wsl-entry: secrets envelope line exceeds 1 MiB limit\n")
        sys.exit(2)
    line = raw_bytes.decode("utf-8", errors="strict")
    if not line:
        sys.stderr.write("gwshell-wsl-entry: expected JSON secrets line on stdin\n")
        sys.exit(2)
    try:
        envelope = json.loads(line)
    except json.JSONDecodeError as exc:
        sys.stderr.write(f"gwshell-wsl-entry: invalid secrets JSON: {exc}\n")
        sys.exit(2)
    if not isinstance(envelope, dict) or envelope.get("version") != 1:
        sys.stderr.write("gwshell-wsl-entry: unsupported secrets envelope version\n")
        sys.exit(2)
    sec = envelope.get("secrets")
    if not isinstance(sec, dict):
        sys.stderr.write("gwshell-wsl-entry: secrets field must be an object\n")
        sys.exit(2)
    key_re = re.compile(r"^[A-Z_][A-Z0-9_]*$")
    for k, v in sec.items():
        if not isinstance(k, str) or not key_re.match(k):
            sys.stderr.write(f"gwshell-wsl-entry: invalid secret key {k!r}\n")
            sys.exit(2)
        if not isinstance(v, str) or "\x00" in v or "\n" in v or "\r" in v:
            sys.stderr.write(f"gwshell-wsl-entry: invalid secret value for {k!r}\n")
            sys.exit(2)
    return json.dumps(envelope, separators=(",", ":")).encode("utf-8")

line_bytes = bytearray()
while len(line_bytes) < 1048576:
    ch = os.read(0, 1)
    if not ch:
        break
    line_bytes.extend(ch)
    if ch == b"\n":
        break
payload = validate_envelope(bytes(line_bytes))
d = staging_dir()
now = time.time()
for name in os.listdir(d):
    if not name.endswith(".json"):
        continue
    p = os.path.join(d, name)
    try:
        st = os.lstat(p)
        if stat.S_ISREG(st.st_mode) and (now - st.st_mtime) > 60.0:
            os.unlink(p)
    except OSError:
        pass
tok = secrets.token_hex(16)
path = os.path.join(d, f"{tok}.json")
fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
try:
    os.write(fd, payload)
finally:
    os.close(fd)
sys.stdout.write(tok + "\n")
sys.stdout.flush()'
    exec python3 -c "$py_stage"
  fi

  if [ "$#" -ge 2 ] && [ "$1" = "--cleanup-secrets" ]; then
    shift
    local tok="$1" py_clean
    py_clean='import os, re, stat, sys
tok = sys.argv[1]
if not re.fullmatch(r"[0-9a-f]{32}", tok):
    sys.stderr.write("gwshell-wsl-entry: invalid secret staging token\n")
    sys.exit(2)
uid = os.getuid()
run_user = f"/run/user/{uid}"
if os.path.isdir(run_user) and not os.path.islink(run_user) and os.lstat(run_user).st_uid == uid:
    d = os.path.join(run_user, "gwshell-secrets")
else:
    d = f"/dev/shm/gwshell-secrets-{uid}"
path = os.path.join(d, f"{tok}.json")
try:
    st = os.lstat(path)
    if stat.S_ISREG(st.st_mode) and st.st_uid == uid:
        os.unlink(path)
except FileNotFoundError:
    pass'
    exec python3 -c "$py_clean" "$tok"
  fi

  if [ "$#" -ge 2 ] && [ "$1" = "--consume-secrets" ]; then
    shift
    local tok="$1" py_consume
    shift
    py_consume='import json, os, re, stat, sys
gshell_bin = sys.argv[1]
tok = sys.argv[2]
forward_args = sys.argv[3:]
if not re.fullmatch(r"[0-9a-f]{32}", tok):
    sys.stderr.write("gwshell-wsl-entry: invalid secret staging token\n")
    sys.exit(2)
uid = os.getuid()
run_user = f"/run/user/{uid}"
if os.path.isdir(run_user) and not os.path.islink(run_user) and os.lstat(run_user).st_uid == uid:
    d = os.path.join(run_user, "gwshell-secrets")
else:
    d = f"/dev/shm/gwshell-secrets-{uid}"
path = os.path.join(d, f"{tok}.json")
try:
    fd = os.open(path, os.O_RDWR | os.O_NOFOLLOW)
except FileNotFoundError:
    sys.stderr.write("gwshell-wsl-entry: secret staging token not found or already consumed\n")
    sys.exit(2)
raw = b""
try:
    st = os.fstat(fd)
    if not stat.S_ISREG(st.st_mode) or st.st_uid != uid or (st.st_mode & 0o077) != 0:
        sys.stderr.write("gwshell-wsl-entry: unsafe secret staging file\n")
        sys.exit(2)
    chunks = []
    while True:
        buf = os.read(fd, 65536)
        if not buf:
            break
        chunks.append(buf)
    raw = b"".join(chunks)
    os.lseek(fd, 0, os.SEEK_SET)
    os.write(fd, b"\x00" * len(raw))
finally:
    os.close(fd)
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass
try:
    envelope = json.loads(raw.decode("utf-8", errors="strict"))
except (UnicodeDecodeError, json.JSONDecodeError) as exc:
    sys.stderr.write(f"gwshell-wsl-entry: invalid staged secrets JSON: {exc}\n")
    sys.exit(2)
if not isinstance(envelope, dict) or envelope.get("version") != 1:
    sys.stderr.write("gwshell-wsl-entry: unsupported secrets envelope version\n")
    sys.exit(2)
sec = envelope.get("secrets")
if not isinstance(sec, dict):
    sys.stderr.write("gwshell-wsl-entry: secrets field must be an object\n")
    sys.exit(2)
key_re = re.compile(r"^[A-Z_][A-Z0-9_]*$")
for k, v in sec.items():
    if not isinstance(k, str) or not key_re.match(k):
        sys.stderr.write(f"gwshell-wsl-entry: invalid secret key {k!r}\n")
        sys.exit(2)
    if not isinstance(v, str) or "\x00" in v or "\n" in v or "\r" in v:
        sys.stderr.write(f"gwshell-wsl-entry: invalid secret value for {k!r}\n")
        sys.exit(2)
    os.environ[k] = v
del envelope, sec, raw
os.execvp(gshell_bin, [gshell_bin, "run", *forward_args])'
    exec python3 -c "$py_consume" "$GSHELL_BIN" "$tok" "$@"
  fi

  local read_secrets=0
  if [ "$#" -gt 0 ] && [ "$1" = "--secrets-stdin-line" ]; then
    read_secrets=1
    shift
  fi

  if [ "$read_secrets" = "1" ]; then
    local py_entry
    py_entry='import json, os, re, sys
gshell_bin = sys.argv[1]
forward_args = sys.argv[2:]
line_bytes = bytearray()
while len(line_bytes) < 1048576:
    ch = os.read(0, 1)
    if not ch:
        break
    line_bytes.extend(ch)
    if ch == b"\n":
        break
if len(line_bytes) >= 1048576 and not line_bytes.endswith(b"\n"):
    sys.stderr.write("gwshell-wsl-entry: secrets envelope line exceeds 1 MiB limit\n")
    sys.exit(2)
line = line_bytes.decode("utf-8", errors="strict")
if not line:
    sys.stderr.write("gwshell-wsl-entry: expected JSON secrets line on stdin\n")
    sys.exit(2)
try:
    envelope = json.loads(line)
except json.JSONDecodeError as exc:
    sys.stderr.write(f"gwshell-wsl-entry: invalid secrets JSON: {exc}\n")
    sys.exit(2)
if not isinstance(envelope, dict) or envelope.get("version") != 1:
    sys.stderr.write("gwshell-wsl-entry: unsupported secrets envelope version\n")
    sys.exit(2)
secrets = envelope.get("secrets")
if not isinstance(secrets, dict):
    sys.stderr.write("gwshell-wsl-entry: secrets field must be an object\n")
    sys.exit(2)
key_re = re.compile(r"^[A-Z_][A-Z0-9_]*$")
for k, v in secrets.items():
    if not isinstance(k, str) or not key_re.match(k):
        sys.stderr.write(f"gwshell-wsl-entry: invalid secret key '\''{k}'\''\n")
        sys.exit(2)
    if not isinstance(v, str) or "\x00" in v or "\n" in v or "\r" in v:
        sys.stderr.write(f"gwshell-wsl-entry: invalid secret value for '\''{k}'\''\n")
        sys.exit(2)
    os.environ[k] = v
del envelope, secrets, line
os.execvp(gshell_bin, [gshell_bin, "run", *forward_args])'
    exec python3 -c "$py_entry" "$GSHELL_BIN" "$@"
  fi

  local persist_name=""
  local -a forward_run_args=()
  local after_sep=0
  while [ "$#" -gt 0 ]; do
    if [ "$after_sep" = "1" ]; then
      forward_run_args+=("$1")
      shift
      continue
    fi
    case "$1" in
      --)
        after_sep=1
        forward_run_args+=("$1")
        shift
        ;;
      --persist)
        [ "$#" -ge 2 ] || { printf 'gwshell-wsl-entry: --persist requires a session name\n' >&2; exit 2; }
        persist_name="$2"
        shift 2
        ;;
      --git-parent-repo)
        [ "$#" -ge 2 ] || { printf 'gwshell-wsl-entry: --git-parent-repo requires a mode (rw, ro, or none)\n' >&2; exit 2; }
        forward_run_args+=("--git-parent-repo" "$2")
        shift 2
        ;;
      *)
        forward_run_args+=("$1")
        shift
        ;;
    esac
  done
  if [ -n "$persist_name" ]; then
    exec "$GSHELL_BIN" run --persist "$persist_name" ${forward_run_args[@]+"${forward_run_args[@]}"}
  fi
  exec "$GSHELL_BIN" run ${forward_run_args[@]+"${forward_run_args[@]}"}
}

main "$@"
