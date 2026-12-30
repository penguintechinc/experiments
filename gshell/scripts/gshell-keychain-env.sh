#!/usr/bin/env bash
#
# gshell-keychain-env.sh — Load API secrets from the host system keychain
# (with optional 0600 local fallback file ~/.config/gshell/keys.env) into
# the gshell daemon/proxy process environment (never printed, never passed
# directly into the sandbox environment).
#
# Usage:
#   gshell-keychain-env.sh [--service <name>] [--keys KEY1,KEY2,...] [--keys-file <path>] -- <command...>
#   gshell-keychain-env.sh --sync-to-keychain [--service <name>] [--keys-file <path>]
#
# Bash 3.2 compatible.

set -euo pipefail

SERVICE="${GSHELL_KEYCHAIN_SERVICE:-penguintech-gshell}"
KEYS_CSV="${GSHELL_KEYCHAIN_KEYS:-ANTHROPIC_API_KEY,OPENAI_API_KEY,GEMINI_API_KEY,GITHUB_TOKEN}"
KEYS_FILE="${GSHELL_KEYS_FILE:-$HOME/.config/gshell/keys.env}"

usage() {
  cat <<EOF
gshell-keychain-env.sh — Inject host keychain secrets into a gshell command

Usage:
  gshell-keychain-env.sh [--service <name>] [--keys KEY1,KEY2,...] [--keys-file <path>] -- <command...>
  gshell-keychain-env.sh --sync-to-keychain [--service <name>] [--keys-file <path>]

Defaults:
  --service    penguintech-gshell
  --keys       ANTHROPIC_API_KEY,OPENAI_API_KEY,GEMINI_API_KEY,GITHUB_TOKEN
  --keys-file  ~/.config/gshell/keys.env (0600 fallback)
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
      printf '%s' "$val" | secret-tool store --label="gshell ${acct}" service "$svc" account "$acct" >/dev/null 2>&1
      ;;
    *)
      return 1
      ;;
  esac
}

# lookup_keys_file <file> <key> — read KEY=VALUE from local 0600 keys.env fallback.
lookup_keys_file() {
  local file="$1" key="$2" matches="" line=""
  [ -f "$file" ] || return 1
  if matches="$(grep -E "^${key}=" "$file" 2>/dev/null)"; then
    line="$(printf '%s\n' "$matches" | tail -n 1)"
  fi
  [ -n "$line" ] || return 1
  printf '%s' "${line#*=}"
}

# sync_file_to_keychain <service> <file> — push all non-empty KEY=VALUE entries into system keychain.
sync_file_to_keychain() {
  local svc="$1" file="$2" pushed=0 line key val
  if [ ! -f "$file" ]; then
    printf 'gshell-keychain-env: no keys file at %s\n' "$file" >&2
    return 0
  fi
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
  printf 'gshell-keychain-env: synced %d secret(s) to system keychain (service=%s)\n' "$pushed" "$svc" >&2
}

main() {
  local sync_only=0
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --service)          [ "$#" -ge 2 ] || { echo "gshell-keychain-env: --service requires an argument" >&2; exit 2; }; SERVICE="$2"; shift 2 ;;
      --keys)             [ "$#" -ge 2 ] || { echo "gshell-keychain-env: --keys requires an argument" >&2; exit 2; }; KEYS_CSV="$2"; shift 2 ;;
      --keys-file)        [ "$#" -ge 2 ] || { echo "gshell-keychain-env: --keys-file requires an argument" >&2; exit 2; }; KEYS_FILE="$2"; shift 2 ;;
      --sync-to-keychain) sync_only=1; shift ;;
      --help|-h)          usage; exit 0 ;;
      --)                 shift; break ;;
      *)                  echo "gshell-keychain-env: unknown arg '$1' (use -- before command)" >&2; exit 2 ;;
    esac
  done

  if [ "$sync_only" = "1" ]; then
    sync_file_to_keychain "$SERVICE" "$KEYS_FILE"
    exit 0
  fi

  if [ "$#" -eq 0 ]; then
    echo "gshell-keychain-env: missing command after --" >&2
    exit 2
  fi

  local old_ifs="$IFS" key val loaded_kc=0 loaded_file=0
  IFS=','
  for key in $KEYS_CSV; do
    IFS="$old_ifs"
    [ -n "$key" ] || { IFS=','; continue; }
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

  case "${GSHELL_DEBUG:-0}" in
    1|[Tt][Rr][Uu][Ee])
      printf 'gshell-keychain-env: loaded %d from keychain, %d from keys file (service=%s)\n' \
        "$loaded_kc" "$loaded_file" "$SERVICE" >&2
      ;;
  esac
  exec "$@"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
