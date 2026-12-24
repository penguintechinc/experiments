#!/usr/bin/env bash
#
# openshell-cleanup.sh — Periodic cleanup for stale, idle, or errored OpenShell microVMs.
#
# Installed to ~/.local/bin/openshell-cleanup by setup-openshell.sh and triggered
# every 24h via systemd --user (Linux) or launchd (macOS).
#
# Usage:
#   openshell-cleanup [--max-age-hours N] [--action delete|stop] [--dry-run] [--help]
#
# Environment variables:
#   OPENSHELL_BIN                   Path to openshell CLI (default: openshell)
#   OPENSHELL_CLEANUP_MAX_AGE_HOURS Max age in hours before idle/running VMs are cleaned (default: 24)
#   OPENSHELL_CLEANUP_IDLE_ACTION   Action for stale running VMs: delete | stop (default: delete)

set -euo pipefail

MAX_AGE_HOURS="${OPENSHELL_CLEANUP_MAX_AGE_HOURS:-24}"
IDLE_ACTION="${OPENSHELL_CLEANUP_IDLE_ACTION:-delete}"
DRY_RUN=0

usage() {
  cat <<'EOF'
Usage: openshell-cleanup [OPTIONS]

Clean up errored, stopped, or stale (> max-age-hours) OpenShell sandboxes.

Options:
  --max-age-hours N     Max age in hours for running sandboxes (default: 24)
  --action delete|stop  Action for stale running sandboxes (default: delete)
  --dry-run             Print actions without deleting or stopping sandboxes
  --help, -h            Show this help message
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --max-age-hours)
      [ $# -ge 2 ] || { echo "openshell-cleanup: --max-age-hours requires a value" >&2; exit 2; }
      MAX_AGE_HOURS="$2"
      shift 2
      ;;
    --action)
      [ $# -ge 2 ] || { echo "openshell-cleanup: --action requires a value" >&2; exit 2; }
      IDLE_ACTION="$2"
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      echo "openshell-cleanup: unknown option '$1'" >&2
      exit 2
      ;;
  esac
done

case "$IDLE_ACTION" in
  delete|stop) ;;
  *)
    echo "openshell-cleanup: invalid --action '$IDLE_ACTION' (expected delete or stop)" >&2
    exit 2
    ;;
esac

if ! [[ "$MAX_AGE_HOURS" =~ ^[0-9]+$ ]]; then
  echo "openshell-cleanup: --max-age-hours must be a non-negative integer (got '$MAX_AGE_HOURS')" >&2
  exit 2
fi

CLI="${OPENSHELL_BIN:-openshell}"
if ! command -v "$CLI" >/dev/null 2>&1; then
  echo "openshell-cleanup: '$CLI' not found; skipping" >&2
  exit 0
fi

if ! command -v python3 >/dev/null 2>&1; then
  echo "openshell-cleanup: python3 is required" >&2
  exit 1
fi

if ! SANDBOX_JSON="$("$CLI" sandbox list --output json 2>/dev/null)"; then
  echo "openshell-cleanup: gateway unreachable or sandbox list failed; skipping"
  exit 0
fi

if [ -z "$SANDBOX_JSON" ] || [ "$SANDBOX_JSON" = "null" ]; then
  echo "openshell-cleanup: examined=0 cleaned=0 skipped=0"
  exit 0
fi

PLAN="$(python3 - "$MAX_AGE_HOURS" "$IDLE_ACTION" <<'PY' "$SANDBOX_JSON"
import datetime
import json
import sys

max_age_secs = int(sys.argv[1]) * 3600
idle_action = sys.argv[2]
raw = sys.argv[3]

try:
    items = json.loads(raw)
except json.JSONDecodeError as exc:
    print(f"ERROR\tinvalid JSON from openshell sandbox list: {exc}", file=sys.stderr)
    sys.exit(1)

if not isinstance(items, list):
    sys.exit(0)

now = datetime.datetime.now(datetime.timezone.utc)

def parse_ts(val):
    if val is None or val == "":
        return None
    if isinstance(val, (int, float)):
        return datetime.datetime.fromtimestamp(float(val), tz=datetime.timezone.utc)
    s = str(val).strip()
    if s.endswith("Z"):
        s = s[:-1] + "+00:00"
    for fmt in (None, "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S"):
        try:
            dt = datetime.datetime.fromisoformat(s) if fmt is None else datetime.datetime.strptime(s, fmt)
            if dt.tzinfo is None:
                dt = dt.replace(tzinfo=datetime.timezone.utc)
            return dt
        except ValueError:
            continue
    return None

IMMEDIATE_ERROR_PHASES = {"error", "errored", "failed", "terminated", "crashloopbackoff"}
GRACE_DEAD_PHASES = {"stopped", "unknown"}
STOPPED_GRACE_SECS = 300

for sb in items:
    if not isinstance(sb, dict):
        continue
    name = sb.get("name") or sb.get("id")
    if not name:
        continue
    phase = str(sb.get("phase") or sb.get("status") or sb.get("state") or "").strip().lower()
    created = parse_ts(sb.get("created_at") or sb.get("createdAt"))
    age_secs = int((now - created).total_seconds()) if created is not None else None

    if phase in IMMEDIATE_ERROR_PHASES:
        print(f"delete\t{name}\t{phase}\t{age_secs if age_secs is not None else 'unknown'}")
    elif phase in GRACE_DEAD_PHASES:
        if age_secs is None or age_secs >= STOPPED_GRACE_SECS:
            print(f"delete\t{name}\t{phase}\t{age_secs if age_secs is not None else 'unknown'}")
        else:
            print(f"skip\t{name}\t{phase}\t{age_secs}")
    elif age_secs is not None and age_secs >= max_age_secs:
        print(f"{idle_action}\t{name}\t{phase or 'running'}\t{age_secs}")
    else:
        print(f"skip\t{name}\t{phase or 'running'}\t{age_secs if age_secs is not None else 'unknown'}")
PY
)"

examined=0
cleaned=0
skipped=0

while IFS=$'\t' read -r action name phase age; do
  [ -n "$action" ] || continue
  examined=$((examined + 1))
  if [ "$action" = "skip" ]; then
    skipped=$((skipped + 1))
    continue
  fi
  if [ "$DRY_RUN" = "1" ]; then
    echo "[dry-run] Would $action sandbox '$name' (phase=$phase age=${age}s)"
    cleaned=$((cleaned + 1))
  else
    if "$CLI" sandbox "$action" "$name" >/dev/null 2>&1; then
      echo "openshell-cleanup: ${action}d sandbox '$name' (phase=$phase age=${age}s)"
      cleaned=$((cleaned + 1))
    else
      echo "openshell-cleanup: failed to $action sandbox '$name' (phase=$phase)" >&2
    fi
  fi
done <<< "$PLAN"

echo "openshell-cleanup: examined=${examined} cleaned=${cleaned} skipped=${skipped}"
