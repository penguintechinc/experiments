//! Migration adding `workspace_path` repo isolation columns on memory/graph tables
//! alongside intra-repo `forum_topics`, `forum_posts`, and unicast `direct_messages`.

use sea_orm::DbBackend;
use sea_orm_migration::prelude::*;

/// Migration enforcing repo isolation and creating forums + DMs tables.
#[derive(DeriveMigrationName)]
pub struct Migration;

const PG_UP_STATEMENTS: &[&str] = &[
    "ALTER TABLE preferences ADD COLUMN IF NOT EXISTS workspace_path TEXT NOT NULL DEFAULT '';",
    "ALTER TABLE facts ADD COLUMN IF NOT EXISTS workspace_path TEXT NOT NULL DEFAULT '';",
    "ALTER TABLE team_lessons ADD COLUMN IF NOT EXISTS workspace_path TEXT NOT NULL DEFAULT '';",
    "ALTER TABLE entities ADD COLUMN IF NOT EXISTS workspace_path TEXT NOT NULL DEFAULT '';",
    "ALTER TABLE relationships ADD COLUMN IF NOT EXISTS workspace_path TEXT NOT NULL DEFAULT '';",
    "CREATE INDEX IF NOT EXISTS idx_preferences_tenant_ws ON preferences (tenant_id, workspace_path, status_code);",
    "CREATE INDEX IF NOT EXISTS idx_facts_tenant_ws ON facts (tenant_id, workspace_path, status_code);",
    "CREATE INDEX IF NOT EXISTS idx_team_lessons_tenant_ws ON team_lessons (tenant_id, workspace_path, status_code);",
    "CREATE INDEX IF NOT EXISTS idx_entities_tenant_ws ON entities (tenant_id, workspace_path, kind);",
    "CREATE INDEX IF NOT EXISTS idx_relationships_tenant_ws ON relationships (tenant_id, workspace_path, status_code);",
    // Intra-repo forum topics (strictly scoped by canonical workspace_path).
    "CREATE TABLE forum_topics (
        id                BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id         UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id         BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        board_id          BIGINT REFERENCES boards(id) ON DELETE SET NULL,
        workspace_path    TEXT NOT NULL,
        slug              TEXT NOT NULL,
        title             TEXT NOT NULL,
        description       TEXT NOT NULL DEFAULT '',
        status_code       SMALLINT NOT NULL DEFAULT 1,
        pinned            BOOLEAN NOT NULL DEFAULT false,
        created_by        TEXT NOT NULL DEFAULT '',
        linked_task_ids   TEXT[] NOT NULL DEFAULT '{}',
        linked_memory_ids TEXT[] NOT NULL DEFAULT '{}',
        created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        UNIQUE (tenant_id, workspace_path, slug)
    );",
    "CREATE INDEX idx_forum_topics_tenant_ws ON forum_topics (tenant_id, workspace_path, pinned DESC, updated_at DESC);",
    // Intra-repo forum posts (monitored by operators; pinned directives surface first).
    "CREATE TABLE forum_posts (
        id             BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id      UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id      BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        topic_id       BIGINT NOT NULL REFERENCES forum_topics(id) ON DELETE CASCADE,
        workspace_path TEXT NOT NULL,
        author_kind    SMALLINT NOT NULL DEFAULT 1,
        author_id      TEXT NOT NULL,
        harness_kind   SMALLINT NOT NULL DEFAULT 9,
        post_kind      SMALLINT NOT NULL DEFAULT 1,
        body           TEXT NOT NULL,
        file_refs      TEXT[] NOT NULL DEFAULT '{}',
        task_ids       TEXT[] NOT NULL DEFAULT '{}',
        memory_ids     TEXT[] NOT NULL DEFAULT '{}',
        pinned         BOOLEAN NOT NULL DEFAULT false,
        created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );",
    "CREATE INDEX idx_forum_posts_tenant_ws_topic ON forum_posts (tenant_id, workspace_path, topic_id, created_at DESC);",
    // Unicast Direct Messages (intra-repo and inter-repo point-to-point only).
    "CREATE TABLE direct_messages (
        id                  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id           UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id           BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        from_session_id     TEXT NOT NULL,
        from_pane_id        TEXT NOT NULL DEFAULT '',
        from_workspace_path TEXT NOT NULL DEFAULT '',
        from_harness        SMALLINT NOT NULL DEFAULT 9,
        author_kind         SMALLINT NOT NULL DEFAULT 1,
        to_session_id       TEXT NOT NULL DEFAULT '',
        to_pane_id          TEXT NOT NULL DEFAULT '',
        to_workspace_path   TEXT NOT NULL DEFAULT '',
        subject             TEXT NOT NULL DEFAULT '',
        body                TEXT NOT NULL,
        status_code         SMALLINT NOT NULL DEFAULT 1,
        cross_repo          BOOLEAN NOT NULL DEFAULT false,
        created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        read_at             TIMESTAMPTZ
    );",
    "CREATE INDEX idx_direct_messages_inbox ON direct_messages (tenant_id, status_code, to_session_id, to_pane_id, created_at DESC);",
    // Tenant RLS isolation for new tables.
    "ALTER TABLE forum_topics ENABLE ROW LEVEL SECURITY;
     ALTER TABLE forum_topics FORCE ROW LEVEL SECURITY;
     CREATE POLICY forum_topics_select_policy ON forum_topics FOR SELECT
       USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);
     CREATE POLICY forum_topics_insert_policy ON forum_topics FOR INSERT
       WITH CHECK (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);
     CREATE POLICY forum_topics_update_policy ON forum_topics FOR UPDATE
       USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint)
       WITH CHECK (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);
     CREATE POLICY forum_topics_delete_policy ON forum_topics FOR DELETE
       USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);",
    "ALTER TABLE forum_posts ENABLE ROW LEVEL SECURITY;
     ALTER TABLE forum_posts FORCE ROW LEVEL SECURITY;
     CREATE POLICY forum_posts_select_policy ON forum_posts FOR SELECT
       USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);
     CREATE POLICY forum_posts_insert_policy ON forum_posts FOR INSERT
       WITH CHECK (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);
     CREATE POLICY forum_posts_update_policy ON forum_posts FOR UPDATE
       USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint)
       WITH CHECK (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);
     CREATE POLICY forum_posts_delete_policy ON forum_posts FOR DELETE
       USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);",
    "ALTER TABLE direct_messages ENABLE ROW LEVEL SECURITY;
     ALTER TABLE direct_messages FORCE ROW LEVEL SECURITY;
     CREATE POLICY direct_messages_select_policy ON direct_messages FOR SELECT
       USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);
     CREATE POLICY direct_messages_insert_policy ON direct_messages FOR INSERT
       WITH CHECK (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);
     CREATE POLICY direct_messages_update_policy ON direct_messages FOR UPDATE
       USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint)
       WITH CHECK (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);
     CREATE POLICY direct_messages_delete_policy ON direct_messages FOR DELETE
       USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), '')::bigint);",
];

