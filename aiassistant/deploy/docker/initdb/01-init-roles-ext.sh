#!/usr/bin/env bash
set -euo pipefail

# Log an informational message to stderr without exposing sensitive values.
# Avoids polluting stdout inside postgres entrypoint initialization hooks.
log_info() {
  printf '[initdb] %s\n' "$*" >&2
}

# Ensure a named environment variable is set and non-empty.
# Fails loudly so postgres never initializes with empty role credentials.
require_env() {
  var_name="$1"
  eval "var_val=\${${var_name}:-}"
  if [ -z "${var_val}" ]; then
    printf '[initdb] ERROR: required environment variable %s is unset or empty\n' "${var_name}" >&2
    exit 1
  fi
}

# Initialize extensions, DDL owner role (aa_migrate), and least-privilege
# runtime role (aa_app) with default privileges for future migrated objects.
main() {
  require_env "AA_MIGRATE_PASSWORD"
  require_env "AA_APP_PASSWORD"

  pg_user="${POSTGRES_USER:-postgres}"
  pg_db="${POSTGRES_DB:-agentic_assistant}"

  log_info "Configuring extensions and roles in database ${pg_db}"

  psql -v ON_ERROR_STOP=1 \
    --username "${pg_user}" \
    --dbname "${pg_db}" \
    -v aa_db="${pg_db}" \
    -v aa_migrate_pw="${AA_MIGRATE_PASSWORD}" \
    -v aa_app_pw="${AA_APP_PASSWORD}" <<'SQL'
CREATE EXTENSION IF NOT EXISTS vector;
CREATE EXTENSION IF NOT EXISTS pgcrypto;

SELECT format(
  'CREATE ROLE aa_migrate WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE PASSWORD %L',
  :'aa_migrate_pw'
)
WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'aa_migrate')
\gexec

ALTER ROLE aa_migrate WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE PASSWORD :'aa_migrate_pw';

SELECT format(
  'CREATE ROLE aa_app WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS PASSWORD %L',
  :'aa_app_pw'
)
WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'aa_app')
\gexec

ALTER ROLE aa_app WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS PASSWORD :'aa_app_pw';

GRANT CONNECT, TEMP, CREATE ON DATABASE :"aa_db" TO aa_migrate;
GRANT CONNECT, TEMP ON DATABASE :"aa_db" TO aa_app;

ALTER SCHEMA public OWNER TO aa_migrate;
REVOKE ALL ON SCHEMA public FROM PUBLIC;
GRANT USAGE, CREATE ON SCHEMA public TO aa_migrate;
GRANT USAGE ON SCHEMA public TO aa_app;

GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO aa_app;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO aa_app;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO aa_app;

ALTER DEFAULT PRIVILEGES FOR ROLE aa_migrate IN SCHEMA public
  GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO aa_app;
ALTER DEFAULT PRIVILEGES FOR ROLE aa_migrate IN SCHEMA public
  GRANT USAGE, SELECT ON SEQUENCES TO aa_app;
ALTER DEFAULT PRIVILEGES FOR ROLE aa_migrate IN SCHEMA public
  GRANT EXECUTE ON FUNCTIONS TO aa_app;

ALTER DEFAULT PRIVILEGES FOR ROLE aa_migrate
  GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO aa_app;
ALTER DEFAULT PRIVILEGES FOR ROLE aa_migrate
  GRANT USAGE, SELECT ON SEQUENCES TO aa_app;
ALTER DEFAULT PRIVILEGES FOR ROLE aa_migrate
  GRANT EXECUTE ON FUNCTIONS TO aa_app;
SQL

  log_info "Completed extensions and role setup for aa_migrate and aa_app"
}

main "$@"
