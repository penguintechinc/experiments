#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
COMPOSE_FILE="${REPO_ROOT}/deploy/docker/docker-compose.yml"
DB_ENV_FILE="${AA_DB_ENV_FILE:-${HOME}/.config/agentic-assistant/db.env}"
MAX_WAIT_SECS=45

# Log a status or error message to stderr without revealing secrets.
# Keeps stdout uncluttered when scripts are invoked by Make or automation.
log_msg() {
  printf '[setup-db] %s\n' "$*" >&2
}

# Detect a working Compose v2 binary (nerdctl preferred over docker).
# Fails loudly when neither nerdctl compose nor docker compose is available.
detect_compose_bin() {
  if [ -x /home/linuxbrew/.linuxbrew/bin/nerdctl ] && /home/linuxbrew/.linuxbrew/bin/nerdctl compose version >/dev/null 2>&1; then
    printf '%s\n' "/home/linuxbrew/.linuxbrew/bin/nerdctl"
    return 0
  fi
  if command -v nerdctl >/dev/null 2>&1 && nerdctl compose version >/dev/null 2>&1; then
    command -v nerdctl
    return 0
  fi
  if command -v docker >/dev/null 2>&1 && docker compose version >/dev/null 2>&1; then
    command -v docker
    return 0
  fi
  log_msg "ERROR: neither nerdctl compose nor docker compose is available"
  return 1
}

# Generate a 48-character URL-safe random hex secret from /dev/urandom.
# Uses fixed-size dd reads to avoid SIGPIPE under set -euo pipefail.
generate_secret() {
  dd if=/dev/urandom bs=24 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n'
}

# Create ~/.config/agentic-assistant/db.env with 0600 permissions if absent,
# or source and validate required variables from an existing db.env file.
ensure_db_env() {
  if [ ! -f "${DB_ENV_FILE}" ]; then
    env_dir="$(dirname "${DB_ENV_FILE}")"
    mkdir -p "${env_dir}"
    chmod 0700 "${env_dir}"

    pg_pw="$(generate_secret)"
    migrate_pw="$(generate_secret)"
    app_pw="$(generate_secret)"
    pg_host="${AA_PG_HOST:-127.0.0.1}"
    pg_port="${AA_PG_PORT:-5433}"
    pg_db="${AA_PG_DB:-agentic_assistant}"

    (
      umask 077
      cat > "${DB_ENV_FILE}" <<EOF
AA_PG_HOST=${pg_host}
AA_PG_PORT=${pg_port}
AA_PG_DB=${pg_db}
POSTGRES_USER=postgres
POSTGRES_PASSWORD=${pg_pw}
AA_MIGRATE_PASSWORD=${migrate_pw}
AA_APP_PASSWORD=${app_pw}
DATABASE_URL=postgres://aa_app:${app_pw}@${pg_host}:${pg_port}/${pg_db}
AA_MIGRATE_DATABASE_URL=postgres://aa_migrate:${migrate_pw}@${pg_host}:${pg_port}/${pg_db}
EOF
    )
    chmod 0600 "${DB_ENV_FILE}"
    log_msg "Generated 0600 database environment file at ${DB_ENV_FILE}"
  else
    chmod 0600 "${DB_ENV_FILE}"
    log_msg "Using existing database environment file at ${DB_ENV_FILE}"
  fi

  set -a
  # shellcheck disable=SC1090
  . "${DB_ENV_FILE}"
  set +a

  for req in POSTGRES_PASSWORD AA_MIGRATE_PASSWORD AA_APP_PASSWORD DATABASE_URL AA_MIGRATE_DATABASE_URL; do
    eval "val=\${${req}:-}"
    if [ -z "${val}" ]; then
      log_msg "ERROR: ${req} is missing or empty in ${DB_ENV_FILE}"
      exit 1
    fi
  done
}

# Poll pg_isready inside the pgvector container until ready or timeout expires.
# Fails loudly with container diagnostics if Postgres does not become healthy.
wait_for_pgvector() {
  compose_bin="$1"
  elapsed=0
  pg_user="${POSTGRES_USER:-postgres}"
  pg_db="${AA_PG_DB:-agentic_assistant}"

  while [ "${elapsed}" -lt "${MAX_WAIT_SECS}" ]; do
    if "${compose_bin}" compose -f "${COMPOSE_FILE}" --env-file "${DB_ENV_FILE}" exec -T pgvector \
      pg_isready -U "${pg_user}" -d "${pg_db}" >/dev/null 2>&1; then
      log_msg "pgvector is ready on ${AA_PG_HOST:-127.0.0.1}:${AA_PG_PORT:-5433}/${pg_db} (${elapsed}s)"
      return 0
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done

  log_msg "ERROR: pgvector failed to become ready within ${MAX_WAIT_SECS}s"
  "${compose_bin}" compose -f "${COMPOSE_FILE}" --env-file "${DB_ENV_FILE}" ps >&2
  return 1
}

# Start the pgvector container and wait until PostgreSQL accepts connections.
# Uses explicit credentials from ~/.config/agentic-assistant/db.env.
main() {
  if [ ! -f "${COMPOSE_FILE}" ]; then
    log_msg "ERROR: compose file not found at ${COMPOSE_FILE}"
    exit 1
  fi

  compose_bin="$(detect_compose_bin)"
  ensure_db_env

  log_msg "Starting pgvector via ${compose_bin} compose"
  compose_log="$(mktemp)"
  trap 'rm -f "${compose_log}"' EXIT
  if ! "${compose_bin}" compose -f "${COMPOSE_FILE}" --env-file "${DB_ENV_FILE}" up -d pgvector >"${compose_log}" 2>&1; then
    sed -E 's/([A-Z_]*PASSWORD)=[^[:space:]]+/\1=<redacted>/g' "${compose_log}" >&2
    exit 1
  fi
  rm -f "${compose_log}"
  trap - EXIT
  wait_for_pgvector "${compose_bin}"
}

main "$@"