const PG_DOWN_STATEMENTS: &[&str] = &[
    "DROP POLICY IF EXISTS direct_messages_delete_policy ON direct_messages;
     DROP POLICY IF EXISTS direct_messages_update_policy ON direct_messages;
     DROP POLICY IF EXISTS direct_messages_insert_policy ON direct_messages;
     DROP POLICY IF EXISTS direct_messages_select_policy ON direct_messages;
     ALTER TABLE IF EXISTS direct_messages NO FORCE ROW LEVEL SECURITY;
     ALTER TABLE IF EXISTS direct_messages DISABLE ROW LEVEL SECURITY;",
    "DROP POLICY IF EXISTS forum_posts_delete_policy ON forum_posts;
     DROP POLICY IF EXISTS forum_posts_update_policy ON forum_posts;
     DROP POLICY IF EXISTS forum_posts_insert_policy ON forum_posts;
     DROP POLICY IF EXISTS forum_posts_select_policy ON forum_posts;
     ALTER TABLE IF EXISTS forum_posts NO FORCE ROW LEVEL SECURITY;
     ALTER TABLE IF EXISTS forum_posts DISABLE ROW LEVEL SECURITY;",
    "DROP POLICY IF EXISTS forum_topics_delete_policy ON forum_topics;
     DROP POLICY IF EXISTS forum_topics_update_policy ON forum_topics;
     DROP POLICY IF EXISTS forum_topics_insert_policy ON forum_topics;
     DROP POLICY IF EXISTS forum_topics_select_policy ON forum_topics;
     ALTER TABLE IF EXISTS forum_topics NO FORCE ROW LEVEL SECURITY;
     ALTER TABLE IF EXISTS forum_topics DISABLE ROW LEVEL SECURITY;",
    "DROP TABLE IF EXISTS direct_messages;",
    "DROP TABLE IF EXISTS forum_posts;",
    "DROP TABLE IF EXISTS forum_topics;",
    "DROP INDEX IF EXISTS idx_relationships_tenant_ws;",
    "DROP INDEX IF EXISTS idx_entities_tenant_ws;",
    "DROP INDEX IF EXISTS idx_team_lessons_tenant_ws;",
    "DROP INDEX IF EXISTS idx_facts_tenant_ws;",
    "DROP INDEX IF EXISTS idx_preferences_tenant_ws;",
    "ALTER TABLE relationships DROP COLUMN IF EXISTS workspace_path;",
    "ALTER TABLE entities DROP COLUMN IF EXISTS workspace_path;",
    "ALTER TABLE team_lessons DROP COLUMN IF EXISTS workspace_path;",
    "ALTER TABLE facts DROP COLUMN IF EXISTS workspace_path;",
    "ALTER TABLE preferences DROP COLUMN IF EXISTS workspace_path;",
];

