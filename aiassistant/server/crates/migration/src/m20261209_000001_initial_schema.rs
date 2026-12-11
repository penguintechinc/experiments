//! Initial PostgreSQL 17 + `pgvector` schema migration creating all 16 core
//! tables, generated `tsvector` columns, HNSW cosine indexes, and GIN indexes.

use sea_orm_migration::prelude::*;

/// Migration creating the initial 16-table schema and search indexes.
#[derive(DeriveMigrationName)]
pub struct Migration;

const UP_STATEMENTS: &[&str] = &[
    "CREATE EXTENSION IF NOT EXISTS vector;",
    "CREATE EXTENSION IF NOT EXISTS pgcrypto;",
    // 1. tenants
    "CREATE TABLE tenants (
        id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id  UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        slug       TEXT NOT NULL UNIQUE,
        status     SMALLINT NOT NULL DEFAULT 1,
        created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );",
    // 2. teams
    "CREATE TABLE teams (
        id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id  UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id  BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        name       TEXT NOT NULL,
        status     SMALLINT NOT NULL DEFAULT 1,
        created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );",
    "CREATE INDEX idx_teams_tenant_name ON teams (tenant_id, name);",
    // 3. users (sole PII table)
    "CREATE TABLE users (
        id           BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id    UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id    BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        external_sub TEXT NOT NULL,
        email        TEXT,
        display_name TEXT NOT NULL DEFAULT '',
        created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        UNIQUE (tenant_id, external_sub)
    );",
    "CREATE INDEX idx_users_tenant_public_id ON users (tenant_id, public_id);",
    // 4. packages (created before preferences/facts/team_lessons for FK references)
    "CREATE TABLE packages (
        id                    BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id             UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id             BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id               BIGINT REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id         BIGINT REFERENCES users(id) ON DELETE SET NULL,
        workspace_path        TEXT NOT NULL DEFAULT '',
        slug                  TEXT NOT NULL,
        name                  TEXT NOT NULL,
        version               TEXT NOT NULL DEFAULT '0.1.0',
        summary               TEXT NOT NULL DEFAULT '',
        instructions_markdown TEXT NOT NULL DEFAULT '',
        scope_code            SMALLINT NOT NULL DEFAULT 3,
        domain_code           SMALLINT NOT NULL DEFAULT 1,
        package_status        SMALLINT NOT NULL DEFAULT 1,
        trigger_globs         TEXT[] NOT NULL DEFAULT '{}',
        source_memory_ids     TEXT[] NOT NULL DEFAULT '{}',
        rule_ids              TEXT[] NOT NULL DEFAULT '{}',
        created_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        updated_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        UNIQUE (tenant_id, workspace_path, slug, version)
    );",
    "CREATE INDEX idx_packages_tenant_status ON packages (tenant_id, package_status, scope_code);",
    // 5. preferences
    "CREATE TABLE preferences (
        id                   BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id            UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id            BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id              BIGINT REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id        BIGINT REFERENCES users(id) ON DELETE SET NULL,
        scope_code           SMALLINT NOT NULL,
        domain_code          SMALLINT NOT NULL DEFAULT 1,
        status_code          SMALLINT NOT NULL DEFAULT 1,
        key                  TEXT NOT NULL,
        title                TEXT NOT NULL,
        content              TEXT NOT NULL,
        tsv                  tsvector GENERATED ALWAYS AS (
                                 setweight(to_tsvector('english', coalesce(key, '')), 'A')
                                 || setweight(to_tsvector('english', coalesce(title, '')), 'A')
                                 || setweight(to_tsvector('english', coalesce(content, '')), 'B')
                             ) STORED,
        embedding            vector(768),
        recall_count         INT NOT NULL DEFAULT 0,
        session_count        INT NOT NULL DEFAULT 0,
        graduated_package_id BIGINT REFERENCES packages(id) ON DELETE SET NULL,
        superseded_by_id     BIGINT REFERENCES preferences(id) ON DELETE SET NULL,
        content_hash         TEXT NOT NULL,
        metadata             JSONB NOT NULL DEFAULT '{}'::jsonb,
        created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        updated_at           TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );",
    "CREATE INDEX idx_preferences_tenant_scope_status ON preferences (tenant_id, status_code, scope_code, domain_code);",
    "CREATE INDEX idx_preferences_tenant_key ON preferences (tenant_id, key);",
    "CREATE INDEX idx_preferences_tenant_hash ON preferences (tenant_id, content_hash);",
    "CREATE INDEX idx_preferences_tsv_gin ON preferences USING gin (tsv);",
    "CREATE INDEX idx_preferences_embedding_hnsw ON preferences USING hnsw (embedding vector_cosine_ops);",
    // 6. facts
    "CREATE TABLE facts (
        id                   BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id            UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id            BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id              BIGINT REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id        BIGINT REFERENCES users(id) ON DELETE SET NULL,
        scope_code           SMALLINT NOT NULL,
        domain_code          SMALLINT NOT NULL DEFAULT 1,
        status_code          SMALLINT NOT NULL DEFAULT 1,
        source_harness       SMALLINT NOT NULL DEFAULT 9,
        key                  TEXT NOT NULL DEFAULT '',
        title                TEXT NOT NULL,
        content              TEXT NOT NULL,
        tags                 TEXT[] NOT NULL DEFAULT '{}',
        file_refs            TEXT[] NOT NULL DEFAULT '{}',
        tsv                  tsvector GENERATED ALWAYS AS (
                                 setweight(to_tsvector('english', coalesce(key, '')), 'A')
                                 || setweight(to_tsvector('english', coalesce(title, '')), 'A')
                                 || setweight(to_tsvector('english', coalesce(content, '')), 'B')
                             ) STORED,
        embedding            vector(768),
        recall_count         INT NOT NULL DEFAULT 0,
        session_count        INT NOT NULL DEFAULT 0,
        graduated_package_id BIGINT REFERENCES packages(id) ON DELETE SET NULL,
        superseded_by_id     BIGINT REFERENCES facts(id) ON DELETE SET NULL,
        content_hash         TEXT NOT NULL,
        metadata             JSONB NOT NULL DEFAULT '{}'::jsonb,
        created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        updated_at           TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );",
    "CREATE INDEX idx_facts_tenant_scope_status ON facts (tenant_id, status_code, scope_code, domain_code);",
    "CREATE INDEX idx_facts_tenant_hash ON facts (tenant_id, content_hash);",
    "CREATE INDEX idx_facts_tags_gin ON facts USING gin (tags);",
    "CREATE INDEX idx_facts_tsv_gin ON facts USING gin (tsv);",
    "CREATE INDEX idx_facts_embedding_hnsw ON facts USING hnsw (embedding vector_cosine_ops);",
    // 7. entities
    "CREATE TABLE entities (
        id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id     UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id     BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id       BIGINT REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id BIGINT REFERENCES users(id) ON DELETE SET NULL,
        scope_code    SMALLINT NOT NULL,
        kind          TEXT NOT NULL,
        name          TEXT NOT NULL,
        summary       TEXT NOT NULL DEFAULT '',
        embedding     vector(768),
        created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );",
    "CREATE INDEX idx_entities_tenant_kind_name ON entities (tenant_id, scope_code, kind, name);",
    "CREATE INDEX idx_entities_embedding_hnsw ON entities USING hnsw (embedding vector_cosine_ops);",
    // 8. relationships
    "CREATE TABLE relationships (
        id             BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id      UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id      BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id        BIGINT REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id  BIGINT REFERENCES users(id) ON DELETE SET NULL,
        scope_code     SMALLINT NOT NULL,
        from_entity_id BIGINT NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
        to_entity_id   BIGINT NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
        relation       TEXT NOT NULL,
        weight         REAL NOT NULL DEFAULT 1.0,
        status_code    SMALLINT NOT NULL DEFAULT 1,
        created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );",
    "CREATE INDEX idx_relationships_from ON relationships (tenant_id, from_entity_id, status_code);",
    "CREATE INDEX idx_relationships_to ON relationships (tenant_id, to_entity_id, status_code);",
    // 9. team_lessons
    "CREATE TABLE team_lessons (
        id                   BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id            UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id            BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id              BIGINT REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id        BIGINT REFERENCES users(id) ON DELETE SET NULL,
        scope_code           SMALLINT NOT NULL DEFAULT 3,
        domain_code          SMALLINT NOT NULL DEFAULT 1,
        lesson_kind          SMALLINT NOT NULL,
        title                TEXT NOT NULL,
        content              TEXT NOT NULL,
        tags                 TEXT[] NOT NULL DEFAULT '{}',
        file_refs            TEXT[] NOT NULL DEFAULT '{}',
        tsv                  tsvector GENERATED ALWAYS AS (
                                 setweight(to_tsvector('english', coalesce(title, '')), 'A')
                                 || setweight(to_tsvector('english', coalesce(content, '')), 'B')
                             ) STORED,
        embedding            vector(768),
        recall_count         INT NOT NULL DEFAULT 0,
        session_count        INT NOT NULL DEFAULT 0,
        graduated_package_id BIGINT REFERENCES packages(id) ON DELETE SET NULL,
        superseded_by_id     BIGINT REFERENCES team_lessons(id) ON DELETE SET NULL,
        content_hash         TEXT NOT NULL DEFAULT '',
        status_code          SMALLINT NOT NULL DEFAULT 1,
        created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        updated_at           TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );",
    "CREATE INDEX idx_team_lessons_tenant_status ON team_lessons (tenant_id, status_code, scope_code, lesson_kind);",
    "CREATE INDEX idx_team_lessons_tsv_gin ON team_lessons USING gin (tsv);",
    "CREATE INDEX idx_team_lessons_embedding_hnsw ON team_lessons USING hnsw (embedding vector_cosine_ops);",
    // 10. arch_rules
    "CREATE TABLE arch_rules (
        id               BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id        UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id        BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id          BIGINT REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id    BIGINT REFERENCES users(id) ON DELETE SET NULL,
        workspace_id     TEXT NOT NULL DEFAULT '',
        scope_code       SMALLINT NOT NULL DEFAULT 2,
        domain_code      SMALLINT NOT NULL DEFAULT 3,
        severity_code    SMALLINT NOT NULL DEFAULT 4,
        status_code      SMALLINT NOT NULL DEFAULT 1,
        code             TEXT NOT NULL,
        title            TEXT NOT NULL,
        description      TEXT NOT NULL,
        pattern_glob     TEXT NOT NULL,
        match_expression TEXT NOT NULL,
        blocking         BOOLEAN NOT NULL DEFAULT false,
        tags             TEXT[] NOT NULL DEFAULT '{}',
        tsv              tsvector GENERATED ALWAYS AS (
                             setweight(to_tsvector('english', coalesce(code, '')), 'A')
                             || setweight(to_tsvector('english', coalesce(title, '')), 'A')
                             || setweight(to_tsvector('english', coalesce(description, '')), 'B')
                         ) STORED,
        embedding        vector(768),
        created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        updated_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        UNIQUE (tenant_id, workspace_id, code)
    );",
    "CREATE INDEX idx_arch_rules_tenant_status ON arch_rules (tenant_id, status_code, scope_code, domain_code);",
    "CREATE INDEX idx_arch_rules_tsv_gin ON arch_rules USING gin (tsv);",
    "CREATE INDEX idx_arch_rules_embedding_hnsw ON arch_rules USING hnsw (embedding vector_cosine_ops);",
    // 11. doc_watches
    "CREATE TABLE doc_watches (
        id                 BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id          UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id          BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        workspace_path     TEXT NOT NULL DEFAULT '',
        title              TEXT NOT NULL,
        doc_path           TEXT NOT NULL,
        watched_code_globs TEXT[] NOT NULL DEFAULT '{}',
        expected_section   TEXT NOT NULL DEFAULT '',
        severity_code      SMALLINT NOT NULL DEFAULT 3,
        status_code        SMALLINT NOT NULL DEFAULT 1,
        dirty_touches      INT NOT NULL DEFAULT 0,
        last_doc_hash      TEXT NOT NULL DEFAULT '',
        last_code_hash     TEXT NOT NULL DEFAULT '',
        last_verified_at   TIMESTAMPTZ,
        updated_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        UNIQUE (tenant_id, workspace_path, doc_path)
    );",
    "CREATE INDEX idx_doc_watches_tenant_status ON doc_watches (tenant_id, status_code, workspace_path);",
    // 12. boards
    "CREATE TABLE boards (
        id                BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id         UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id         BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        workspace_path    TEXT NOT NULL DEFAULT '',
        name              TEXT NOT NULL,
        repo              TEXT,
        gh_org            TEXT,
        gh_project_number BIGINT,
        created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );",
    "CREATE INDEX idx_boards_tenant_workspace ON boards (tenant_id, workspace_path);",
    // 13. tasks
    "CREATE TABLE tasks (
        id              BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id       UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id       BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        board_id        BIGINT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
        title           TEXT NOT NULL,
        description     TEXT NOT NULL DEFAULT '',
        plan            TEXT NOT NULL DEFAULT '',
        status_code     SMALLINT NOT NULL DEFAULT 2,
        priority_code   SMALLINT NOT NULL DEFAULT 2,
        domain_code     SMALLINT NOT NULL DEFAULT 2,
        assigned_to     TEXT NOT NULL DEFAULT 'unassigned',
        branch          TEXT,
        touched_paths   TEXT[] NOT NULL DEFAULT '{}',
        gh_item_id      TEXT,
        gh_issue_number BIGINT,
        created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );",
    "CREATE INDEX idx_tasks_tenant_board_status ON tasks (tenant_id, board_id, status_code);",
    "CREATE INDEX idx_tasks_tenant_board_gh_item ON tasks (tenant_id, board_id, gh_item_id);",
    "CREATE INDEX idx_tasks_touched_paths_gin ON tasks USING gin (touched_paths);",
    // 14. task_notes
    "CREATE TABLE task_notes (
        id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id  UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id  BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        task_id    BIGINT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
        author     TEXT NOT NULL,
        kind_code  SMALLINT NOT NULL DEFAULT 4,
        content    TEXT NOT NULL,
        created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );",
    "CREATE INDEX idx_task_notes_tenant_task ON task_notes (tenant_id, task_id, created_at);",
    // 15. handoffs
    "CREATE TABLE handoffs (
        id              BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id       UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id       BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id         BIGINT REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id   BIGINT REFERENCES users(id) ON DELETE SET NULL,
        scope_code      SMALLINT NOT NULL DEFAULT 3,
        workspace_path  TEXT NOT NULL DEFAULT '',
        from_session_id TEXT NOT NULL,
        to_session_id   TEXT NOT NULL DEFAULT '',
        from_pane_id    TEXT NOT NULL DEFAULT '',
        to_pane_id      TEXT NOT NULL DEFAULT '',
        from_harness    SMALLINT NOT NULL DEFAULT 9,
        to_harness      SMALLINT NOT NULL DEFAULT 9,
        status_code     SMALLINT NOT NULL DEFAULT 1,
        title           TEXT NOT NULL,
        summary         TEXT NOT NULL,
        open_files      TEXT[] NOT NULL DEFAULT '{}',
        next_steps      TEXT[] NOT NULL DEFAULT '{}',
        blocker_notes   TEXT[] NOT NULL DEFAULT '{}',
        task_ids        TEXT[] NOT NULL DEFAULT '{}',
        memory_ids      TEXT[] NOT NULL DEFAULT '{}',
        created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        expires_at      TIMESTAMPTZ
    );",
    "CREATE INDEX idx_handoffs_tenant_status ON handoffs (tenant_id, status_code, workspace_path, expires_at);",
    // 16. rule_proposals
    "CREATE TABLE rule_proposals (
        id                        BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        public_id                 UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
        tenant_id                 BIGINT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id                   BIGINT REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id             BIGINT REFERENCES users(id) ON DELETE SET NULL,
        scope_code                SMALLINT NOT NULL DEFAULT 3,
        workspace_path            TEXT NOT NULL DEFAULT '',
        title                     TEXT NOT NULL,
        rationale                 TEXT NOT NULL,
        proposed_rule_code        TEXT NOT NULL,
        proposed_pattern_glob     TEXT NOT NULL,
        proposed_match_expression TEXT NOT NULL,
        lesson_kind               SMALLINT NOT NULL DEFAULT 3,
        severity_code             SMALLINT NOT NULL DEFAULT 3,
        proposal_status           SMALLINT NOT NULL DEFAULT 1,
        source_memory_ids         TEXT[] NOT NULL DEFAULT '{}',
        confidence                REAL NOT NULL DEFAULT 0.0,
        created_at                TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );",
    "CREATE INDEX idx_rule_proposals_tenant_status ON rule_proposals (tenant_id, proposal_status, workspace_path);",
];

