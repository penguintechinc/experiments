//! SeaORM PostgreSQL migrations, Row-Level Security policies, baseline seeds,
//! and read-only schema readiness verification for `agentic-assistant`.

use std::collections::BTreeSet;

use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};
use sea_orm_migration::prelude::*;

pub mod m20261209_000001_initial_schema;
pub mod m20261209_000002_seed_defaults;
pub mod m20261209_000003_rls_policies;
pub mod m20261210_000004_halfvec_indexes;
pub mod m20261229_000005_repo_isolation_forums_dms;

/// All 19 application tables required in the active database schema.
pub const EXPECTED_TABLES: [&str; 19] = [
    "tenants",
    "teams",
    "users",
    "packages",
    "preferences",
    "facts",
    "entities",
    "relationships",
    "team_lessons",
    "arch_rules",
    "doc_watches",
    "boards",
    "tasks",
    "task_notes",
    "handoffs",
    "rule_proposals",
    "forum_topics",
    "forum_posts",
    "direct_messages",
];

/// Well-known UUID for the seeded `default` tenant.
pub const DEFAULT_TENANT_PUBLIC_ID: &str = "00000000-0000-4000-8000-000000000001";

/// Well-known UUID for the seeded `default` team.
pub const DEFAULT_TEAM_PUBLIC_ID: &str = "00000000-0000-4000-8000-000000000002";

/// Well-known UUID for the seeded `local` user.
pub const DEFAULT_USER_PUBLIC_ID: &str = "00000000-0000-4000-8000-000000000003";

/// Errors raised when verifying PostgreSQL schema readiness at server startup.
#[derive(Debug, thiserror::Error)]
pub enum MigrationVerifyError {
    /// Underlying database query failed while checking tables or migration state.
    #[error("schema readiness query failed: {0}")]
    Database(#[from] DbErr),
    /// One or more required application tables are absent from the current schema.
    #[error("missing required database tables (run ./scripts/migrate.sh): {missing:?}")]
    MissingTables {
        /// Names of expected tables missing from `information_schema.tables`.
        missing: Vec<String>,
    },
    /// SeaORM reported unapplied migrations; server refuses to auto-migrate.
    #[error("pending database migrations detected (run ./scripts/migrate.sh): {pending:?}")]
    PendingMigrations {
        /// Migration identifiers that have not been applied by `aa_migrate`.
        pending: Vec<String>,
    },
}

/// Ordered SeaORM migrator defining the complete PostgreSQL + `pgvector` schema.
pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261209_000001_initial_schema::Migration),
            Box::new(m20261209_000002_seed_defaults::Migration),
            Box::new(m20261209_000003_rls_policies::Migration),
            Box::new(m20261210_000004_halfvec_indexes::Migration),
            Box::new(m20261229_000005_repo_isolation_forums_dms::Migration),
        ]
    }
}

