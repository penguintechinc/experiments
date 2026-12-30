//! PostgreSQL + `pgvector` persistence layer, RLS transaction scoping (`ScopedDb`),
//! RRF hybrid recall, semantic contradiction detection, and Kanban/governance CRUD.

pub mod entities;
pub mod error;
pub mod forum;
pub mod kanban;
pub mod memory;
pub mod models;
pub mod pool;
pub mod scope;
pub(crate) mod sqlite_kanban;
pub(crate) mod sqlite_memory;
pub mod sqlite_vec;

pub use error::{DbError, DbResult};
pub use models::{
    ArchRuleRecord, BoardRecord, CreateArchRuleInput, CreateBoardInput, CreateEntityInput,
    CreateFactInput, CreateForumPostInput, CreateHandoffInput, CreatePackageInput,
    CreateRelationshipInput, CreateRuleProposalInput, CreateTaskInput, CreateTaskNoteInput,
    CreateTeamLessonInput, DirectMessageRecord, DocWatchRecord, EMBEDDING_DIM, EntityRecord,
    FactRecord, ForumPostRecord, ForumTopicRecord, GithubTaskUpsert, GithubUpsertOutcome,
    GraphEdgeHit, HandoffRecord, HybridRecallQuery, HybridRecallResult, MemoryKind, PackageRecord,
    PreferenceRecord, RecalledMemory, RelationshipRecord, RuleProposalRecord,
    SendDirectMessageInput, TaskFilter, TaskNoteRecord, TaskRecord, TeamLessonRecord,
    UpdateArchRuleInput, UpdateTaskInput, UpsertDocWatchInput, UpsertForumTopicInput,
    UpsertMemoryOutcome, UpsertPreferenceInput, unix_ms,
};
pub use pool::{DbConfig, DbEngine, connect_pool};
pub use scope::{DEFAULT_TENANT_PUBLIC_ID, ScopeContext, ScopedDb};
pub use sea_orm::DatabaseConnection;

#[cfg(test)]
mod tests {
    use super::*;
    use aa_migration::Migrator;
    use aa_protocol::config::ModesConfig;
    use aa_protocol::enums::{
        DomainCode, LessonKindCode, NoteKindCode, PackageStatusCode, PriorityCode,
        ProposalStatusCode, RecordStatus, ScopeCode, SeverityCode,
    };
    use sea_orm::{ConnectionTrait, Statement, TransactionTrait};
    use sea_orm_migration::MigratorTrait;
    use std::path::PathBuf;
    use uuid::Uuid;