const DOWN_STATEMENTS: &[&str] = &[
    "DROP TABLE IF EXISTS rule_proposals;",
    "DROP TABLE IF EXISTS handoffs;",
    "DROP TABLE IF EXISTS task_notes;",
    "DROP TABLE IF EXISTS tasks;",
    "DROP TABLE IF EXISTS boards;",
    "DROP TABLE IF EXISTS doc_watches;",
    "DROP TABLE IF EXISTS arch_rules;",
    "DROP TABLE IF EXISTS team_lessons;",
    "DROP TABLE IF EXISTS relationships;",
    "DROP TABLE IF EXISTS entities;",
    "DROP TABLE IF EXISTS facts;",
    "DROP TABLE IF EXISTS preferences;",
    "DROP TABLE IF EXISTS packages;",
    "DROP TABLE IF EXISTS users;",
    "DROP TABLE IF EXISTS teams;",
    "DROP TABLE IF EXISTS tenants;",
];

const SQLITE_UP_STATEMENTS: &[&str] = &[
    "PRAGMA foreign_keys = ON;",
    // 1. tenants
    "CREATE TABLE tenants (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id  TEXT NOT NULL UNIQUE,
        slug       TEXT NOT NULL UNIQUE,
        status     INTEGER NOT NULL DEFAULT 1,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );",
    // 2. teams
    "CREATE TABLE teams (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id  TEXT NOT NULL UNIQUE,
        tenant_id  INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        name       TEXT NOT NULL,
        status     INTEGER NOT NULL DEFAULT 1,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );",
    "CREATE INDEX idx_teams_tenant_name ON teams (tenant_id, name);",
    // 3. users (sole PII table)
    "CREATE TABLE users (
        id           INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id    TEXT NOT NULL UNIQUE,
        tenant_id    INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        external_sub TEXT NOT NULL,
        email        TEXT,
        display_name TEXT NOT NULL DEFAULT '',
        created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        UNIQUE (tenant_id, external_sub)
    );",
    "CREATE INDEX idx_users_tenant_public_id ON users (tenant_id, public_id);",
    // 4. packages
    "CREATE TABLE packages (
        id                    INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id             TEXT NOT NULL UNIQUE,
        tenant_id             INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id               INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id         INTEGER REFERENCES users(id) ON DELETE SET NULL,
        workspace_path        TEXT NOT NULL DEFAULT '',
        slug                  TEXT NOT NULL,
        name                  TEXT NOT NULL,
        version               TEXT NOT NULL DEFAULT '0.1.0',
        summary               TEXT NOT NULL DEFAULT '',
        instructions_markdown TEXT NOT NULL DEFAULT '',
        scope_code            INTEGER NOT NULL DEFAULT 3,
        domain_code           INTEGER NOT NULL DEFAULT 1,
        package_status        INTEGER NOT NULL DEFAULT 1,
        trigger_globs         TEXT NOT NULL DEFAULT '[]',
        source_memory_ids     TEXT NOT NULL DEFAULT '[]',
        rule_ids              TEXT NOT NULL DEFAULT '[]',
        created_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        UNIQUE (tenant_id, workspace_path, slug, version)
    );",
    "CREATE INDEX idx_packages_tenant_status ON packages (tenant_id, package_status, scope_code);",
    // 5. preferences
    "CREATE TABLE preferences (
        id                   INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id            TEXT NOT NULL UNIQUE,
        tenant_id            INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id              INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id        INTEGER REFERENCES users(id) ON DELETE SET NULL,
        scope_code           INTEGER NOT NULL,
        domain_code          INTEGER NOT NULL DEFAULT 1,
        status_code          INTEGER NOT NULL DEFAULT 1,
        key                  TEXT NOT NULL,
        title                TEXT NOT NULL,
        content              TEXT NOT NULL,
        embedding            BLOB,
        recall_count         INTEGER NOT NULL DEFAULT 0,
        session_count        INTEGER NOT NULL DEFAULT 0,
        graduated_package_id INTEGER REFERENCES packages(id) ON DELETE SET NULL,
        superseded_by_id     INTEGER REFERENCES preferences(id) ON DELETE SET NULL,
        content_hash         TEXT NOT NULL,
        metadata             TEXT NOT NULL DEFAULT '{}',
        created_at           TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at           TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );",
    "CREATE INDEX idx_preferences_tenant_scope_status ON preferences (tenant_id, status_code, scope_code, domain_code);",
    "CREATE INDEX idx_preferences_tenant_key ON preferences (tenant_id, key);",
    "CREATE INDEX idx_preferences_tenant_hash ON preferences (tenant_id, content_hash);",
    "CREATE VIRTUAL TABLE preferences_fts USING fts5(key, title, content, content='preferences', content_rowid='id');",
    "CREATE TRIGGER preferences_ai AFTER INSERT ON preferences BEGIN
        INSERT INTO preferences_fts(rowid, key, title, content) VALUES (new.id, new.key, new.title, new.content);
    END;",
    "CREATE TRIGGER preferences_ad AFTER DELETE ON preferences BEGIN
        INSERT INTO preferences_fts(preferences_fts, rowid, key, title, content) VALUES ('delete', old.id, old.key, old.title, old.content);
    END;",
    "CREATE TRIGGER preferences_au AFTER UPDATE ON preferences BEGIN
        INSERT INTO preferences_fts(preferences_fts, rowid, key, title, content) VALUES ('delete', old.id, old.key, old.title, old.content);
        INSERT INTO preferences_fts(rowid, key, title, content) VALUES (new.id, new.key, new.title, new.content);
    END;",
    // 6. facts
    "CREATE TABLE facts (
        id                   INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id            TEXT NOT NULL UNIQUE,
        tenant_id            INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id              INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id        INTEGER REFERENCES users(id) ON DELETE SET NULL,
        scope_code           INTEGER NOT NULL,
        domain_code          INTEGER NOT NULL DEFAULT 1,
        status_code          INTEGER NOT NULL DEFAULT 1,
        source_harness       INTEGER NOT NULL DEFAULT 9,
        key                  TEXT NOT NULL DEFAULT '',
        title                TEXT NOT NULL,
        content              TEXT NOT NULL,
        tags                 TEXT NOT NULL DEFAULT '[]',
        file_refs            TEXT NOT NULL DEFAULT '[]',
        embedding            BLOB,
        recall_count         INTEGER NOT NULL DEFAULT 0,
        session_count        INTEGER NOT NULL DEFAULT 0,
        graduated_package_id INTEGER REFERENCES packages(id) ON DELETE SET NULL,
        superseded_by_id     INTEGER REFERENCES facts(id) ON DELETE SET NULL,
        content_hash         TEXT NOT NULL,
        metadata             TEXT NOT NULL DEFAULT '{}',
        created_at           TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at           TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );",
    "CREATE INDEX idx_facts_tenant_scope_status ON facts (tenant_id, status_code, scope_code, domain_code);",
    "CREATE INDEX idx_facts_tenant_hash ON facts (tenant_id, content_hash);",
    "CREATE VIRTUAL TABLE facts_fts USING fts5(key, title, content, content='facts', content_rowid='id');",
    "CREATE TRIGGER facts_ai AFTER INSERT ON facts BEGIN
        INSERT INTO facts_fts(rowid, key, title, content) VALUES (new.id, new.key, new.title, new.content);
    END;",
    "CREATE TRIGGER facts_ad AFTER DELETE ON facts BEGIN
        INSERT INTO facts_fts(facts_fts, rowid, key, title, content) VALUES ('delete', old.id, old.key, old.title, old.content);
    END;",
    "CREATE TRIGGER facts_au AFTER UPDATE ON facts BEGIN
        INSERT INTO facts_fts(facts_fts, rowid, key, title, content) VALUES ('delete', old.id, old.key, old.title, old.content);
        INSERT INTO facts_fts(rowid, key, title, content) VALUES (new.id, new.key, new.title, new.content);
    END;",
    // 7. entities
    "CREATE TABLE entities (
        id            INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id     TEXT NOT NULL UNIQUE,
        tenant_id     INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id       INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
        scope_code    INTEGER NOT NULL,
        kind          TEXT NOT NULL,
        name          TEXT NOT NULL,
        summary       TEXT NOT NULL DEFAULT '',
        embedding     BLOB,
        created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );",
    "CREATE INDEX idx_entities_tenant_kind_name ON entities (tenant_id, scope_code, kind, name);",
    // 8. relationships
    "CREATE TABLE relationships (
        id             INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id      TEXT NOT NULL UNIQUE,
        tenant_id      INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id        INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id  INTEGER REFERENCES users(id) ON DELETE SET NULL,
        scope_code     INTEGER NOT NULL,
        from_entity_id INTEGER NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
        to_entity_id   INTEGER NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
        relation       TEXT NOT NULL,
        weight         REAL NOT NULL DEFAULT 1.0,
        status_code    INTEGER NOT NULL DEFAULT 1,
        created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );",
    "CREATE INDEX idx_relationships_from ON relationships (tenant_id, from_entity_id, status_code);",
    "CREATE INDEX idx_relationships_to ON relationships (tenant_id, to_entity_id, status_code);",
    // 9. team_lessons
    "CREATE TABLE team_lessons (
        id                   INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id            TEXT NOT NULL UNIQUE,
        tenant_id            INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id              INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id        INTEGER REFERENCES users(id) ON DELETE SET NULL,
        scope_code           INTEGER NOT NULL DEFAULT 3,
        domain_code          INTEGER NOT NULL DEFAULT 1,
        lesson_kind          INTEGER NOT NULL,
        title                TEXT NOT NULL,
        content              TEXT NOT NULL,
        tags                 TEXT NOT NULL DEFAULT '[]',
        file_refs            TEXT NOT NULL DEFAULT '[]',
        embedding            BLOB,
        recall_count         INTEGER NOT NULL DEFAULT 0,
        session_count        INTEGER NOT NULL DEFAULT 0,
        graduated_package_id INTEGER REFERENCES packages(id) ON DELETE SET NULL,
        superseded_by_id     INTEGER REFERENCES team_lessons(id) ON DELETE SET NULL,
        content_hash         TEXT NOT NULL DEFAULT '',
        status_code          INTEGER NOT NULL DEFAULT 1,
        created_at           TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at           TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );",
    "CREATE INDEX idx_team_lessons_tenant_status ON team_lessons (tenant_id, status_code, scope_code, lesson_kind);",
    "CREATE VIRTUAL TABLE team_lessons_fts USING fts5(title, content, content='team_lessons', content_rowid='id');",
    "CREATE TRIGGER team_lessons_ai AFTER INSERT ON team_lessons BEGIN
        INSERT INTO team_lessons_fts(rowid, title, content) VALUES (new.id, new.title, new.content);
    END;",
    "CREATE TRIGGER team_lessons_ad AFTER DELETE ON team_lessons BEGIN
        INSERT INTO team_lessons_fts(team_lessons_fts, rowid, title, content) VALUES ('delete', old.id, old.title, old.content);
    END;",
    "CREATE TRIGGER team_lessons_au AFTER UPDATE ON team_lessons BEGIN
        INSERT INTO team_lessons_fts(team_lessons_fts, rowid, title, content) VALUES ('delete', old.id, old.title, old.content);
        INSERT INTO team_lessons_fts(rowid, title, content) VALUES (new.id, new.title, new.content);
    END;",
    // 10. arch_rules
    "CREATE TABLE arch_rules (
        id               INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id        TEXT NOT NULL UNIQUE,
        tenant_id        INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id          INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
        workspace_id     TEXT NOT NULL DEFAULT '',
        scope_code       INTEGER NOT NULL DEFAULT 2,
        domain_code      INTEGER NOT NULL DEFAULT 3,
        severity_code    INTEGER NOT NULL DEFAULT 4,
        status_code      INTEGER NOT NULL DEFAULT 1,
        code             TEXT NOT NULL,
        title            TEXT NOT NULL,
        description      TEXT NOT NULL,
        pattern_glob     TEXT NOT NULL,
        match_expression TEXT NOT NULL,
        blocking         INTEGER NOT NULL DEFAULT 0,
        tags             TEXT NOT NULL DEFAULT '[]',
        embedding        BLOB,
        created_at       TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at       TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        UNIQUE (tenant_id, workspace_id, code)
    );",
    "CREATE INDEX idx_arch_rules_tenant_status ON arch_rules (tenant_id, status_code, scope_code, domain_code);",
    "CREATE VIRTUAL TABLE arch_rules_fts USING fts5(code, title, description, content='arch_rules', content_rowid='id');",
    "CREATE TRIGGER arch_rules_ai AFTER INSERT ON arch_rules BEGIN
        INSERT INTO arch_rules_fts(rowid, code, title, description) VALUES (new.id, new.code, new.title, new.description);
    END;",
    "CREATE TRIGGER arch_rules_ad AFTER DELETE ON arch_rules BEGIN
        INSERT INTO arch_rules_fts(arch_rules_fts, rowid, code, title, description) VALUES ('delete', old.id, old.code, old.title, old.description);
    END;",
    "CREATE TRIGGER arch_rules_au AFTER UPDATE ON arch_rules BEGIN
        INSERT INTO arch_rules_fts(arch_rules_fts, rowid, code, title, description) VALUES ('delete', old.id, old.code, old.title, old.description);
        INSERT INTO arch_rules_fts(rowid, code, title, description) VALUES (new.id, new.code, new.title, new.description);
    END;",
    // 11. doc_watches
    "CREATE TABLE doc_watches (
        id                 INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id          TEXT NOT NULL UNIQUE,
        tenant_id          INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        workspace_path     TEXT NOT NULL DEFAULT '',
        title              TEXT NOT NULL,
        doc_path           TEXT NOT NULL,
        watched_code_globs TEXT NOT NULL DEFAULT '[]',
        expected_section   TEXT NOT NULL DEFAULT '',
        severity_code      INTEGER NOT NULL DEFAULT 3,
        status_code        INTEGER NOT NULL DEFAULT 1,
        dirty_touches      INTEGER NOT NULL DEFAULT 0,
        last_doc_hash      TEXT NOT NULL DEFAULT '',
        last_code_hash     TEXT NOT NULL DEFAULT '',
        last_verified_at   TEXT,
        updated_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        UNIQUE (tenant_id, workspace_path, doc_path)
    );",
    "CREATE INDEX idx_doc_watches_tenant_status ON doc_watches (tenant_id, status_code, workspace_path);",
    // 12. boards
    "CREATE TABLE boards (
        id                INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id         TEXT NOT NULL UNIQUE,
        tenant_id         INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        workspace_path    TEXT NOT NULL DEFAULT '',
        name              TEXT NOT NULL,
        repo              TEXT,
        gh_org            TEXT,
        gh_project_number INTEGER,
        created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );",
    "CREATE INDEX idx_boards_tenant_workspace ON boards (tenant_id, workspace_path);",
    // 13. tasks
    "CREATE TABLE tasks (
        id              INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id       TEXT NOT NULL UNIQUE,
        tenant_id       INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        board_id        INTEGER NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
        title           TEXT NOT NULL,
        description     TEXT NOT NULL DEFAULT '',
        plan            TEXT NOT NULL DEFAULT '',
        status_code     INTEGER NOT NULL DEFAULT 2,
        priority_code   INTEGER NOT NULL DEFAULT 2,
        domain_code     INTEGER NOT NULL DEFAULT 2,
        assigned_to     TEXT NOT NULL DEFAULT 'unassigned',
        branch          TEXT,
        touched_paths   TEXT NOT NULL DEFAULT '[]',
        gh_item_id      TEXT,
        gh_issue_number INTEGER,
        created_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );",
    "CREATE INDEX idx_tasks_tenant_board_status ON tasks (tenant_id, board_id, status_code);",
    "CREATE INDEX idx_tasks_tenant_board_gh_item ON tasks (tenant_id, board_id, gh_item_id);",
    // 14. task_notes
    "CREATE TABLE task_notes (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id  TEXT NOT NULL UNIQUE,
        tenant_id  INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        task_id    INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
        author     TEXT NOT NULL,
        kind_code  INTEGER NOT NULL DEFAULT 4,
        content    TEXT NOT NULL,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );",
    "CREATE INDEX idx_task_notes_tenant_task ON task_notes (tenant_id, task_id, created_at);",
    // 15. handoffs
    "CREATE TABLE handoffs (
        id              INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id       TEXT NOT NULL UNIQUE,
        tenant_id       INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id         INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id   INTEGER REFERENCES users(id) ON DELETE SET NULL,
        scope_code      INTEGER NOT NULL DEFAULT 3,
        workspace_path  TEXT NOT NULL DEFAULT '',
        from_session_id TEXT NOT NULL,
        to_session_id   TEXT NOT NULL DEFAULT '',
        from_pane_id    TEXT NOT NULL DEFAULT '',
        to_pane_id      TEXT NOT NULL DEFAULT '',
        from_harness    INTEGER NOT NULL DEFAULT 9,
        to_harness      INTEGER NOT NULL DEFAULT 9,
        status_code     INTEGER NOT NULL DEFAULT 1,
        title           TEXT NOT NULL,
        summary         TEXT NOT NULL,
        open_files      TEXT NOT NULL DEFAULT '[]',
        next_steps      TEXT NOT NULL DEFAULT '[]',
        blocker_notes   TEXT NOT NULL DEFAULT '[]',
        task_ids        TEXT NOT NULL DEFAULT '[]',
        memory_ids      TEXT NOT NULL DEFAULT '[]',
        created_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        expires_at      TEXT
    );",
    "CREATE INDEX idx_handoffs_tenant_status ON handoffs (tenant_id, status_code, workspace_path, expires_at);",
    // 16. rule_proposals
    "CREATE TABLE rule_proposals (
        id                        INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id                 TEXT NOT NULL UNIQUE,
        tenant_id                 INTEGER NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        team_id                   INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        owner_user_id             INTEGER REFERENCES users(id) ON DELETE SET NULL,
        scope_code                INTEGER NOT NULL DEFAULT 3,
        workspace_path            TEXT NOT NULL DEFAULT '',
        title                     TEXT NOT NULL,
        rationale                 TEXT NOT NULL,
        proposed_rule_code        TEXT NOT NULL,
        proposed_pattern_glob     TEXT NOT NULL,
        proposed_match_expression TEXT NOT NULL,
        lesson_kind               INTEGER NOT NULL DEFAULT 3,
        severity_code             INTEGER NOT NULL DEFAULT 3,
        proposal_status           INTEGER NOT NULL DEFAULT 1,
        source_memory_ids         TEXT NOT NULL DEFAULT '[]',
        confidence                REAL NOT NULL DEFAULT 0.0,
        created_at                TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );",
    "CREATE INDEX idx_rule_proposals_tenant_status ON rule_proposals (tenant_id, proposal_status, workspace_path);",
];

