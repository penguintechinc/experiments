#!/usr/bin/env bash
#
# openshell-keychain-env.sh — Load API secrets from the host system keychain
# (with optional 0600 local fallback file ~/.config/openshell/keys.env) into
# the OpenShell gateway/proxy process environment (never printed, never passed
# into the agent VM).
#
# Usage:
#   openshell-keychain-env.sh [--service <name>] [--keys KEY1,KEY2,...] [--keys-file <path>] -- <command...>
#   openshell-keychain-env.sh --sync-to-keychain [--service <name>] [--keys-file <path>]
#
# Bash 3.2 compatible.

set -euo pipefail

SERVICE="${OPENSHELL_KEYCHAIN_SERVICE:-penguintech-openshell}"
KEYS_CSV="${OPENSHELL_KEYCHAIN_KEYS:-ANTHROPIC_API_KEY,OPENAI_API_KEY,GEMINI_API_KEY,GITHUB_TOKEN,DIGITALOCEAN_ACCESS_TOKEN}"
KEYS_FILE="${OPENSHELL_KEYS_FILE:-$HOME/.config/openshell/keys.env}"

usage() {
  cat <<EOF
openshell-keychain-env.sh — Inject host keychain secrets into an OpenShell proxy command

Usage:
  openshell-keychain-env.sh [--service <name>] [--keys KEY1,KEY2,...] [--keys-file <path>] -- <command...>
  openshell-keychain-env.sh --sync-to-keychain [--service <name>] [--keys-file <path>]

Defaults:
  --service    penguintech-openshell
  --keys       ANTHROPIC_API_KEY,OPENAI_API_KEY,GEMINI_API_KEY,GITHUB_TOKEN,DIGITALOCEAN_ACCESS_TOKEN
  --keys-file  ~/.config/openshell/keys.env (0600 fallback)
EOF
}

# lookup_keychain <service> <account> — print secret to stdout (caller must capture, never log).
lookup_keychain() {
  local svc="$1" acct="$2" os
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  case "$os" in
    darwin)
      command -v security >/dev/null 2>&1 || return 1
      security find-generic-password -s "$svc" -a "$acct" -w 2>/dev/null
      ;;
    linux)
      command -v secret-tool >/dev/null 2>&1 || return 1
      secret-tool lookup service "$svc" account "$acct" 2>/dev/null
      ;;
    *)
      return 1
      ;;
  esac
}

# store_keychain <service> <account> <value> — push secret into host system keychain.
store_keychain() {
  local svc="$1" acct="$2" val="$3" os
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  case "$os" in
    darwin)
      command -v security >/dev/null 2>&1 || return 1
      security add-generic-password -U -s "$svc" -a "$acct" -w "$val" >/dev/null 2>&1
      ;;
    linux)
      command -v secret-tool >/dev/null 2>&1 || return 1
      printf '%s' "$val" | secret-tool store --label="OpenShell ${acct}" service "$svc" account "$acct" >/dev/null 2>&1
      ;;
    *)
      return 1
      ;;
  esac
}

# lookup_keys_file <file> <key> — read KEY=VALUE from local 0600 keys.env fallback.
lookup_keys_file() {
  local file="$1" key="$2" line
  [ -f "$file" ] || return 1
  line="$(grep -E "^${key}=" "$file" 2>/dev/null | tail -n 1 || true)"
  [ -n "$line" ] || return 1
  printf '%s' "${line#*=}"
}

# sync_file_to_keychain <service> <file> — push all non-empty KEY=VALUE entries into system keychain.
sync_file_to_keychain() {
  local svc="$1" file="$2" pushed=0 line key val
  [ -f "$file" ] || { printf 'openshell-keychain-env: no keys file at %s\n' "$file" >&2; return 0; }
  while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
      ''|'#'*) continue ;;
    esac
    key="${line%%=*}"
    val="${line#*=}"
    if [ -z "$key" ] || [ -z "$val" ]; then
      continue
    fi
    if store_keychain "$svc" "$key" "$val"; then
      pushed=$((pushed + 1))
    fi
  done < "$file"
  printf 'openshell-keychain-env: synced %d secret(s) to system keychain (service=%s)\n' "$pushed" "$svc" >&2
}

main() {
  local sync_only=0
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --service)          SERVICE="$2"; shift 2 ;;
      --keys)             KEYS_CSV="$2"; shift 2 ;;
      --keys-file)        KEYS_FILE="$2"; shift 2 ;;
      --sync-to-keychain) sync_only=1; shift ;;
      --help|-h)          usage; exit 0 ;;
      --)                 shift; break ;;
      *)                  echo "openshell-keychain-env: unknown arg '$1' (use -- before command)" >&2; exit 2 ;;
    esac
  done

  if [ "$sync_only" = "1" ]; then
    sync_file_to_keychain "$SERVICE" "$KEYS_FILE"
    exit 0
  fi

  if [ "$#" -eq 0 ]; then
    echo "openshell-keychain-env: missing command after --" >&2
    exit 2
  fi

  local old_ifs="$IFS" key val loaded_kc=0 loaded_file=0
  IFS=','
  for key in $KEYS_CSV; do
    IFS="$old_ifs"
    [ -n "$key" ] || continue
    if [ -z "${!key:-}" ]; then
      if val="$(lookup_keychain "$SERVICE" "$key")" && [ -n "$val" ]; then
        export "$key=$val"
        loaded_kc=$((loaded_kc + 1))
      elif val="$(lookup_keys_file "$KEYS_FILE" "$key")" && [ -n "$val" ]; then
        export "$key=$val"
        loaded_file=$((loaded_file + 1))
      fi
    fi
    IFS=','
  done
  IFS="$old_ifs"

  printf 'openshell-keychain-env: loaded %d from keychain, %d from keys file (service=%s)\n' \
    "$loaded_kc" "$loaded_file" "$SERVICE" >&2
  exec "$@"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
