//! Explicit database schema migration runner invoked only by `aa-server migrate`.

use aa_db::{DbConfig, connect_pool};
use aa_migration::Migrator;
use aa_protocol::config::AssistantConfig;
use sea_orm::{DatabaseConnection, DbErr};
use sea_orm_migration::MigratorTrait;
use tracing::info;

use crate::cli::{MigrateAction, MigrateArgs};
use crate::error::DaemonError;

/// Summary of an explicit migration CLI execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateOutcome {
    /// Action executed (`up`, `status`, or `down`).
    pub action: MigrateAction,
    /// Applied migration count after operation (when inspected via `status`).
    pub applied_count: usize,
    /// Pending migration count after operation (when inspected via `status`).
    pub pending_count: usize,
}

/// Resolves migration database config using `AA_MIGRATE_DATABASE_URL` / `DATABASE_MIGRATE_URL` if set, falling back to config.
pub fn migration_db_config(config: &AssistantConfig) -> Result<DbConfig, DaemonError> {
    for env_key in ["AA_MIGRATE_DATABASE_URL", "DATABASE_MIGRATE_URL"] {
        if std::env::var(env_key)
            .map(|val| !val.trim().is_empty())
            .unwrap_or(false)
        {
            return DbConfig::from_env(env_key).map_err(DaemonError::from);
        }
    }
    DbConfig::from_env(&config.server.database_url_env).map_err(DaemonError::from)
}

/// Applies or inspects schema migrations strictly via the explicit CLI path.
pub async fn run_migrate_command(
    config: &AssistantConfig,
    args: &MigrateArgs,
) -> Result<MigrateOutcome, DaemonError> {
    let db_cfg = migration_db_config(config)?;
    let pool = connect_pool(&db_cfg).await?;
    run_migrate_with_connection::<Migrator>(&pool, args).await
}

/// Generic migration executor parameterized over `MigratorTrait` for testability.
pub async fn run_migrate_with_connection<M: MigratorTrait>(
    conn: &DatabaseConnection,
    args: &MigrateArgs,
) -> Result<MigrateOutcome, DaemonError> {
    match args.action {
        MigrateAction::Up => {
            exec_apply_all::<M>(conn)
                .await
                .map_err(|err| DaemonError::Migration(err.to_string()))?;
            let (applied, pending) = inspect_counts::<M>(conn)
                .await
                .map_err(|err| DaemonError::Migration(err.to_string()))?;
            info!(
                applied_count = applied,
                pending_count = pending,
                "Applied database schema migrations"
            );
            Ok(MigrateOutcome {
                action: MigrateAction::Up,
                applied_count: applied,
                pending_count: pending,
            })
        }
        MigrateAction::Status => {
            let (applied, pending) = inspect_counts::<M>(conn)
                .await
                .map_err(|err| DaemonError::Migration(err.to_string()))?;
            info!(
                applied_count = applied,
                pending_count = pending,
                "Inspected database migration status"
            );
            Ok(MigrateOutcome {
                action: MigrateAction::Status,
                applied_count: applied,
                pending_count: pending,
            })
        }
        MigrateAction::Down => {
            exec_rollback::<M>(conn, args.steps)
                .await
                .map_err(|err| DaemonError::Migration(err.to_string()))?;
            let (applied, pending) = inspect_counts::<M>(conn)
                .await
                .map_err(|err| DaemonError::Migration(err.to_string()))?;
            info!(
                steps = args.steps,
                applied_count = applied,
                pending_count = pending,
                "Rolled back database schema migrations"
            );
            Ok(MigrateOutcome {
                action: MigrateAction::Down,
                applied_count: applied,
                pending_count: pending,
            })
        }
    }
}

async fn exec_apply_all<M: MigratorTrait>(conn: &DatabaseConnection) -> Result<(), DbErr> {
    M::up(conn, None).await
}

async fn exec_rollback<M: MigratorTrait>(
    conn: &DatabaseConnection,
    steps: u32,
) -> Result<(), DbErr> {
    M::down(conn, Some(steps)).await
}

async fn inspect_counts<M: MigratorTrait>(
    conn: &DatabaseConnection,
) -> Result<(usize, usize), DbErr> {
    let applied = M::get_applied_migrations(conn).await?.len();
    let pending = M::get_pending_migrations(conn).await?.len();
    Ok((applied, pending))
}