const SQLITE_DOWN_STATEMENTS: &[&str] = &[
    "DROP TRIGGER IF EXISTS arch_rules_ai;",
    "DROP TRIGGER IF EXISTS arch_rules_ad;",
    "DROP TRIGGER IF EXISTS arch_rules_au;",
    "DROP TRIGGER IF EXISTS team_lessons_ai;",
    "DROP TRIGGER IF EXISTS team_lessons_ad;",
    "DROP TRIGGER IF EXISTS team_lessons_au;",
    "DROP TRIGGER IF EXISTS facts_ai;",
    "DROP TRIGGER IF EXISTS facts_ad;",
    "DROP TRIGGER IF EXISTS facts_au;",
    "DROP TRIGGER IF EXISTS preferences_ai;",
    "DROP TRIGGER IF EXISTS preferences_ad;",
    "DROP TRIGGER IF EXISTS preferences_au;",
    "DROP TABLE IF EXISTS arch_rules_fts;",
    "DROP TABLE IF EXISTS team_lessons_fts;",
    "DROP TABLE IF EXISTS facts_fts;",
    "DROP TABLE IF EXISTS preferences_fts;",
    "DROP TABLE IF EXISTS rule_proposals;",
    "DROP TABLE IF EXISTS handoffs;",
    "DROP TABLE IF EXISTS task_notes;",
    "DROP TABLE IF EXISTS tasks;",
    "DROP TABLE IF EXISTS boards;",
    "DROP TABLE IF EXISTS doc_watches;",
    "DROP TABLE IF EXISTS arch_rules;",
    "DROP TABLE IF EXISTS team_lessons;",
    "DROP TABLE IF EXISTS relationships;",
    "DROP TABLE IF EXISTS entities;",
    "DROP TABLE IF EXISTS facts;",
    "DROP TABLE IF EXISTS preferences;",
    "DROP TABLE IF EXISTS packages;",
    "DROP TABLE IF EXISTS users;",
    "DROP TABLE IF EXISTS teams;",
    "DROP TABLE IF EXISTS tenants;",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let stmts = if manager.get_database_backend() == sea_orm::DbBackend::Sqlite {
            SQLITE_UP_STATEMENTS
        } else {
            UP_STATEMENTS
        };
        for sql in stmts {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let stmts = if manager.get_database_backend() == sea_orm::DbBackend::Sqlite {
            SQLITE_DOWN_STATEMENTS
        } else {
            DOWN_STATEMENTS
        };
        for sql in stmts {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }
}
