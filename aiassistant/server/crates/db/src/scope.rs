//! Tenant, team, and user RLS scope context and transactional DB executor.

use std::future::Future;
use std::pin::Pin;

use aa_protocol::enums::RecordStatus;
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, Statement,
    TransactionTrait,
};
use uuid::Uuid;

use crate::error::{DbError, DbResult};
use crate::sqlite_vec::{parse_sqlite_uuid, sqlite_now_rfc3339};

fn uuid_param(id: Uuid, backend: DbBackend) -> sea_orm::Value {
    if backend == DbBackend::Sqlite {
        id.to_string().into()
    } else {
        id.into()
    }
}

fn parse_row_uuid(row: &sea_orm::QueryResult, col: &str, backend: DbBackend) -> DbResult<Uuid> {
    if backend == DbBackend::Sqlite {
        let raw: String = row.try_get("", col)?;
        parse_sqlite_uuid(&raw)
    } else {
        Ok(row.try_get("", col)?)
    }
}

/// Well-known UUID of the seeded `default` tenant.
pub const DEFAULT_TENANT_PUBLIC_ID: &str = "00000000-0000-4000-8000-000000000001";

/// Resolved tenant/team/user security context attached to every [`ScopedDb`]
/// transaction and propagated to PostgreSQL via transaction-local `set_config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeContext {
    /// Internal numeric `tenants.id` (never serialized across external API boundaries).
    pub tenant_id: i64,
    /// Internal numeric `teams.id` memberships applied to `app.team_ids`.
    pub team_ids: Vec<i64>,
    /// Internal numeric `users.id` applied to `app.user_id`.
    pub user_id: i64,
    /// True when the caller holds `rules:admin` / `*:admin` scope for Tenant-scoped writes.
    pub can_admin_rules: bool,
    /// External `tenants.public_id` UUID for API boundaries and logging.
    pub tenant_public_id: Uuid,
    /// External `users.public_id` UUID for API boundaries and logging.
    pub user_public_id: Uuid,
}