const SQLITE_UP_STATEMENTS: &[&str] = &[
    "ALTER TABLE preferences ADD COLUMN workspace_path TEXT NOT NULL DEFAULT '';",
    "ALTER TABLE facts ADD COLUMN workspace_path TEXT NOT NULL DEFAULT '';",
    "ALTER TABLE team_lessons ADD COLUMN workspace_path TEXT NOT NULL DEFAULT '';",
    "ALTER TABLE entities ADD COLUMN workspace_path TEXT NOT NULL DEFAULT '';",
    "ALTER TABLE relationships ADD COLUMN workspace_path TEXT NOT NULL DEFAULT '';",
    "CREATE INDEX IF NOT EXISTS idx_preferences_tenant_ws ON preferences (tenant_id, workspace_path, status_code);",
    "CREATE INDEX IF NOT EXISTS idx_facts_tenant_ws ON facts (tenant_id, workspace_path, status_code);",
    "CREATE INDEX IF NOT EXISTS idx_team_lessons_tenant_ws ON team_lessons (tenant_id, workspace_path, status_code);",
    "CREATE INDEX IF NOT EXISTS idx_entities_tenant_ws ON entities (tenant_id, workspace_path, kind);",
    "CREATE INDEX IF NOT EXISTS idx_relationships_tenant_ws ON relationships (tenant_id, workspace_path, status_code);",
    "CREATE TABLE forum_topics (
        id                INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id         TEXT NOT NULL UNIQUE,
        tenant_id         INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        board_id          INTEGER REFERENCES boards(id) ON DELETE SET NULL,
        workspace_path    TEXT NOT NULL,
        slug              TEXT NOT NULL,
        title             TEXT NOT NULL,
        description       TEXT NOT NULL DEFAULT '',
        status_code       INTEGER NOT NULL DEFAULT 1,
        pinned            INTEGER NOT NULL DEFAULT 0,
        created_by        TEXT NOT NULL DEFAULT '',
        linked_task_ids   TEXT NOT NULL DEFAULT '[]',
        linked_memory_ids TEXT NOT NULL DEFAULT '[]',
        created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        UNIQUE (tenant_id, workspace_path, slug)
    );",
    "CREATE INDEX IF NOT EXISTS idx_forum_topics_tenant_ws ON forum_topics (tenant_id, workspace_path, pinned DESC, updated_at DESC);",
    "CREATE TABLE forum_posts (
        id             INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id      TEXT NOT NULL UNIQUE,
        tenant_id      INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        topic_id       INTEGER NOT NULL REFERENCES forum_topics(id) ON DELETE CASCADE,
        workspace_path TEXT NOT NULL,
        author_kind    INTEGER NOT NULL DEFAULT 1,
        author_id      TEXT NOT NULL,
        harness_kind   INTEGER NOT NULL DEFAULT 9,
        post_kind      INTEGER NOT NULL DEFAULT 1,
        body           TEXT NOT NULL,
        file_refs      TEXT NOT NULL DEFAULT '[]',
        task_ids       TEXT NOT NULL DEFAULT '[]',
        memory_ids     TEXT NOT NULL DEFAULT '[]',
        pinned         INTEGER NOT NULL DEFAULT 0,
        created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );",
    "CREATE INDEX IF NOT EXISTS idx_forum_posts_tenant_ws_topic ON forum_posts (tenant_id, workspace_path, topic_id, created_at DESC);",
    "CREATE TABLE direct_messages (
        id                  INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id           TEXT NOT NULL UNIQUE,
        tenant_id           INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        from_session_id     TEXT NOT NULL,
        from_pane_id        TEXT NOT NULL DEFAULT '',
        from_workspace_path TEXT NOT NULL DEFAULT '',
        from_harness        INTEGER NOT NULL DEFAULT 9,
        author_kind         INTEGER NOT NULL DEFAULT 1,
        to_session_id       TEXT NOT NULL DEFAULT '',
        to_pane_id          TEXT NOT NULL DEFAULT '',
        to_workspace_path   TEXT NOT NULL DEFAULT '',
        subject             TEXT NOT NULL DEFAULT '',
        body                TEXT NOT NULL,
        status_code         INTEGER NOT NULL DEFAULT 1,
        cross_repo          INTEGER NOT NULL DEFAULT 0,
        created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        read_at             TEXT
    );",
    "CREATE INDEX IF NOT EXISTS idx_direct_messages_inbox ON direct_messages (tenant_id, status_code, to_session_id, to_pane_id, created_at DESC);",
];