/// Verifies read-only that all 19 schema tables exist and zero SeaORM migrations
/// remain pending. Never executes DDL or automatic migrations at runtime.
pub async fn verify_schema_ready(db: &DatabaseConnection) -> Result<(), MigrationVerifyError> {
    let backend = db.get_database_backend();
    let table_sql = if backend == DbBackend::Sqlite {
        "SELECT name AS table_name FROM sqlite_master WHERE type = 'table'"
    } else {
        "SELECT table_name::text AS table_name
         FROM information_schema.tables
         WHERE table_schema = current_schema()
           AND table_type = 'BASE TABLE'"
    };
    let rows = db
        .query_all_raw(Statement::from_string(backend, table_sql))
        .await?;

    let mut present = BTreeSet::new();
    for row in rows {
        let name: String = row.try_get("", "table_name")?;
        present.insert(name);
    }

    let missing: Vec<String> = EXPECTED_TABLES
        .iter()
        .filter(|table| !present.contains(**table))
        .map(|table| (*table).to_string())
        .collect();
    if !missing.is_empty() {
        return Err(MigrationVerifyError::MissingTables { missing });
    }

    let pending: Vec<String> = Migrator::get_pending_migrations_read_only(db)
        .await?
        .into_iter()
        .map(|m| m.name().to_string())
        .collect();
    if !pending.is_empty() {
        return Err(MigrationVerifyError::PendingMigrations { pending });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectOptions, Database, TransactionTrait};
    use std::path::PathBuf;
    use std::time::Duration;

    fn load_test_db_urls() -> Result<(String, String), String> {
        let mut app_url = std::env::var("DATABASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let mut migrate_url = std::env::var("AA_MIGRATE_DATABASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());

        if app_url.is_none() || migrate_url.is_none() {
            let env_path = std::env::var_os("AA_DB_ENV_FILE")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|h| PathBuf::from(h).join(".config/agentic-assistant/db.env"))
                })
                .ok_or_else(|| "HOME/AA_DB_ENV_FILE not set".to_string())?;
            let contents = std::fs::read_to_string(&env_path)
                .map_err(|e| format!("failed to read {}: {e}", env_path.display()))?;
            for line in contents.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = trimmed.split_once('=') {
                    let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                    if k.trim() == "DATABASE_URL" && app_url.is_none() {
                        app_url = Some(val);
                    } else if k.trim() == "AA_MIGRATE_DATABASE_URL" && migrate_url.is_none() {
                        migrate_url = Some(val);
                    }
                }
            }
        }

        match (app_url, migrate_url) {
            (Some(a), Some(m)) => Ok((a, m)),
            _ => Err("DATABASE_URL or AA_MIGRATE_DATABASE_URL missing".to_string()),
        }
    }

    async fn connect_with_schema(url: &str, schema: &str) -> DatabaseConnection {
        let mut opts = ConnectOptions::new(url.to_string());
        opts.max_connections(4)
            .connect_timeout(Duration::from_secs(5))
            .sqlx_logging(false)
            .set_schema_search_path(schema.to_string());
        Database::connect(opts)
            .await
            .expect("connect to postgres for migration test")
    }

    #[tokio::test]
    async fn isolated_schema_up_down_up_and_verify_ready() {
        let (app_url, migrate_url) = load_test_db_urls().expect("db.env or env vars required");
        let schema = format!("aa_mig_test_{}", std::process::id());
        let search_path = format!("{schema},public");

        // Create isolated test schema owned by aa_migrate.
        let root_conn = connect_with_schema(&migrate_url, "public").await;
        root_conn
            .execute_unprepared(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
            .await
            .expect("drop stale test schema");
        root_conn
            .execute_unprepared(&format!("CREATE SCHEMA \"{schema}\""))
            .await
            .expect("create isolated test schema");

        let mig_db = connect_with_schema(&migrate_url, &search_path).await;
        Migrator::up(&mig_db, None)
            .await
            .expect("initial Migrator::up");

        // Grant aa_app DML access inside the ephemeral test schema (in `public`
        // this is already configured by ALTER DEFAULT PRIVILEGES in initdb).
        root_conn
            .execute_unprepared(&format!(
                "GRANT USAGE ON SCHEMA \"{schema}\" TO aa_app;
                 GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA \"{schema}\" TO aa_app;
                 GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA \"{schema}\" TO aa_app;"
            ))
            .await
            .expect("grant aa_app privileges on test schema");

        let app_db = connect_with_schema(&app_url, &search_path).await;
        verify_schema_ready(&app_db)
            .await
            .expect("verify_schema_ready must succeed for aa_app after migration");

        // Verify seeded baseline rules and doc watches under tenant scope.
        let tx = app_db.begin().await.expect("begin tx");
        tx.execute_unprepared("SELECT set_config('app.auth_tenant_slug', 'default', true)")
            .await
            .expect("set tenant slug lookup");
        let tenant_row = tx
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT id FROM tenants WHERE slug = 'default'",
            ))
            .await
            .expect("query tenant")
            .expect("seeded default tenant exists");
        let tenant_id: i64 = tenant_row.try_get("", "id").expect("tenant id");

        tx.execute_unprepared(&format!(
            "SELECT set_config('app.tenant_id', '{tenant_id}', true)"
        ))
        .await
        .expect("set tenant_id");

        let rule_count: i64 = tx
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT COUNT(*) AS cnt FROM arch_rules",
            ))
            .await
            .expect("count rules")
            .expect("row")
            .try_get("", "cnt")
            .expect("cnt");
        assert_eq!(rule_count, 6);

        let watch_count: i64 = tx
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT COUNT(*) AS cnt FROM doc_watches",
            ))
            .await
            .expect("count watches")
            .expect("row")
            .try_get("", "cnt")
            .expect("cnt");
        assert_eq!(watch_count, 2);
        tx.commit().await.expect("commit");
        drop(app_db);

        // Full down rollback and clean re-apply.
        Migrator::down(&mig_db, None)
            .await
            .expect("Migrator::down full rollback");

        let err = verify_schema_ready(&mig_db)
            .await
            .expect_err("schema should fail verify after full down");
        assert!(matches!(err, MigrationVerifyError::MissingTables { .. }));

        Migrator::up(&mig_db, None)
            .await
            .expect("Migrator::up re-apply after down");
        verify_schema_ready(&mig_db)
            .await
            .expect("verify_schema_ready passes after re-up");

        drop(mig_db);
        root_conn
            .execute_unprepared(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
            .await
            .expect("cleanup isolated test schema");
    }

    #[tokio::test]
    async fn public_schema_migrated_and_ready() {
        let (app_url, migrate_url) = load_test_db_urls().expect("db.env or env vars required");
        let mig_db = connect_with_schema(&migrate_url, "public").await;

        // Serialize concurrent workspace test runs when ensuring public schema migrations.
        let tx = mig_db.begin().await.expect("begin advisory lock tx");
        tx.execute_unprepared("SELECT pg_advisory_xact_lock(8421001)")
            .await
            .expect("acquire migration lock");
        Migrator::up(&tx, None)
            .await
            .expect("ensure public schema migrated");
        tx.commit().await.expect("release migration lock");

        let app_db = connect_with_schema(&app_url, "public").await;
        verify_schema_ready(&app_db)
            .await
            .expect("public schema ready for aa_app");
    }

    #[tokio::test]
    async fn sqlite_memory_up_down_up_and_verify_ready() {
        let mut opts = ConnectOptions::new("sqlite::memory:".to_string());
        opts.max_connections(1).sqlx_logging(false);
        let db = Database::connect(opts)
            .await
            .expect("connect in-memory sqlite");

        Migrator::up(&db, None)
            .await
            .expect("apply migrations on sqlite");
        verify_schema_ready(&db)
            .await
            .expect("sqlite schema ready after up");

        let tbl_count: i64 = db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                format!(
                    "SELECT COUNT(*) AS cnt FROM sqlite_master WHERE type = 'table' AND name IN ({})",
                    EXPECTED_TABLES
                        .iter()
                        .map(|t| format!("'{t}'"))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            ))
            .await
            .expect("count expected tables")
            .expect("row")
            .try_get("", "cnt")
            .expect("cnt");
        assert_eq!(tbl_count, EXPECTED_TABLES.len() as i64);

        Migrator::down(&db, None)
            .await
            .expect("rollback migrations on sqlite");
        let err = verify_schema_ready(&db)
            .await
            .expect_err("sqlite schema should fail verify after full down");
        assert!(matches!(err, MigrationVerifyError::MissingTables { .. }));

        Migrator::up(&db, None)
            .await
            .expect("re-apply migrations on sqlite");
        verify_schema_ready(&db)
            .await
            .expect("sqlite schema ready after re-up");
    }
}
