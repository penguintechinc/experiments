#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
DB_ENV_FILE="${AA_DB_ENV_FILE:-${HOME}/.config/agentic-assistant/db.env}"

# Log a status or error message to stderr without revealing credentials.
# Ensures script output remains clean and predictable.
log_msg() {
  printf '[migrate] %s\n' "$*" >&2
}

# Load ~/.config/agentic-assistant/db.env and export aa_migrate DATABASE_URL.
# Fails loudly if db.env or migration credentials are missing.
load_migrate_env() {
  if [ ! -f "${DB_ENV_FILE}" ]; then
    log_msg "ERROR: ${DB_ENV_FILE} not found — run ./scripts/setup-db.sh first"
    exit 1
  fi

  set -a
  # shellcheck disable=SC1090
  . "${DB_ENV_FILE}"
  set +a

  if [ -n "${AA_MIGRATE_DATABASE_URL:-}" ]; then
    export DATABASE_URL="${AA_MIGRATE_DATABASE_URL}"
  elif [ -n "${AA_MIGRATE_PASSWORD:-}" ]; then
    pg_host="${AA_PG_HOST:-127.0.0.1}"
    pg_port="${AA_PG_PORT:-5433}"
    pg_db="${AA_PG_DB:-agentic_assistant}"
    export DATABASE_URL="postgres://aa_migrate:${AA_MIGRATE_PASSWORD}@${pg_host}:${pg_port}/${pg_db}"
  else
    log_msg "ERROR: AA_MIGRATE_DATABASE_URL or AA_MIGRATE_PASSWORD is unset in ${DB_ENV_FILE}"
    exit 1
  fi
}

# Execute unified aia database migrations explicitly via aa_migrate credentials.
# Prefers AIA_BIN / AA_SERVER_BIN, then cargo run inside the repo, then installed aia.
main() {
  if [ "$#" -eq 0 ]; then
    set -- up
  fi
  load_migrate_env

  log_msg "Running aia migrate $*"
  bin_override="${AIA_BIN:-${AA_SERVER_BIN:-}}"
  if [ -n "${bin_override}" ]; then
    if [ ! -x "${bin_override}" ]; then
      log_msg "ERROR: binary ${bin_override} is not executable"
      exit 1
    fi
    exec "${bin_override}" migrate "$@"
  elif [ -f "${REPO_ROOT}/Cargo.toml" ] && command -v cargo >/dev/null 2>&1; then
    cd "${REPO_ROOT}"
    exec cargo run --bin aia -- migrate "$@"
  elif command -v aia >/dev/null 2>&1; then
    exec aia migrate "$@"
  else
    log_msg "ERROR: neither workspace Cargo.toml+cargo nor installed aia binary found"
    exit 1
  fi
}

main "$@"