impl ScopeContext {
    /// Formats `team_ids` as the comma-separated `app.team_ids` setting string.
    pub fn team_ids_csv(&self) -> String {
        self.team_ids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Request-scoped database wrapper executing every query inside a PostgreSQL
/// transaction configured with transaction-local `app.*` RLS settings.
#[derive(Clone, Debug)]
pub struct ScopedDb {
    pool: DatabaseConnection,
    pub(crate) scope: ScopeContext,
}

impl ScopedDb {
    /// Binds a [`DatabaseConnection`] pool to an authenticated [`ScopeContext`].
    pub const fn new(pool: DatabaseConnection, scope: ScopeContext) -> Self {
        Self { pool, scope }
    }

    /// Returns the bound [`ScopeContext`].
    pub const fn scope(&self) -> &ScopeContext {
        &self.scope
    }

    /// Returns a reference to the underlying SeaORM connection pool.
    pub const fn pool(&self) -> &DatabaseConnection {
        &self.pool
    }

    /// Resolves the `ScopeContext` for local single-user mode from seeded `default`
    /// tenant/team slugs without exposing or bypassing RLS outside the auth boundary.
    #[tracing::instrument(name = "aa_db.resolve_local_scope", skip(pool))]
    pub async fn resolve_local_scope(
        pool: &DatabaseConnection,
        tenant_slug: &str,
        team_slug: &str,
        can_admin_rules: bool,
    ) -> DbResult<ScopeContext> {
        let slug = tenant_slug.trim();
        let team_name = team_slug.trim();
        if slug.is_empty() || team_name.is_empty() {
            return Err(DbError::InvalidInput(
                "tenant_slug and team_slug must not be empty".to_string(),
            ));
        }

        let backend = pool.get_database_backend();
        let tx = pool.begin().await.map_err(DbError::from_db_err)?;

        if backend == DbBackend::Postgres {
            tx.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT set_config('app.auth_tenant_slug', $1, true)",
                [slug.into()],
            ))
            .await
            .map_err(DbError::from_db_err)?;
        }

        let tenant_row = tx
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                "SELECT id, public_id FROM tenants WHERE slug = $1",
                [slug.into()],
            ))
            .await
            .map_err(DbError::from_db_err)?
            .ok_or_else(|| DbError::NotFound(format!("tenant slug {slug:?}")))?;
        let tenant_id: i64 = tenant_row.try_get("", "id")?;
        let tenant_public_id: Uuid = if backend == DbBackend::Sqlite {
            let raw: String = tenant_row.try_get("", "public_id")?;
            crate::sqlite_vec::parse_sqlite_uuid(&raw)?
        } else {
            tenant_row.try_get("", "public_id")?
        };

        if backend == DbBackend::Postgres {
            tx.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT set_config('app.tenant_id', $1, true)",
                [tenant_id.to_string().into()],
            ))
            .await
            .map_err(DbError::from_db_err)?;
        }

        let team_rows = tx
            .query_all_raw(Statement::from_sql_and_values(
                backend,
                "SELECT id FROM teams WHERE tenant_id = $1 AND name = $2 AND status = $3 ORDER BY id ASC",
                [
                    tenant_id.into(),
                    team_name.into(),
                    RecordStatus::Active.as_i16().into(),
                ],
            ))
            .await
            .map_err(DbError::from_db_err)?;
        let mut team_ids = Vec::with_capacity(team_rows.len());
        for row in team_rows {
            team_ids.push(row.try_get("", "id")?);
        }

        let user_row = tx
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                "SELECT id, public_id FROM users WHERE tenant_id = $1 AND external_sub = 'local'",
                [tenant_id.into()],
            ))
            .await
            .map_err(DbError::from_db_err)?
            .ok_or_else(|| {
                DbError::NotFound(format!("local user for tenant {tenant_public_id}"))
            })?;
        let user_id: i64 = user_row.try_get("", "id")?;
        let user_public_id: Uuid = if backend == DbBackend::Sqlite {
            let raw: String = user_row.try_get("", "public_id")?;
            crate::sqlite_vec::parse_sqlite_uuid(&raw)?
        } else {
            user_row.try_get("", "public_id")?
        };

        tx.commit().await.map_err(DbError::from_db_err)?;

        Ok(ScopeContext {
            tenant_id,
            team_ids,
            user_id,
            can_admin_rules,
            tenant_public_id,
            user_public_id,
        })
    }

    /// Resolves (and provisions when absent) an OIDC-authenticated tenant, user,
    /// and matching team numeric IDs inside an RLS-scoped transaction.
    #[tracing::instrument(
        name = "aa_db.resolve_oidc_scope",
        skip(pool, external_sub, email, display_name, team_refs)
    )]
    pub async fn resolve_oidc_scope(
        pool: &DatabaseConnection,
        tenant_public_id: Uuid,
        external_sub: &str,
        team_refs: &[String],
        email: Option<&str>,
        display_name: Option<&str>,
        can_admin_rules: bool,
    ) -> DbResult<ScopeContext> {
        let sub = external_sub.trim();
        if sub.is_empty() {
            return Err(DbError::InvalidInput(
                "external_sub must not be empty".to_string(),
            ));
        }

        let backend = pool.get_database_backend();
        let tx = pool.begin().await.map_err(DbError::from_db_err)?;

        if backend == DbBackend::Postgres {
            tx.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT set_config('app.auth_tenant_public_id', $1, true)",
                [tenant_public_id.to_string().into()],
            ))
            .await
            .map_err(DbError::from_db_err)?;
        }

        let fallback_slug = format!("tenant-{tenant_public_id}");
        let existing_tenant = tx
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                "SELECT id FROM tenants WHERE public_id = $1",
                [uuid_param(tenant_public_id, backend)],
            ))
            .await
            .map_err(DbError::from_db_err)?;

        let tenant_id: i64 = if let Some(row) = existing_tenant {
            row.try_get("", "id")?
        } else {
            let inserted = if backend == DbBackend::Sqlite {
                tx.query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO tenants (public_id, slug, status, created_at)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (public_id) DO NOTHING
                     RETURNING id",
                    [
                        uuid_param(tenant_public_id, backend),
                        fallback_slug.into(),
                        RecordStatus::Active.as_i16().into(),
                        sqlite_now_rfc3339().into(),
                    ],
                ))
                .await
            } else {
                tx.query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "INSERT INTO tenants (public_id, slug, status)
                     VALUES ($1, $2, $3)
                     ON CONFLICT (public_id) DO NOTHING
                     RETURNING id",
                    [
                        uuid_param(tenant_public_id, backend),
                        fallback_slug.into(),
                        RecordStatus::Active.as_i16().into(),
                    ],
                ))
                .await
            }
            .map_err(DbError::from_db_err)?;
            if let Some(row) = inserted {
                row.try_get("", "id")?
            } else {
                tx.query_one_raw(Statement::from_sql_and_values(
                    backend,
                    "SELECT id FROM tenants WHERE public_id = $1",
                    [uuid_param(tenant_public_id, backend)],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("tenant {tenant_public_id}")))?
                .try_get("", "id")?
            }
        };

        if backend == DbBackend::Postgres {
            tx.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT set_config('app.tenant_id', $1, true)",
                [tenant_id.to_string().into()],
            ))
            .await
            .map_err(DbError::from_db_err)?;
        }

        let display = display_name.unwrap_or("").trim().to_string();
        let email_val = email
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let user_row = if backend == DbBackend::Sqlite {
            let new_pid = Uuid::new_v4();
            tx.query_one_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO users (public_id, tenant_id, external_sub, email, display_name, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (tenant_id, external_sub) DO UPDATE
                    SET email = COALESCE(excluded.email, users.email),
                        display_name = CASE WHEN excluded.display_name <> '' THEN excluded.display_name ELSE users.display_name END
                 RETURNING id, public_id",
                [
                    new_pid.to_string().into(),
                    tenant_id.into(),
                    sub.into(),
                    email_val.into(),
                    display.into(),
                    sqlite_now_rfc3339().into(),
                ],
            ))
            .await
        } else {
            tx.query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO users (tenant_id, external_sub, email, display_name)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (tenant_id, external_sub) DO UPDATE
                    SET email = COALESCE(EXCLUDED.email, users.email),
                        display_name = CASE WHEN EXCLUDED.display_name <> '' THEN EXCLUDED.display_name ELSE users.display_name END
                 RETURNING id, public_id",
                [
                    tenant_id.into(),
                    sub.into(),
                    email_val.into(),
                    display.into(),
                ],
            ))
            .await
        }
        .map_err(DbError::from_db_err)?
        .ok_or_else(|| DbError::NotFound("failed to upsert OIDC user".to_string()))?;
        let user_id: i64 = user_row.try_get("", "id")?;
        let user_public_id = parse_row_uuid(&user_row, "public_id", backend)?;

        let mut team_ids = Vec::new();
        for raw_ref in team_refs {
            let trimmed = raw_ref.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(team_uuid) = Uuid::parse_str(trimmed) {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        backend,
                        "INSERT INTO teams (public_id, tenant_id, name, status)
                         VALUES ($1, $2, $3, $4)
                         ON CONFLICT (public_id) DO UPDATE SET public_id = excluded.public_id
                         RETURNING id, tenant_id",
                        [
                            uuid_param(team_uuid, backend),
                            tenant_id.into(),
                            format!("team-{team_uuid}").into(),
                            RecordStatus::Active.as_i16().into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;
                if let Some(r) = row {
                    let row_tenant: i64 = r.try_get("", "tenant_id")?;
                    if row_tenant == tenant_id {
                        team_ids.push(r.try_get("", "id")?);
                    }
                }
            } else {
                let existing = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        backend,
                        "SELECT id FROM teams WHERE tenant_id = $1 AND name = $2 ORDER BY id ASC LIMIT 1",
                        [tenant_id.into(), trimmed.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;
                if let Some(r) = existing {
                    team_ids.push(r.try_get("", "id")?);
                } else {
                    let inserted = if backend == DbBackend::Sqlite {
                        let team_pid = Uuid::new_v4();
                        tx.query_one_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            "INSERT INTO teams (public_id, tenant_id, name, status, created_at)
                             VALUES ($1, $2, $3, $4, $5)
                             RETURNING id",
                            [
                                team_pid.to_string().into(),
                                tenant_id.into(),
                                trimmed.into(),
                                RecordStatus::Active.as_i16().into(),
                                sqlite_now_rfc3339().into(),
                            ],
                        ))
                        .await
                    } else {
                        tx.query_one_raw(Statement::from_sql_and_values(
                            DbBackend::Postgres,
                            "INSERT INTO teams (tenant_id, name, status)
                             VALUES ($1, $2, $3)
                             RETURNING id",
                            [
                                tenant_id.into(),
                                trimmed.into(),
                                RecordStatus::Active.as_i16().into(),
                            ],
                        ))
                        .await
                    }
                    .map_err(DbError::from_db_err)?;
                    if let Some(r) = inserted {
                        team_ids.push(r.try_get("", "id")?);
                    }
                }
            }
        }
        team_ids.sort_unstable();
        team_ids.dedup();

        tx.commit().await.map_err(DbError::from_db_err)?;

        Ok(ScopeContext {
            tenant_id,
            team_ids,
            user_id,
            can_admin_rules,
            tenant_public_id,
            user_public_id,
        })
    }

    /// Executes `operation` inside a PostgreSQL transaction after setting
    /// transaction-local `app.tenant_id`, `app.user_id`, `app.team_ids`, and
    /// `app.can_admin_rules` GUCs enforced by `FORCE ROW LEVEL SECURITY`.
    pub async fn with_tx<T, F>(&self, operation: F) -> DbResult<T>
    where
        F: for<'tx> FnOnce(
            &'tx DatabaseTransaction,
        ) -> Pin<Box<dyn Future<Output = DbResult<T>> + Send + 'tx>>,
    {
        let backend = self.pool.get_database_backend();
        let tx = self.pool.begin().await.map_err(DbError::from_db_err)?;
        if backend == DbBackend::Postgres
            && let Err(err) = apply_scope_settings(&tx, &self.scope).await
        {
            let _ = tx.rollback().await;
            return Err(err);
        }

        match operation(&tx).await {
            Ok(value) => {
                tx.commit().await.map_err(DbError::from_db_err)?;
                Ok(value)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    /// Creates a new team in the active tenant and returns its external UUID.
    #[tracing::instrument(name = "aa_db.create_team", skip(self, name))]
    pub async fn create_team(&self, name: &str) -> DbResult<Uuid> {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            return Err(DbError::InvalidInput(
                "team name cannot be empty".to_string(),
            ));
        }
        let tenant_id = self.scope.tenant_id;
        self.with_tx(|tx| {
            Box::pin(async move {
                let backend = tx.get_database_backend();
                let row = if backend == DbBackend::Sqlite {
                    let team_pid = Uuid::new_v4();
                    tx.query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "INSERT INTO teams (public_id, tenant_id, name, status, created_at)
                         VALUES ($1, $2, $3, $4, $5)
                         RETURNING public_id",
                        [
                            team_pid.to_string().into(),
                            tenant_id.into(),
                            trimmed.into(),
                            RecordStatus::Active.as_i16().into(),
                            sqlite_now_rfc3339().into(),
                        ],
                    ))
                    .await
                } else {
                    tx.query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO teams (tenant_id, name, status)
                         VALUES ($1, $2, $3)
                         RETURNING public_id",
                        [
                            tenant_id.into(),
                            trimmed.into(),
                            RecordStatus::Active.as_i16().into(),
                        ],
                    ))
                    .await
                }
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound("failed to create team".to_string()))?;
                parse_row_uuid(&row, "public_id", backend)
            })
        })
        .await
    }

    /// Resolves a team UUID (`teams.public_id`) inside the current tenant to its
    /// internal `teams.id` surrogate key, validating membership when `scope_code == Team`.
    pub(crate) async fn resolve_team_internal_id(
        tx: &DatabaseTransaction,
        tenant_id: i64,
        default_team_ids: &[i64],
        team_public_id: Option<Uuid>,
    ) -> DbResult<Option<i64>> {
        let Some(public_id) = team_public_id else {
            return Ok(default_team_ids.first().copied());
        };

        let backend = tx.get_database_backend();
        let pid_val: sea_orm::Value = if backend == DbBackend::Sqlite {
            public_id.to_string().into()
        } else {
            public_id.into()
        };
        let row = tx
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                "SELECT id FROM teams WHERE tenant_id = $1 AND public_id = $2",
                [tenant_id.into(), pid_val],
            ))
            .await
            .map_err(DbError::from_db_err)?
            .ok_or_else(|| DbError::NotFound(format!("team {public_id}")))?;
        Ok(Some(row.try_get("", "id")?))
    }
}

/// Applies all four transaction-local RLS session parameters atomically.
pub(crate) async fn apply_scope_settings(
    tx: &DatabaseTransaction,
    scope: &ScopeContext,
) -> DbResult<()> {
    let tenant_val = scope.tenant_id.to_string();
    let user_val = scope.user_id.to_string();
    let team_val = scope.team_ids_csv();
    let admin_val = if scope.can_admin_rules {
        "true"
    } else {
        "false"
    };

    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT
            set_config('app.tenant_id', $1, true),
            set_config('app.user_id', $2, true),
            set_config('app.team_ids', $3, true),
            set_config('app.can_admin_rules', $4, true)",
        [
            tenant_val.into(),
            user_val.into(),
            team_val.into(),
            admin_val.into(),
        ],
    ))
    .await
    .map_err(DbError::from_db_err)?;

    Ok(())
}