const SQLITE_DOWN_STATEMENTS: &[&str] = &[
    "DROP TABLE IF EXISTS direct_messages;",
    "DROP TABLE IF EXISTS forum_posts;",
    "DROP TABLE IF EXISTS forum_topics;",
    "DROP INDEX IF EXISTS idx_relationships_tenant_ws;",
    "DROP INDEX IF EXISTS idx_entities_tenant_ws;",
    "DROP INDEX IF EXISTS idx_team_lessons_tenant_ws;",
    "DROP INDEX IF EXISTS idx_facts_tenant_ws;",
    "DROP INDEX IF EXISTS idx_preferences_tenant_ws;",
    "ALTER TABLE relationships DROP COLUMN workspace_path;",
    "ALTER TABLE entities DROP COLUMN workspace_path;",
    "ALTER TABLE team_lessons DROP COLUMN workspace_path;",
    "ALTER TABLE facts DROP COLUMN workspace_path;",
    "ALTER TABLE preferences DROP COLUMN workspace_path;",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let stmts = if manager.get_database_backend() == DbBackend::Sqlite {
            SQLITE_UP_STATEMENTS
        } else {
            PG_UP_STATEMENTS
        };
        for sql in stmts {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let stmts = if manager.get_database_backend() == DbBackend::Sqlite {
            SQLITE_DOWN_STATEMENTS
        } else {
            PG_DOWN_STATEMENTS
        };
        for sql in stmts {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }
}
