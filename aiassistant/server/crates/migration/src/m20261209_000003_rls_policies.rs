//! Row-Level Security migration enabling and forcing tenant and scope isolation
//! across all 16 PostgreSQL tables.

use sea_orm_migration::prelude::*;

use crate::EXPECTED_TABLES;

/// Migration enabling and forcing PostgreSQL Row-Level Security policies.
#[derive(DeriveMigrationName)]
pub struct Migration;

const SCOPED_TABLES: [&str; 9] = [
    "preferences",
    "facts",
    "entities",
    "relationships",
    "team_lessons",
    "arch_rules",
    "packages",
    "handoffs",
    "rule_proposals",
];

const TENANT_ONLY_TABLES: [&str; 6] = [
    "teams",
    "users",
    "doc_watches",
    "boards",
    "tasks",
    "task_notes",
];

const SCOPED_SELECT_PREDICATE: &str = "
    tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint
    AND (
        (scope_code = 5 AND owner_user_id = NULLIF(current_setting('app.user_id', true), '')::bigint)
        OR (scope_code = 3 AND team_id = ANY(string_to_array(NULLIF(current_setting('app.team_ids', true), ''), ',')::bigint[]))
        OR (scope_code = 2)
        OR (scope_code = 4 AND (team_id IS NULL OR team_id = ANY(string_to_array(NULLIF(current_setting('app.team_ids', true), ''), ',')::bigint[])))
        OR (scope_code = 6 AND (owner_user_id IS NULL OR owner_user_id = NULLIF(current_setting('app.user_id', true), '')::bigint))
    )
";

const SCOPED_WRITE_PREDICATE: &str = "
    tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint
    AND (
        (scope_code = 5 AND owner_user_id = NULLIF(current_setting('app.user_id', true), '')::bigint)
        OR (scope_code = 3 AND team_id = ANY(string_to_array(NULLIF(current_setting('app.team_ids', true), ''), ',')::bigint[]))
        OR (scope_code = 2 AND current_setting('app.can_admin_rules', true) = 'true')
        OR (scope_code = 4 AND (team_id IS NULL OR team_id = ANY(string_to_array(NULLIF(current_setting('app.team_ids', true), ''), ',')::bigint[])))
        OR (scope_code = 6 AND (owner_user_id IS NULL OR owner_user_id = NULLIF(current_setting('app.user_id', true), '')::bigint))
    )
";

const TENANT_PREDICATE: &str =
    "tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.get_database_backend() != sea_orm::DbBackend::Postgres {
            return Ok(());
        }
        let db = manager.get_connection();

        for table in EXPECTED_TABLES {
            db.execute_unprepared(&format!(
                "ALTER TABLE {table} ENABLE ROW LEVEL SECURITY;
                 ALTER TABLE {table} FORCE ROW LEVEL SECURITY;"
            ))
            .await?;
        }

        // `tenants` permits exact authenticated tenant selection/provisioning only.
        db.execute_unprepared(
            "CREATE POLICY tenants_select_policy ON tenants
                FOR SELECT
                USING (
                    id = NULLIF(current_setting('app.tenant_id', true), '')::bigint
                    OR public_id = NULLIF(current_setting('app.auth_tenant_public_id', true), '')::uuid
                    OR slug = NULLIF(current_setting('app.auth_tenant_slug', true), '')
                );
             CREATE POLICY tenants_insert_policy ON tenants
                FOR INSERT
                WITH CHECK (
                    public_id = NULLIF(current_setting('app.auth_tenant_public_id', true), '')::uuid
                );
             CREATE POLICY tenants_update_policy ON tenants
                FOR UPDATE
                USING (id = NULLIF(current_setting('app.tenant_id', true), '')::bigint)
                WITH CHECK (id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);
             CREATE POLICY tenants_delete_policy ON tenants
                FOR DELETE
                USING (
                    id = NULLIF(current_setting('app.tenant_id', true), '')::bigint
                    AND current_setting('app.can_admin_rules', true) = 'true'
                );",
        )
        .await?;

        for table in TENANT_ONLY_TABLES {
            db.execute_unprepared(&format!(
                "CREATE POLICY {table}_select_policy ON {table}
                    FOR SELECT
                    USING ({TENANT_PREDICATE});
                 CREATE POLICY {table}_insert_policy ON {table}
                    FOR INSERT
                    WITH CHECK ({TENANT_PREDICATE});
                 CREATE POLICY {table}_update_policy ON {table}
                    FOR UPDATE
                    USING ({TENANT_PREDICATE})
                    WITH CHECK ({TENANT_PREDICATE});
                 CREATE POLICY {table}_delete_policy ON {table}
                    FOR DELETE
                    USING ({TENANT_PREDICATE});"
            ))
            .await?;
        }

        for table in SCOPED_TABLES {
            db.execute_unprepared(&format!(
                "CREATE POLICY {table}_select_policy ON {table}
                    FOR SELECT
                    USING ({SCOPED_SELECT_PREDICATE});
                 CREATE POLICY {table}_insert_policy ON {table}
                    FOR INSERT
                    WITH CHECK ({SCOPED_WRITE_PREDICATE});
                 CREATE POLICY {table}_update_policy ON {table}
                    FOR UPDATE
                    USING ({SCOPED_WRITE_PREDICATE})
                    WITH CHECK ({SCOPED_WRITE_PREDICATE});
                 CREATE POLICY {table}_delete_policy ON {table}
                    FOR DELETE
                    USING ({SCOPED_WRITE_PREDICATE});"
            ))
            .await?;
        }

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.get_database_backend() != sea_orm::DbBackend::Postgres {
            return Ok(());
        }
        let db = manager.get_connection();

        for table in SCOPED_TABLES
            .iter()
            .chain(TENANT_ONLY_TABLES.iter())
            .chain(["tenants"].iter())
        {
            db.execute_unprepared(&format!(
                "DROP POLICY IF EXISTS {table}_select_policy ON {table};
                 DROP POLICY IF EXISTS {table}_insert_policy ON {table};
                 DROP POLICY IF EXISTS {table}_update_policy ON {table};
                 DROP POLICY IF EXISTS {table}_delete_policy ON {table};
                 ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY;
                 ALTER TABLE {table} DISABLE ROW LEVEL SECURITY;"
            ))
            .await?;
        }

        Ok(())
    }
}