    fn load_test_db_urls() -> (String, String) {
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
                .expect("HOME or AA_DB_ENV_FILE must be set for live Postgres tests");
            let contents = std::fs::read_to_string(&env_path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", env_path.display()));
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

        (
            app_url.expect("DATABASE_URL missing"),
            migrate_url.expect("AA_MIGRATE_DATABASE_URL missing"),
        )
    }

    async fn setup_live_app_pool() -> (DatabaseConnection, DatabaseConnection) {
        let (app_url, migrate_url) = load_test_db_urls();
        let mig_db = connect_pool(&DbConfig::new(migrate_url))
            .await
            .expect("connect aa_migrate");

        let tx = mig_db.begin().await.expect("begin migration lock tx");
        tx.execute_unprepared("SELECT pg_advisory_xact_lock(8421001)")
            .await
            .expect("advisory lock");
        Migrator::up(&tx, None)
            .await
            .expect("apply migrations for aa-db tests");
        tx.commit().await.expect("commit migration lock");

        let app_db = connect_pool(&DbConfig::new(app_url))
            .await
            .expect("connect aa_app");
        (app_db, mig_db)
    }

    async fn cleanup_test_tenant(mig_db: &DatabaseConnection, tenant_id: i64) {
        let tx = mig_db.begin().await.expect("begin cleanup tx");
        tx.execute_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT set_config('app.tenant_id', $1, true), set_config('app.can_admin_rules', 'true', true)",
            [tenant_id.to_string().into()],
        ))
        .await
        .expect("set cleanup scope");
        tx.execute_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "DELETE FROM tenants WHERE id = $1",
            [tenant_id.into()],
        ))
        .await
        .expect("delete ephemeral test tenant");
        tx.commit().await.expect("commit cleanup");
    }

    fn unit_vector_at(axis: usize, val: f32) -> Vec<f32> {
        let mut v = vec![0.0_f32; EMBEDDING_DIM];
        v[axis] = val;
        v
    }

    fn two_axis_vector(a: usize, va: f32, b: usize, vb: f32) -> Vec<f32> {
        let mut v = vec![0.0_f32; EMBEDDING_DIM];
        v[a] = va;
        v[b] = vb;
        v
    }

    #[test]
    fn db_engine_parser_supports_postgres_and_sqlite_and_fails_loudly_otherwise() {
        assert_eq!(DbEngine::default(), DbEngine::Sqlite);
        assert_eq!(DbEngine::parse(None).unwrap(), DbEngine::Sqlite);
        assert_eq!(DbEngine::parse(Some("  ")).unwrap(), DbEngine::Sqlite);
        assert_eq!(
            DbEngine::parse(Some("postgres")).unwrap(),
            DbEngine::Postgres
        );
        assert_eq!(
            DbEngine::parse(Some("PostgreSQL")).unwrap(),
            DbEngine::Postgres
        );
        assert_eq!(DbEngine::parse(Some("sqlite")).unwrap(), DbEngine::Sqlite);
        assert_eq!(DbEngine::parse(Some("SQLite3")).unwrap(), DbEngine::Sqlite);
        let err = DbEngine::parse(Some("mysql")).unwrap_err();
        assert!(err.to_string().contains("unsupported DB_TYPE"));
    }

    #[test]
    fn db_config_resolve_defaults_to_sqlite_and_handles_overrides() {
        let expected_default = DbConfig::default_local_sqlite_url();

        let cfg = DbConfig::resolve(None, None, "DATABASE_URL").expect("default to sqlite");
        assert_eq!(cfg.engine, DbEngine::Sqlite);
        assert_eq!(cfg.database_url, expected_default);
        assert_eq!(cfg.max_connections, 4);

        let cfg =
            DbConfig::resolve(Some(" "), Some(""), "DATABASE_URL").expect("blank defaults sqlite");
        assert_eq!(cfg.engine, DbEngine::Sqlite);
        assert_eq!(cfg.database_url, expected_default);

        let cfg = DbConfig::resolve(
            None,
            Some("postgres://u:p@127.0.0.1:5433/db"),
            "DATABASE_URL",
        )
        .expect("auto-detect postgres URL");
        assert_eq!(cfg.engine, DbEngine::Postgres);
        assert_eq!(cfg.database_url, "postgres://u:p@127.0.0.1:5433/db");
        assert_eq!(cfg.max_connections, 20);

        let cfg = DbConfig::resolve(
            None,
            Some("postgresql://u:p@127.0.0.1:5433/db"),
            "DATABASE_URL",
        )
        .expect("auto-detect postgresql URL");
        assert_eq!(cfg.engine, DbEngine::Postgres);
        assert_eq!(cfg.database_url, "postgresql://u:p@127.0.0.1:5433/db");

        let cfg =
            DbConfig::resolve(None, Some("sqlite::memory:"), "DATABASE_URL").expect("sqlite mem");
        assert_eq!(cfg.engine, DbEngine::Sqlite);
        assert_eq!(cfg.database_url, "sqlite::memory:");

        let cfg = DbConfig::resolve(None, Some("/tmp/custom.db"), "DATABASE_URL")
            .expect("sqlite bare path");
        assert_eq!(cfg.engine, DbEngine::Sqlite);
        assert_eq!(cfg.database_url, "sqlite:///tmp/custom.db?mode=rwc");

        let cfg = DbConfig::resolve(Some("sqlite"), None, "DATABASE_URL")
            .expect("explicit sqlite uses default local url");
        assert_eq!(cfg.engine, DbEngine::Sqlite);
        assert_eq!(cfg.database_url, expected_default);

        let err = DbConfig::resolve(Some("postgres"), None, "DATABASE_URL").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("DATABASE_URL"), "unexpected error: {msg}");
        assert!(msg.contains("DB_TYPE=postgres"), "unexpected error: {msg}");

        let err = DbConfig::resolve(Some("postgres"), Some("sqlite::memory:"), "DATABASE_URL")
            .unwrap_err();
        assert!(
            err.to_string().contains("conflicts"),
            "unexpected error: {err}"
        );

        let err = DbConfig::resolve(
            Some("sqlite"),
            Some("postgres://u:p@127.0.0.1:5433/db"),
            "DATABASE_URL",
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("conflicts"),
            "unexpected error: {err}"
        );

        let err = DbConfig::resolve(Some("mysql"), None, "DATABASE_URL").unwrap_err();
        assert!(err.to_string().contains("unsupported DB_TYPE"));
    }

    #[tokio::test]
    async fn sqlite_local_memory_fts5_vector_rrf_and_graph_roundtrip() {
        let mut cfg = DbConfig::new("sqlite::memory:");
        cfg.max_connections = 1;
        cfg.min_connections = 1;
        let pool = connect_pool(&cfg).await.expect("connect sqlite::memory:");
        Migrator::up(&pool, None)
            .await
            .expect("apply migrations on sqlite");
        aa_migration::verify_schema_ready(&pool)
            .await
            .expect("sqlite schema ready");

        let scope = ScopedDb::resolve_local_scope(&pool, "default", "default", true)
            .await
            .expect("resolve local sqlite scope");
        let db = ScopedDb::new(pool, scope);

        // 1. Preference upsert + dedup + cosine >= 0.90 contradiction superseding
        let v1 = unit_vector_at(0, 1.0);
        let p1 = db
            .upsert_preference(UpsertPreferenceInput {
                scope_code: Some(ScopeCode::User),
                domain_code: Some(DomainCode::Ea),
                key: "local.db".into(),
                title: "Local DB Engine".into(),
                content: "Prefer embedded SQLite for zero-Docker local runs".into(),
                embedding: Some(v1.clone()),
                ..Default::default()
            })
            .await
            .expect("insert p1");
        assert!(!p1.deduplicated);

        let p1_dup = db
            .upsert_preference(UpsertPreferenceInput {
                scope_code: Some(ScopeCode::User),
                domain_code: Some(DomainCode::Ea),
                key: "local.db".into(),
                title: "Local DB Engine".into(),
                content: "Prefer embedded SQLite for zero-Docker local runs".into(),
                embedding: Some(v1.clone()),
                ..Default::default()
            })
            .await
            .expect("dedup p1");
        assert!(p1_dup.deduplicated);

        let v2 = two_axis_vector(0, 0.98, 1, 0.19);
        let p2 = db
            .upsert_preference(UpsertPreferenceInput {
                scope_code: Some(ScopeCode::User),
                domain_code: Some(DomainCode::Ea),
                key: "local.db".into(),
                title: "Local DB Engine".into(),
                content: "Use SQLite WAL + FTS5 locally and Postgres halfvec for teams".into(),
                embedding: Some(v2.clone()),
                ..Default::default()
            })
            .await
            .expect("supersede p1");
        assert_eq!(p2.superseded_public_ids, vec![p1.record.public_id]);

        // 2. Fact + DEV code graph entities & relationships
        let _fact = db
            .create_fact(CreateFactInput {
                scope_code: Some(ScopeCode::Workspace),
                domain_code: Some(DomainCode::Dev),
                title: "Preferred Rust HTTP Client".into(),
                content: "Use reqwest with rustls-no-provider and aws-lc-rs".into(),
                embedding: Some(unit_vector_at(2, 1.0)),
                ..Default::default()
            })
            .await
            .expect("create fact");

        let repo = db
            .create_entity(CreateEntityInput {
                scope_code: Some(ScopeCode::Workspace),
                kind: "repository".into(),
                name: "agentic-assistant".into(),
                summary: "Rust sidecar assistant".into(),
                ..Default::default()
            })
            .await
            .expect("create repo entity");
        let crate_ent = db
            .create_entity(CreateEntityInput {
                scope_code: Some(ScopeCode::Workspace),
                kind: "crate".into(),
                name: "aa-db".into(),
                summary: "Dual Postgres + SQLite DAL".into(),
                ..Default::default()
            })
            .await
            .expect("create crate entity");
        let _edge = db
            .create_relationship(CreateRelationshipInput {
                scope_code: Some(ScopeCode::Workspace),
                workspace_path: None,
                team_public_id: None,
                from_entity_public_id: repo.public_id,
                to_entity_public_id: crate_ent.public_id,
                relation: "contains".into(),
                weight: Some(1.0),
            })
            .await
            .expect("create relationship");

        assert_eq!(db.list_entities(None, 20).await.unwrap().len(), 2);
        assert_eq!(db.list_graph_edges(20).await.unwrap().len(), 1);

        // 3. Hybrid RRF recall (FTS5 + cosine + DEV graph hops)
        let recall = db
            .hybrid_recall(&HybridRecallQuery {
                query_text: "SQLite agentic-assistant".into(),
                query_embedding: Some(v2),
                modes: ModesConfig {
                    ea: true,
                    tpm: false,
                    dev: true,
                },
                limit: 10,
                max_graph_hops: 2,
                ..Default::default()
            })
            .await
            .expect("sqlite hybrid recall");
        assert!(
            recall
                .memories
                .iter()
                .any(|m| m.public_id == p2.record.public_id),
            "expected active superseded preference in SQLite RRF recall"
        );
        assert!(
            !recall
                .memories
                .iter()
                .any(|m| m.public_id == p1.record.public_id),
            "deprecated preference must not appear in recall"
        );
        assert!(
            recall
                .graph_edges
                .iter()
                .any(|e| e.from_name == "agentic-assistant" && e.to_name == "aa-db"),
            "expected DEV graph hop in SQLite recall"
        );

        // 4. Kanban boards, tasks, baseline arch rules & doc watches on SQLite
        let rules = db.list_arch_rules(None, true).await.expect("sqlite rules");
        assert!(rules.len() >= 6, "expected 6 seeded baseline arch rules");
        let watches = db.list_doc_watches(None).await.expect("sqlite doc watches");
        assert!(watches.len() >= 2, "expected 2 seeded doc watches");

        let board = db
            .create_board(CreateBoardInput {
                workspace_path: Some("/tmp/local-repo".into()),
                name: "local-repo".into(),
                ..Default::default()
            })
            .await
            .expect("sqlite create_board");
        assert_eq!(db.list_boards().await.unwrap().len(), 1);

        let task = db
            .create_task(CreateTaskInput {
                board_public_id: board.public_id,
                title: "Verify embedded SQLite Kanban".into(),
                priority_code: Some(PriorityCode::High),
                ..Default::default()
            })
            .await
            .expect("sqlite create_task");
        let tasks = db
            .list_tasks(TaskFilter {
                board_public_id: Some(board.public_id),
                ..Default::default()
            })
            .await
            .expect("sqlite list_tasks");
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].public_id, task.public_id);
    }

    #[tokio::test]
    async fn sqlite_cross_repo_isolation_forums_and_dms() {
        use aa_protocol::enums::{AuthorKindCode, ForumPostKindCode};

        let mut cfg = DbConfig::new("sqlite::memory:");
        cfg.max_connections = 1;
        cfg.min_connections = 1;
        let pool = connect_pool(&cfg).await.expect("connect sqlite::memory:");
        Migrator::up(&pool, None)
            .await
            .expect("apply migrations on sqlite");
        let scope = ScopedDb::resolve_local_scope(&pool, "default", "default", true)
            .await
            .expect("resolve scope");
        let db = ScopedDb::new(pool, scope);

        // User+Ea preference crosses repos.
        let ea_pref = db
            .upsert_preference(UpsertPreferenceInput {
                scope_code: Some(ScopeCode::User),
                domain_code: Some(DomainCode::Ea),
                key: "style.concise".into(),
                title: "Concise replies".into(),
                content: "Prefer concise bullet summaries".into(),
                workspace_path: Some("/repo-a".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(ea_pref.record.workspace_path.is_empty());

        // Repo-A workspace fact, lesson, entity, board/task, and unaddressed handoff must NOT leak to Repo-B.
        let fact_a = db
            .create_fact(CreateFactInput {
                scope_code: Some(ScopeCode::Workspace),
                domain_code: Some(DomainCode::Dev),
                workspace_path: Some("/repo-a".into()),
                title: "Repo A Alpha Secret".into(),
                content: "Internal endpoint alpha-only".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let lesson_a = db
            .create_team_lesson(CreateTeamLessonInput {
                scope_code: Some(ScopeCode::Team),
                domain_code: Some(DomainCode::Tpm),
                workspace_path: Some("/repo-a".into()),
                title: "Repo A Alpha Lesson".into(),
                content: "Only relevant inside repo-a".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let ent_a1 = db
            .create_entity(CreateEntityInput {
                scope_code: Some(ScopeCode::Workspace),
                workspace_path: Some("/repo-a".into()),
                kind: "service".into(),
                name: "alpha-api".into(),
                summary: "Repo A service".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let ent_a2 = db
            .create_entity(CreateEntityInput {
                scope_code: Some(ScopeCode::Workspace),
                workspace_path: Some("/repo-a".into()),
                kind: "library".into(),
                name: "alpha-lib".into(),
                summary: "Repo A library".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        db.create_relationship(CreateRelationshipInput {
            scope_code: Some(ScopeCode::Workspace),
            workspace_path: Some("/repo-a".into()),
            team_public_id: None,
            from_entity_public_id: ent_a1.public_id,
            to_entity_public_id: ent_a2.public_id,
            relation: "uses_library".into(),
            weight: Some(1.0),
        })
        .await
        .unwrap();
        let board_a = db
            .create_board(CreateBoardInput {
                workspace_path: Some("/repo-a".into()),
                name: "repo-a".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let task_a = db
            .create_task(CreateTaskInput {
                board_public_id: board_a.public_id,
                title: "Alpha-only task".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let unaddr_a = db
            .create_handoff(CreateHandoffInput {
                workspace_path: Some("/repo-a".into()),
                from_session_id: "sess-a".into(),
                title: "Alpha unaddressed".into(),
                summary: "Repo A only".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let addr_to_b = db
            .create_handoff(CreateHandoffInput {
                workspace_path: Some("/repo-a".into()),
                from_session_id: "sess-a".into(),
                to_session_id: Some("sess-b".into()),
                title: "Direct to B".into(),
                summary: "Cross-repo unicast handoff".into(),
                ..Default::default()
            })
            .await
            .unwrap();

        let recall_b = db
            .hybrid_recall(&HybridRecallQuery {
                query_text: "concise alpha-api repo".into(),
                workspace_path: Some("/repo-b".into()),
                session_id: Some("sess-b".into()),
                modes: ModesConfig {
                    ea: true,
                    tpm: true,
                    dev: true,
                },
                limit: 20,
                max_graph_hops: 2,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            recall_b
                .memories
                .iter()
                .any(|m| m.public_id == ea_pref.record.public_id)
        );
        assert!(
            !recall_b
                .memories
                .iter()
                .any(|m| m.public_id == fact_a.record.public_id)
        );
        assert!(
            !recall_b
                .memories
                .iter()
                .any(|m| m.public_id == lesson_a.record.public_id)
        );
        assert!(recall_b.graph_edges.is_empty());
        assert!(
            !recall_b
                .open_tasks
                .iter()
                .any(|t| t.public_id == task_a.public_id)
        );
        assert!(
            !recall_b
                .pending_handoffs
                .iter()
                .any(|h| h.public_id == unaddr_a.public_id)
        );
        assert!(
            recall_b
                .pending_handoffs
                .iter()
                .any(|h| h.public_id == addr_to_b.public_id)
        );
        assert!(
            db.list_entities_for_workspace(Some("/repo-b"), None, 20)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            db.list_graph_edges_for_workspace(Some("/repo-b"), 20)
                .await
                .unwrap()
                .is_empty()
        );

        // Intra-repo Forum CRUD: pinned directive sorts first, cross-repo topic post rejected.
        let topic_a = db
            .upsert_forum_topic(UpsertForumTopicInput {
                workspace_path: "/repo-a".into(),
                slug: "swarm".into(),
                title: "Swarm Board".into(),
                description: "Coordination".into(),
                created_by: "coord".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let _normal = db
            .create_forum_post(CreateForumPostInput {
                topic_public_id: Some(topic_a.public_id),
                workspace_path: "/repo-a".into(),
                author_kind: Some(AuthorKindCode::Agent),
                author_id: "w1".into(),
                post_kind: Some(ForumPostKindCode::Update),
                body: "Worker progress update".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let pinned = db
            .create_forum_post(CreateForumPostInput {
                topic_public_id: Some(topic_a.public_id),
                workspace_path: "/repo-a".into(),
                author_kind: Some(AuthorKindCode::Operator),
                author_id: "op".into(),
                post_kind: Some(ForumPostKindCode::OperatorDirective),
                body: "Do not touch auth keys".into(),
                pinned: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let err_cross = db
            .create_forum_post(CreateForumPostInput {
                topic_public_id: Some(topic_a.public_id),
                workspace_path: "/repo-b".into(),
                author_kind: Some(AuthorKindCode::Agent),
                author_id: "intruder".into(),
                body: "Cross-repo post".into(),
                ..Default::default()
            })
            .await
            .expect_err("cross-repo topic post must be rejected");
        assert!(matches!(err_cross, DbError::PermissionDenied(_)));
        let posts_a = db
            .list_forum_posts("/repo-a", Some("swarm"), None, 10)
            .await
            .unwrap();
        assert_eq!(posts_a.len(), 2);
        assert_eq!(posts_a[0].public_id, pinned.public_id);
        assert!(
            db.list_forum_posts("/repo-b", Some("swarm"), None, 10)
                .await
                .unwrap()
                .is_empty()
        );

        // Unicast DM CRUD: reject broadcast, sanitize cross-repo non-operator, ack.
        let err_bcast = db
            .send_direct_message(SendDirectMessageInput {
                from_session_id: "sess-a".into(),
                subject: "Hello all".into(),
                body: "Broadcast attempt".into(),
                ..Default::default()
            })
            .await
            .expect_err("broadcast DM must be rejected");
        assert!(matches!(err_bcast, DbError::InvalidInput(_)));
        let dm = db
            .send_direct_message(SendDirectMessageInput {
                from_session_id: "sess-a".into(),
                from_workspace_path: Some("/repo-a".into()),
                to_session_id: Some("sess-b".into()),
                to_workspace_path: Some("/repo-b".into()),
                author_kind: Some(AuthorKindCode::Agent),
                subject: "Ping alice@example.com".into(),
                body: "Contact alice@example.com about API contract".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(dm.cross_repo);
        assert!(!dm.body.contains("alice@example.com"));
        let inbox_b = db
            .list_direct_messages(Some("sess-b"), None, true, 10)
            .await
            .unwrap();
        assert_eq!(inbox_b.len(), 1);
        let acked = db.ack_direct_message(dm.public_id).await.unwrap();
        assert_eq!(acked.status_code, RecordStatus::Archived);
        assert!(acked.read_at.is_some());
        assert!(
            db.list_direct_messages(Some("sess-b"), None, true, 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn sqlite_full_kanban_governance_packages_and_oidc_scope_roundtrip() {
        let mut cfg = DbConfig::new("sqlite::memory:");
        cfg.max_connections = 1;
        cfg.min_connections = 1;
        let pool = connect_pool(&cfg).await.expect("connect sqlite::memory:");
        Migrator::up(&pool, None).await.unwrap();

        // OIDC scope provisioning + team creation on SQLite
        let tenant_uuid = Uuid::new_v4();
        let team_uuid = Uuid::new_v4();
        let oidc_ctx = ScopedDb::resolve_oidc_scope(
            &pool,
            tenant_uuid,
            "user-sub-1",
            &["platform".to_string(), team_uuid.to_string()],
            Some("dev@example.com"),
            Some("Dev User"),
            true,
        )
        .await
        .expect("resolve initial sqlite oidc scope");
        assert_eq!(oidc_ctx.team_ids.len(), 2);

        let oidc_ctx_2 = ScopedDb::resolve_oidc_scope(
            &pool,
            tenant_uuid,
            "user-sub-1",
            &["platform".to_string()],
            None,
            Some(""),
            false,
        )
        .await
        .expect("re-resolve sqlite oidc scope");
        assert_eq!(oidc_ctx_2.tenant_id, oidc_ctx.tenant_id);
        assert_eq!(oidc_ctx_2.user_public_id, oidc_ctx.user_public_id);

        let oidc_db = ScopedDb::new(pool.clone(), oidc_ctx.clone());
        let created_team = oidc_db
            .create_team("security")
            .await
            .expect("sqlite create_team");
        assert_ne!(created_team, Uuid::nil());

        let scope = ScopedDb::resolve_local_scope(&pool, "default", "default", true)
            .await
            .unwrap();
        let db = ScopedDb::new(pool.clone(), scope);

        // Boards + GitHub project linking + delete
        let b1 = db
            .create_board(CreateBoardInput {
                workspace_path: Some("/tmp/repo-a".into()),
                name: "repo-a".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let linked = db
            .set_board_github_project(b1.public_id, "penguintechinc", 42)
            .await
            .unwrap();
        assert_eq!(linked.gh_org.as_deref(), Some("penguintechinc"));
        assert_eq!(linked.gh_project_number, Some(42));
        assert_eq!(db.get_board(b1.public_id).await.unwrap().name, "repo-a");

        // Tasks + get + GitHub upsert + mark_synced + notes + delete
        let t1 = db
            .create_task(CreateTaskInput {
                board_public_id: b1.public_id,
                title: "Initial task".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            db.get_task(t1.public_id).await.unwrap().title,
            "Initial task"
        );
        let synced = db
            .mark_task_synced(t1.public_id, "PVTI_sync_1", Some(101))
            .await
            .unwrap();
        assert_eq!(synced.gh_item_id.as_deref(), Some("PVTI_sync_1"));
        assert_eq!(synced.gh_issue_number, Some(101));

        let gh_ins = db
            .upsert_task_from_github(GithubTaskUpsert {
                board_public_id: b1.public_id,
                gh_item_id: "PVTI_gh_2".into(),
                gh_issue_number: Some(202),
                title: "Remote item".into(),
                description: "From GH".into(),
                status_code: aa_protocol::enums::TaskStatusCode::Todo,
                priority_code: Some(PriorityCode::High),
                assigned_to: Some("alice".into()),
            })
            .await
            .unwrap();
        assert!(gh_ins.changed);
        let gh_noop = db
            .upsert_task_from_github(GithubTaskUpsert {
                board_public_id: b1.public_id,
                gh_item_id: "PVTI_gh_2".into(),
                gh_issue_number: Some(202),
                title: "Remote item".into(),
                description: "From GH".into(),
                status_code: aa_protocol::enums::TaskStatusCode::Todo,
                priority_code: Some(PriorityCode::High),
                assigned_to: Some("alice".into()),
            })
            .await
            .unwrap();
        assert!(!gh_noop.changed);
        let gh_upd = db
            .upsert_task_from_github(GithubTaskUpsert {
                board_public_id: b1.public_id,
                gh_item_id: "PVTI_gh_2".into(),
                gh_issue_number: Some(202),
                title: "Remote item updated".into(),
                description: "From GH".into(),
                status_code: aa_protocol::enums::TaskStatusCode::InProgress,
                priority_code: Some(PriorityCode::High),
                assigned_to: Some("alice".into()),
            })
            .await
            .unwrap();
        assert!(gh_upd.changed);

        let _note = db
            .create_task_note(CreateTaskNoteInput {
                task_public_id: t1.public_id,
                author: "tester".into(),
                kind_code: Some(NoteKindCode::Decision),
                content: "Switch to SQLite locally".into(),
            })
            .await
            .unwrap();
        let notes = db.list_task_notes(t1.public_id).await.unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].content, "Switch to SQLite locally");

        db.delete_task(t1.public_id).await.unwrap();
        assert!(db.get_task(t1.public_id).await.is_err());

        let b2 = db
            .create_board(CreateBoardInput {
                name: "throwaway".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        db.delete_board(b2.public_id).await.unwrap();
        assert!(db.get_board(b2.public_id).await.is_err());

        // Handoffs
        let h1 = db
            .create_handoff(CreateHandoffInput {
                from_session_id: "sess-a".into(),
                title: "Handoff 1".into(),
                summary: "Summary".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let h_upd = db
            .update_handoff_status(h1.public_id, RecordStatus::Archived)
            .await
            .unwrap();
        assert_eq!(h_upd.status_code, RecordStatus::Archived);

        // Doc watches
        let dw = db
            .upsert_doc_watch(UpsertDocWatchInput {
                title: "Auth watch".into(),
                doc_path: "docs/AUTH.md".into(),
                watched_code_globs: vec!["src/auth/**".into()],
                expected_section: "## OIDC".into(),
                severity_code: Some(SeverityCode::Warning),
                ..Default::default()
            })
            .await
            .unwrap();
        let dw_dirty = db
            .touch_doc_watch(dw.public_id, "code-hash-1")
            .await
            .unwrap();
        assert_eq!(dw_dirty.dirty_touches, 1);
        let dw_clean = db
            .mark_doc_watch_verified(dw.public_id, "doc-hash-1", Some("code-hash-2"))
            .await
            .unwrap();
        assert_eq!(dw_clean.dirty_touches, 0);
        assert_eq!(dw_clean.last_code_hash, "code-hash-2");
        db.delete_doc_watch(dw.public_id).await.unwrap();

        // Arch rules + admin guard
        let rule = db
            .create_arch_rule(CreateArchRuleInput {
                scope_code: Some(ScopeCode::Workspace),
                code: "SQLITE-TEST-01".into(),
                title: "No TODO".into(),
                description: "Remove TODO comments".into(),
                pattern_glob: "**/*.rs".into(),
                match_expression: r"TODO".into(),
                blocking: true,
                tags: vec!["clean".into()],
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(rule.blocking);
        let rule_upd = db
            .update_arch_rule(
                rule.public_id,
                UpdateArchRuleInput {
                    blocking: Some(false),
                    title: Some("No TODO updated".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(!rule_upd.blocking);
        assert_eq!(rule_upd.title, "No TODO updated");
        db.delete_arch_rule(rule.public_id).await.unwrap();

        let non_admin_db = ScopedDb::new(
            pool,
            ScopeContext {
                can_admin_rules: false,
                ..oidc_ctx_2
            },
        );
        let denied = non_admin_db
            .create_arch_rule(CreateArchRuleInput {
                scope_code: Some(ScopeCode::Tenant),
                code: "DENIED-01".into(),
                title: "Denied".into(),
                description: "Denied".into(),
                pattern_glob: "**/*".into(),
                match_expression: "foo".into(),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(denied, DbError::PermissionDenied(_)));

        // Packages & Rule Proposals
        let pkg = db
            .create_package(CreatePackageInput {
                scope_code: Some(ScopeCode::Workspace),
                workspace_path: Some("/tmp/repo-a".into()),
                slug: "sqlite-ops".into(),
                name: "SQLite Ops".into(),
                summary: "Embedded SQLite operations".into(),
                instructions_markdown: "# Use WAL".into(),
                trigger_globs: vec!["**/db/**".into()],
                ..Default::default()
            })
            .await
            .unwrap();
        let pkgs = db
            .list_packages(Some("/tmp/repo-a"), Some(PackageStatusCode::Candidate))
            .await
            .unwrap();
        assert_eq!(pkgs.len(), 1);
        let pkg_pub = db
            .update_package_status(pkg.public_id, PackageStatusCode::Published)
            .await
            .unwrap();
        assert_eq!(pkg_pub.package_status, PackageStatusCode::Published);

        let prop = db
            .create_rule_proposal(CreateRuleProposalInput {
                scope_code: Some(ScopeCode::Workspace),
                workspace_path: Some("/tmp/repo-a".into()),
                title: "Enforce WAL".into(),
                rationale: "Concurrency".into(),
                proposed_rule_code: "PT-SQLITE-WAL".into(),
                proposed_pattern_glob: "**/*.rs".into(),
                proposed_match_expression: "sqlite".into(),
                confidence: 0.91,
                ..Default::default()
            })
            .await
            .unwrap();
        let props = db
            .list_rule_proposals(Some("/tmp/repo-a"), Some(ProposalStatusCode::Pending))
            .await
            .unwrap();
        assert_eq!(props.len(), 1);
        let prop_app = db
            .update_rule_proposal_status(prop.public_id, ProposalStatusCode::Approved)
            .await
            .unwrap();
        assert_eq!(prop_app.proposal_status, ProposalStatusCode::Approved);
    }

    #[tokio::test]
    async fn live_rls_isolates_tenants_teams_users_and_tenant_rule_writes() {
        let (app_db, mig_db) = setup_live_app_pool().await;

        let t1_uuid = Uuid::new_v4();
        let t2_uuid = Uuid::new_v4();

        // Tenant 1: admin + member + non-member
        let ctx_t1_admin = ScopedDb::resolve_oidc_scope(
            &app_db,
            t1_uuid,
            "sub-t1-admin",
            &["team-alpha".to_string()],
            None,
            Some("Alice"),
            true,
        )
        .await
        .expect("resolve t1 admin");
        let db_t1_admin = ScopedDb::new(app_db.clone(), ctx_t1_admin.clone());

        let ctx_t1_member = ScopedDb::resolve_oidc_scope(
            &app_db,
            t1_uuid,
            "sub-t1-member",
            &["team-alpha".to_string()],
            None,
            Some("Bob"),
            false,
        )
        .await
        .expect("resolve t1 member");
        let db_t1_member = ScopedDb::new(app_db.clone(), ctx_t1_member.clone());

        let ctx_t1_outsider = ScopedDb::resolve_oidc_scope(
            &app_db,
            t1_uuid,
            "sub-t1-outsider",
            &["team-beta".to_string()],
            None,
            Some("Carol"),
            false,
        )
        .await
        .expect("resolve t1 outsider");
        let db_t1_outsider = ScopedDb::new(app_db.clone(), ctx_t1_outsider.clone());

        // Tenant 2 admin
        let ctx_t2_admin = ScopedDb::resolve_oidc_scope(
            &app_db,
            t2_uuid,
            "sub-t2-admin",
            &["team-alpha".to_string()],
            None,
            Some("Eve"),
            true,
        )
        .await
        .expect("resolve t2 admin");
        let db_t2_admin = ScopedDb::new(app_db.clone(), ctx_t2_admin.clone());

        // 1. User-scoped (5) preference visible ONLY to owner user.
        let pref_user = db_t1_admin
            .upsert_preference(UpsertPreferenceInput {
                scope_code: Some(ScopeCode::User),
                key: "editor.indent".into(),
                title: "Two spaces".into(),
                content: "Always use 2 spaces".into(),
                ..Default::default()
            })
            .await
            .expect("insert user pref");
        assert!(!pref_user.deduplicated);

        // 2. Team-scoped (3) fact visible to team-alpha member, hidden from team-beta outsider & tenant 2.
        let fact_team = db_t1_admin
            .create_fact(CreateFactInput {
                scope_code: Some(ScopeCode::Team),
                title: "Auth endpoint port".into(),
                content: "gRPC listens on 50055 with rustls".into(),
                tags: vec!["grpc".into()],
                ..Default::default()
            })
            .await
            .expect("insert team fact");

        // 3. Tenant-scoped (2) rule: non-admin write MUST FAIL via PostgreSQL RLS!
        let err_non_admin = db_t1_member
            .create_arch_rule(CreateArchRuleInput {
                scope_code: Some(ScopeCode::Tenant),
                code: "TEST-NON-ADMIN-FAIL".into(),
                title: "Should fail".into(),
                description: "Non-admin cannot insert Tenant rule".into(),
                pattern_glob: "**/*.rs".into(),
                match_expression: "panic!".into(),
                blocking: true,
                ..Default::default()
            })
            .await
            .expect_err("non-admin insert into scope_code=2 must fail RLS");
        assert!(
            matches!(err_non_admin, DbError::PermissionDenied(_)),
            "expected PermissionDenied, got {err_non_admin:?}"
        );

        // Admin CAN insert Tenant-scoped (2) rule, and non-admin CAN SELECT it!
        let rule_tenant = db_t1_admin
            .create_arch_rule(CreateArchRuleInput {
                scope_code: Some(ScopeCode::Tenant),
                code: "TEST-TENANT-RULE".into(),
                title: "Tenant rule".into(),
                description: "Visible to tenant members only".into(),
                pattern_glob: "**/*.rs".into(),
                match_expression: "todo!".into(),
                blocking: true,
                ..Default::default()
            })
            .await
            .expect("admin can create Tenant rule");

        let rules_member = db_t1_member.list_arch_rules(None, true).await.unwrap();
        assert!(
            rules_member
                .iter()
                .any(|r| r.public_id == rule_tenant.public_id)
        );
        // Member still cannot update or delete Tenant rule!
        let err_del = db_t1_member
            .delete_arch_rule(rule_tenant.public_id)
            .await
            .expect_err("non-admin delete of scope_code=2 rule must fail RLS");
        assert!(matches!(
            err_del,
            DbError::PermissionDenied(_) | DbError::NotFound(_)
        ));

        // Verify cross-scope / cross-tenant visibility via hybrid_recall.
        let recall_member = db_t1_member
            .hybrid_recall(&HybridRecallQuery {
                query_text: "gRPC spaces tenant".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            recall_member
                .memories
                .iter()
                .any(|m| m.public_id == fact_team.record.public_id),
            "team-alpha member must see team-alpha fact"
        );
        assert!(
            !recall_member
                .memories
                .iter()
                .any(|m| m.public_id == pref_user.record.public_id),
            "team member must NOT see admin's User(5) preference"
        );

        let recall_outsider = db_t1_outsider
            .hybrid_recall(&HybridRecallQuery {
                query_text: "gRPC spaces tenant".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            !recall_outsider
                .memories
                .iter()
                .any(|m| m.public_id == fact_team.record.public_id),
            "team-beta outsider must NOT see team-alpha fact"
        );

        // Tenant 2 sees ZERO of Tenant 1's rules, facts, or preferences.
        let t2_rules = db_t2_admin.list_arch_rules(None, false).await.unwrap();
        assert!(
            !t2_rules
                .iter()
                .any(|r| r.public_id == rule_tenant.public_id),
            "tenant 2 must NOT see tenant 1 arch rules"
        );
        let t2_recall = db_t2_admin
            .hybrid_recall(&HybridRecallQuery {
                query_text: "gRPC spaces tenant".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(t2_recall.memories.is_empty());
        assert!(t2_recall.active_rules.is_empty());

        // Also test un-scoped raw aa_app query without app.tenant_id returns 0 rows.
        let un_scoped_count: i64 = app_db
            .query_one_raw(Statement::from_string(
                sea_orm::DbBackend::Postgres,
                "SELECT COUNT(*) AS cnt FROM facts",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "cnt")
            .unwrap();
        assert_eq!(un_scoped_count, 0);

        cleanup_test_tenant(&mig_db, ctx_t1_admin.tenant_id).await;
        cleanup_test_tenant(&mig_db, ctx_t2_admin.tenant_id).await;
    }

    #[tokio::test]
    async fn live_contradiction_detection_hybrid_recall_modes_and_graph_hops() {
        let (app_db, mig_db) = setup_live_app_pool().await;

        let t_uuid = Uuid::new_v4();
        let ctx_a = ScopedDb::resolve_oidc_scope(
            &app_db,
            t_uuid,
            "user-a",
            &["team-eng".to_string()],
            None,
            Some("User A"),
            true,
        )
        .await
        .unwrap();
        let ctx_b = ScopedDb::resolve_oidc_scope(
            &app_db,
            t_uuid,
            "user-b",
            &["team-other".to_string()],
            None,
            Some("User B"),
            false,
        )
        .await
        .unwrap();
        let db = ScopedDb::new(app_db.clone(), ctx_a.clone());
        let db_b = ScopedDb::new(app_db.clone(), ctx_b.clone());

        // 1. Contradiction detection: cosine >= 0.90 on same (scope, key) deprecates prior row.
        let v1 = unit_vector_at(0, 1.0);
        let v2_close = two_axis_vector(0, 0.99, 1, 0.14); // cosine ~ 0.990 >= 0.90
        let v3_far = unit_vector_at(2, 1.0); // cosine = 0.0 < 0.90

        let first = db
            .upsert_preference(UpsertPreferenceInput {
                scope_code: Some(ScopeCode::User),
                domain_code: Some(DomainCode::Ea),
                key: "rust.tls_stack".into(),
                title: "TLS stack preference".into(),
                content: "Prefer rustls with ring provider".into(),
                embedding: Some(v1.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(first.superseded_public_ids.is_empty());

        // Orthogonal vector on same key does NOT deprecate first.
        let non_contradictory = db
            .upsert_preference(UpsertPreferenceInput {
                scope_code: Some(ScopeCode::User),
                domain_code: Some(DomainCode::Ea),
                key: "rust.tls_stack".into(),
                title: "TLS root store".into(),
                content: "Bundle webpki-roots certificates".into(),
                embedding: Some(v3_far),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(non_contradictory.superseded_public_ids.is_empty());

        // Cosine >= 0.90 with differing text DOES deprecate `first`!
        let replacement = db
            .upsert_preference(UpsertPreferenceInput {
                scope_code: Some(ScopeCode::User),
                domain_code: Some(DomainCode::Ea),
                key: "rust.tls_stack".into(),
                title: "TLS stack preference".into(),
                content: "Must use rustls with aws-lc-rs and webpki-roots".into(),
                embedding: Some(v2_close.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            replacement.superseded_public_ids,
            vec![first.record.public_id]
        );

        // Verify old row in Postgres has status_code = Deprecated (4) and superseded_by_id set.
        let status_check = db
            .with_tx(|tx| {
                let first_id = first.record.public_id;
                Box::pin(async move {
                    let row = tx
                        .query_one_raw(Statement::from_sql_and_values(
                            sea_orm::DbBackend::Postgres,
                            "SELECT p.status_code, s.public_id AS sup_pub
                             FROM preferences p
                             LEFT JOIN preferences s ON s.id = p.superseded_by_id
                             WHERE p.public_id = $1",
                            [first_id.into()],
                        ))
                        .await
                        .unwrap()
                        .unwrap();
                    let st: i16 = row.try_get("", "status_code").unwrap();
                    let sup: Option<Uuid> = row.try_get("", "sup_pub").unwrap();
                    Ok((st, sup))
                })
            })
            .await
            .unwrap();
        assert_eq!(status_check.0, RecordStatus::Deprecated.as_i16());
        assert_eq!(status_check.1, Some(replacement.record.public_id));

        // 2. Team lesson + TPM rule + EA handoff + EA/TPM tasks.
        let lesson = db
            .create_team_lesson(CreateTeamLessonInput {
                scope_code: Some(ScopeCode::Team),
                domain_code: Some(DomainCode::Tpm),
                lesson_kind: Some(LessonKindCode::Security),
                title: "Never hold sync mutex across await".into(),
                content: "Always drop std::sync::Mutex guards before async calls".into(),
                embedding: Some(two_axis_vector(0, 0.96, 1, 0.28)),
                ..Default::default()
            })
            .await
            .unwrap();

        let _rule = db
            .create_arch_rule(CreateArchRuleInput {
                scope_code: Some(ScopeCode::Workspace),
                domain_code: Some(DomainCode::Architecture),
                severity_code: Some(SeverityCode::Error),
                code: "CUSTOM-NO-CHRONO".into(),
                title: "Use time or jiff instead of chrono".into(),
                description: "Workspace uses time/jiff exclusively for timestamps".into(),
                pattern_glob: "**/*.rs".into(),
                match_expression: r"\bchrono::".into(),
                blocking: true,
                ..Default::default()
            })
            .await
            .unwrap();

        let _handoff = db
            .create_handoff(CreateHandoffInput {
                scope_code: Some(ScopeCode::Workspace),
                from_session_id: "sess-1".into(),
                title: "Continue auth integration".into(),
                summary: "JWKS cache wired; wire tonic interceptor next".into(),
                open_files: vec!["server/crates/auth/src/lib.rs".into()],
                next_steps: vec!["Add OIDC wiremock tests".into()],
                ..Default::default()
            })
            .await
            .unwrap();

        let board = db
            .create_board(CreateBoardInput {
                name: "Core".into(),
                repo: Some("penguintechinc/agentic-assistant".into()),
                ..Default::default()
            })
            .await
            .unwrap();

        let ea_task = db
            .create_task(CreateTaskInput {
                board_public_id: board.public_id,
                title: "EA coordination task".into(),
                domain_code: Some(DomainCode::Ea),
                priority_code: Some(PriorityCode::High),
                touched_paths: vec!["server/crates/db/src/lib.rs".into()],
                ..Default::default()
            })
            .await
            .unwrap();

        let tpm_task = db
            .create_task(CreateTaskInput {
                board_public_id: board.public_id,
                title: "TPM security review".into(),
                domain_code: Some(DomainCode::Security),
                priority_code: Some(PriorityCode::Critical),
                ..Default::default()
            })
            .await
            .unwrap();

        // 3. Knowledge graph 2-hop traversal: e1 -> e2 -> e3, plus hidden e_secret in User(5) of user-b!
        let e1 = db
            .create_entity(CreateEntityInput {
                scope_code: Some(ScopeCode::Workspace),
                kind: "service".into(),
                name: "aa-server".into(),
                summary: "Main gRPC server".into(),
                embedding: Some(v1.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        let e2 = db
            .create_entity(CreateEntityInput {
                scope_code: Some(ScopeCode::Workspace),
                kind: "crate".into(),
                name: "aa-auth".into(),
                summary: "OIDC JWKS verification".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let e3 = db
            .create_entity(CreateEntityInput {
                scope_code: Some(ScopeCode::Workspace),
                kind: "standard".into(),
                name: "aws-lc-rs".into(),
                summary: "Approved crypto backend".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let e_other_user = db_b
            .create_entity(CreateEntityInput {
                scope_code: Some(ScopeCode::User),
                kind: "secret".into(),
                name: "private-user-b".into(),
                summary: "Hidden from user-a".into(),
                ..Default::default()
            })
            .await
            .unwrap();

        db.create_relationship(CreateRelationshipInput {
            scope_code: Some(ScopeCode::Workspace),
            workspace_path: None,
            team_public_id: None,
            from_entity_public_id: e1.public_id,
            to_entity_public_id: e2.public_id,
            relation: "depends_on".into(),
            weight: Some(1.0),
        })
        .await
        .unwrap();
        db.create_relationship(CreateRelationshipInput {
            scope_code: Some(ScopeCode::Workspace),
            workspace_path: None,
            team_public_id: None,
            from_entity_public_id: e2.public_id,
            to_entity_public_id: e3.public_id,
            relation: "uses_crypto".into(),
            weight: Some(0.9),
        })
        .await
        .unwrap();
        // User B cannot even link to User A's private entities if hidden, and User A cannot see User B's entity.
        assert_ne!(e_other_user.public_id, e3.public_id);

        // Recall with EA only: returns EA memories/tasks/handoffs, ZERO arch_rules, ZERO TPM tasks.
        let ea_only = db
            .hybrid_recall(&HybridRecallQuery {
                query_text: "aws-lc-rs aa-server".into(),
                query_embedding: Some(v2_close.clone()),
                modes: ModesConfig {
                    ea: true,
                    tpm: false,
                    dev: true,
                },
                max_graph_hops: 2,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            ea_only
                .memories
                .iter()
                .any(|m| m.public_id == replacement.record.public_id)
        );
        assert!(
            !ea_only
                .memories
                .iter()
                .any(|m| m.public_id == first.record.public_id),
            "deprecated record must not be recalled"
        );
        assert!(!ea_only.pending_handoffs.is_empty());
        assert!(ea_only.active_rules.is_empty());
        assert!(
            ea_only
                .open_tasks
                .iter()
                .any(|t| t.public_id == ea_task.public_id)
        );
        assert!(
            !ea_only
                .open_tasks
                .iter()
                .any(|t| t.public_id == tpm_task.public_id)
        );
        assert!(ea_only.graph_edges.iter().any(|g| g.hop == 1));
        assert!(ea_only.graph_edges.iter().any(|g| g.hop == 2));
        assert!(
            !ea_only
                .graph_edges
                .iter()
                .any(|g| g.to_entity_public_id == e_other_user.public_id)
        );

        // Recall with TPM only: returns TPM lessons/rules/tasks, ZERO handoffs, ZERO EA-only tasks.
        let tpm_only = db
            .hybrid_recall(&HybridRecallQuery {
                query_text: "mutex chrono aws-lc-rs".into(),
                query_embedding: Some(v2_close),
                modes: ModesConfig {
                    ea: false,
                    tpm: true,
                    dev: true,
                },
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            tpm_only
                .memories
                .iter()
                .any(|m| m.public_id == lesson.record.public_id)
        );
        assert!(tpm_only.pending_handoffs.is_empty());
        assert!(!tpm_only.active_rules.is_empty());
        assert!(
            tpm_only
                .open_tasks
                .iter()
                .any(|t| t.public_id == tpm_task.public_id)
        );
        assert!(
            !tpm_only
                .open_tasks
                .iter()
                .any(|t| t.public_id == ea_task.public_id)
        );

        // 4. Exercise remaining Kanban & governance CRUD (notes, doc_watches, packages, proposals).
        let note = db
            .create_task_note(CreateTaskNoteInput {
                task_public_id: ea_task.public_id,
                author: ctx_a.user_public_id.to_string(),
                kind_code: Some(NoteKindCode::Decision),
                content: "Confirmed RLS predicate".into(),
            })
            .await
            .unwrap();
        let notes = db.list_task_notes(ea_task.public_id).await.unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].public_id, note.public_id);

        let watch = db
            .upsert_doc_watch(UpsertDocWatchInput {
                title: "Watch auth".into(),
                doc_path: "docs/AUTH.md".into(),
                watched_code_globs: vec!["server/crates/auth/**".into()],
                expected_section: "## OIDC".into(),
                severity_code: Some(SeverityCode::Warning),
                ..Default::default()
            })
            .await
            .unwrap();
        let dirty = db.touch_doc_watch(watch.public_id, "abc123").await.unwrap();
        assert_eq!(dirty.dirty_touches, 1);
        let clean = db
            .mark_doc_watch_verified(watch.public_id, "doc999", None)
            .await
            .unwrap();
        assert_eq!(clean.dirty_touches, 0);

        let pkg = db
            .create_package(CreatePackageInput {
                scope_code: Some(ScopeCode::Team),
                slug: "rustls-setup".into(),
                name: "Rustls Setup".into(),
                summary: "Standard TLS setup".into(),
                instructions_markdown: "# Use aws-lc-rs".into(),
                trigger_globs: vec!["**/Cargo.toml".into()],
                ..Default::default()
            })
            .await
            .unwrap();
        let pub_pkg = db
            .update_package_status(pkg.public_id, PackageStatusCode::Published)
            .await
            .unwrap();
        assert_eq!(pub_pkg.package_status, PackageStatusCode::Published);

        let prop = db
            .create_rule_proposal(CreateRuleProposalInput {
                scope_code: Some(ScopeCode::Workspace),
                title: "Ban once_cell".into(),
                rationale: "Use std::sync::OnceLock instead".into(),
                proposed_rule_code: "PT-NO-ONCE-CELL".into(),
                proposed_pattern_glob: "**/*.rs".into(),
                proposed_match_expression: r"\bonce_cell::".into(),
                confidence: 0.92,
                ..Default::default()
            })
            .await
            .unwrap();
        let approved = db
            .update_rule_proposal_status(prop.public_id, ProposalStatusCode::Approved)
            .await
            .unwrap();
        assert_eq!(approved.proposal_status, ProposalStatusCode::Approved);

        cleanup_test_tenant(&mig_db, ctx_a.tenant_id).await;
    }
}
