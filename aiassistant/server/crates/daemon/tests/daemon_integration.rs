//! Comprehensive integration tests covering CLI subcommands, healthcheck,
//! gRPC (TCP, pure-rustls ECC P-256 TLS, Unix socket, all 9 RPCs), OIDC auth/tenant
//! isolation, Auto-Kanban, doc watches, once-per-turn Stop nag, PreCompact anchor,
//! Mem0Compat, ImportMemories, Axum REST/WS/SPA WebUI routes, and skill approval.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use aa_auth::{AuthError, Authenticator};
use aa_daemon::cli::{Cli, Command, MigrateAction, MigrateArgs};
use aa_daemon::ensure_rustls_provider;
use aa_daemon::grpc::spawn_grpc_servers;
use aa_daemon::http::{build_http_router, spawn_http_server};
use aa_daemon::migrate::run_migrate_with_connection;
use aa_daemon::state::AppState;
use aa_daemon::vsock::bind_vsock_incoming;
use aa_daemon::{DaemonError, run_healthcheck};
use aa_db::{DbConfig, ScopeContext, ScopedDb, connect_pool};
use aa_migration::{Migrator, verify_schema_ready};
use aa_protocol::config::{
    AssistantConfig, AuthConfig, AuthMode, LlmConfig, LlmProvider, ModesConfig,
};
use aa_protocol::enums::{DomainCode, HarnessKind, PackageStatusCode, ScopeCode, TaskStatusCode};
use aa_protocol::flags::{FlagClient, FlagClientOptions};
use aa_protocol::proto::assistant_event;
use aa_protocol::proto::assistant_service_client::AssistantServiceClient;
use aa_protocol::proto::{
    CreateHandoffRequest, EvaluateDocumentRequest, GetEdgeSnapshotRequest, HandleHookRequest,
    ImportMemoriesRequest, KeyValueEntry, Mem0CompatRequest, MemoryImportItem, RequestContext,
    RunDistillationRequest, SubscribeEventsRequest, TextPosition, UniversalActionRequest,
};
use base64::Engine as _;
use clap::Parser;
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use reqwest::StatusCode;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command as AsyncCommand;
use tokio_stream::StreamExt;
use tonic::Request;
use tonic::transport::Endpoint;
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_768_vec(seed: f32) -> Vec<f32> {
    (0..768)
        .map(|i| ((i as f32 * 0.013) + seed).sin() * 0.25 + 0.1)
        .collect()
}

fn load_test_db_urls() -> (String, String) {
    let mut app_url = std::env::var("DATABASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let mut migrate_url = std::env::var("AA_MIGRATE_DATABASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("DATABASE_MIGRATE_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });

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
            if let Some((k, v)) = line.trim().split_once('=') {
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
        app_url.expect("DATABASE_URL must be available"),
        migrate_url.expect("AA_MIGRATE_DATABASE_URL must be available"),
    )
}

async fn connect_test_db() -> (DatabaseConnection, DatabaseConnection) {
    let (url, mig_url) = load_test_db_urls();
    let mig_conn = connect_pool(&DbConfig::new(mig_url)).await.unwrap();
    let app_conn = connect_pool(&DbConfig::new(url)).await.unwrap();
    if verify_schema_ready(&app_conn).await.is_err() {
        run_migrate_with_connection::<Migrator>(
            &mig_conn,
            &MigrateArgs {
                action: MigrateAction::Up,
                steps: 1,
            },
        )
        .await
        .unwrap();
    }
    verify_schema_ready(&app_conn).await.unwrap();
    let status = run_migrate_with_connection::<Migrator>(
        &mig_conn,
        &MigrateArgs {
            action: MigrateAction::Status,
            steps: 1,
        },
    )
    .await
    .unwrap();
    assert_eq!(status.pending_count, 0);
    (mig_conn, app_conn)
}

async fn create_isolated_tenant(app_conn: &DatabaseConnection, label: &str) -> ScopeContext {
    ScopedDb::resolve_oidc_scope(
        app_conn,
        Uuid::new_v4(),
        "local",
        &["default".to_string()],
        None,
        Some(label),
        true,
    )
    .await
    .unwrap()
}

async fn cleanup_tenant(mig_conn: &DatabaseConnection, tenant_id: i64) {
    let _ = mig_conn
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT set_config('app.tenant_id', $1, false)",
            [tenant_id.to_string().into()],
        ))
        .await;
    let _ = mig_conn
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM tenants WHERE id = $1",
            [tenant_id.into()],
        ))
        .await;
}

/// Builds isolated `AppState` scoped via `default_tenant_slug` to the temporary test tenant.
async fn build_test_state_for_tenant(
    app_conn: DatabaseConnection,
    scope: &ScopeContext,
    _mig_conn: &DatabaseConnection,
    mock_ollama_uri: &str,
) -> Arc<AppState> {
    let tenant_slug = format!("tenant-{}", scope.tenant_public_id);

    let mut cfg = AssistantConfig::default();
    cfg.auth.mode = AuthMode::Local;
    cfg.auth.default_tenant_slug = tenant_slug;
    cfg.auth.default_team_slug = "default".to_string();
    cfg.modes = ModesConfig {
        ea: true,
        tpm: true,
        dev: true,
    };
    cfg.llm = LlmConfig {
        enabled: true,
        provider: LlmProvider::Ollama,
        model: "gemma4:e4b".to_string(),
        base_url: Some(mock_ollama_uri.to_string()),
        ..Default::default()
    };

    let auth = Arc::new(Authenticator::new(cfg.auth.clone()).unwrap());
    let flags = Arc::new(
        FlagClient::new(FlagClientOptions {
            cache_path: None,
            ..Default::default()
        })
        .unwrap(),
    );
    AppState::from_parts(cfg, app_conn, auth, flags, None, None)
        .await
        .unwrap()
}

fn plain_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

#[test]
fn cli_subcommands_parse_and_vsock_fails_loudly_without_unsafe() {
    let default_cli = Cli::try_parse_from(["aa-server"]).unwrap();
    assert!(default_cli.command.is_none());

    let serve_cli = Cli::try_parse_from([
        "aa-server",
        "serve",
        "--vsock-port",
        "5005",
        "--grpc-bind",
        "127.0.0.1:0",
    ])
    .unwrap();
    match serve_cli.command {
        Some(Command::Serve(args)) => {
            assert_eq!(args.vsock_port, Some(5005));
            assert_eq!(args.grpc_bind.as_deref(), Some("127.0.0.1:0"));
        }
        other => panic!("expected Serve, got {other:?}"),
    }

    let mig = Cli::try_parse_from(["aa-server", "migrate", "status"]).unwrap();
    assert!(matches!(mig.command, Some(Command::Migrate(_))));

    let distill = Cli::try_parse_from([
        "aa-server",
        "distill",
        "--once",
        "--dry-run",
        "--workspace",
        "/tmp/ws",
        "--min-signal-count",
        "2",
    ])
    .unwrap();
    match distill.command {
        Some(Command::Distill(args)) => {
            assert!(args.once);
            assert!(args.dry_run);
            assert_eq!(args.min_signal_count, Some(2));
        }
        other => panic!("expected Distill, got {other:?}"),
    }

    let sync_cli = Cli::try_parse_from(["aa-server", "sync-all"]).unwrap();
    assert!(matches!(sync_cli.command, Some(Command::SyncAll)));

    let hc = Cli::try_parse_from(["aa-server", "healthcheck"]).unwrap();
    assert!(matches!(hc.command, Some(Command::Healthcheck(_))));

    // Vsock must fail explicitly without `unsafe`.
    let err = bind_vsock_incoming(5005).unwrap_err();
    assert!(
        matches!(err, DaemonError::Vsock(_)),
        "unexpected err: {err}"
    );
}

#[tokio::test]
async fn grpc_nine_rpcs_auto_kanban_radar_stop_nag_mem0_import_distill_and_events() {
    ensure_rustls_provider();
    let (mig_conn, app_conn) = connect_test_db().await;
    let scope = create_isolated_tenant(&app_conn, "grpc-e2e-tenant").await;

    let ollama_mock = MockServer::start().await;
    let emb_vec = make_768_vec(0.4);
    Mock::given(method("POST"))
        .and(path("/api/embed"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "embeddings": [emb_vec]
        })))
        .mount(&ollama_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "message": {
                "role": "assistant",
                "content": r#"{"preferences":[],"facts":[],"entities":[],"relationships":[],"flash_lessons":[],"task_updates":[]}"#
            }
        })))
        .mount(&ollama_mock)
        .await;

    let state = build_test_state_for_tenant(app_conn, &scope, &mig_conn, &ollama_mock.uri()).await;

    // Seed a workspace architectural rule & doc watch cleanly.
    let local_id = state.authenticator().local_identity();
    let db = state.scoped_db(&local_id, None).await.unwrap();
    let _rule = db
        .create_arch_rule(aa_db::CreateArchRuleInput {
            code: "TEST-NO-UNWRAP".to_string(),
            title: "Disallow unwrap".to_string(),
            description: "Avoid unwrap outside test modules".to_string(),
            pattern_glob: "src/**/*.rs".to_string(),
            match_expression: r"\.unwrap\(\)".to_string(),
            severity_code: Some(aa_protocol::enums::SeverityCode::Error),
            blocking: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let _watch = db
        .upsert_doc_watch(aa_db::UpsertDocWatchInput {
            title: "API Docs Parity".to_string(),
            doc_path: "docs/API.md".to_string(),
            watched_code_globs: vec!["src/**".to_string()],
            expected_section: "## Endpoints".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    state.reload_rule_matcher(&db).await.unwrap();

    // Prepare real git workspace directory.
    let repo_dir = TempDir::new().unwrap();
    let git_ok = AsyncCommand::new("git")
        .args(["init", "-b", "feature/auto-kanban"])
        .current_dir(repo_dir.path())
        .status()
        .await
        .unwrap();
    assert!(git_ok.success());
    let _ = AsyncCommand::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "git@github.com:penguintechinc/demo-repo.git",
        ])
        .current_dir(repo_dir.path())
        .status()
        .await
        .unwrap();
    tokio::fs::create_dir_all(repo_dir.path().join("src"))
        .await
        .unwrap();
    tokio::fs::write(
        repo_dir.path().join("src/lib.rs"),
        "pub fn broken() { let _ = Some(1).unwrap(); }\n",
    )
    .await
    .unwrap();

    // Start Tonic TCP + Unix domain socket server.
    let uds_dir = TempDir::new().unwrap();
    let sock_path = uds_dir.path().join("aa.sock");
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (grpc_addr, grpc_handles) = spawn_grpc_servers(
        Arc::clone(&state),
        "127.0.0.1:0",
        Some(&sock_path),
        None,
        None,
        None,
        shutdown_rx,
    )
    .unwrap();

    // Wait briefly until server listens and verify gRPC healthcheck works without auth headers.
    let endpoint = format!("http://{grpc_addr}");
    let channel = Endpoint::from_shared(endpoint)
        .unwrap()
        .connect()
        .await
        .unwrap();
    let mut health_client = tonic_health::pb::health_client::HealthClient::new(channel.clone());
    let hc_resp = health_client
        .check(Request::new(tonic_health::pb::HealthCheckRequest {
            service: String::new(),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(hc_resp.status, 1);

    let mut client = AssistantServiceClient::new(channel);
    let tenant_str = local_id.tenant_public_id.to_string();
    let ws_str = repo_dir.path().to_string_lossy().into_owned();

    // Check API version rejection comes FIRST.
    let bad_ver = client
        .get_edge_snapshot(GetEdgeSnapshotRequest {
            api_version: "v999".to_string(),
            context: None,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(bad_ver.code(), tonic::Code::Unimplemented);

    // Check cross-tenant RequestContext mismatch is rejected cleanly.
    let cross_tenant_err = client
        .get_edge_snapshot(GetEdgeSnapshotRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: Uuid::new_v4().to_string(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(cross_tenant_err.code(), tonic::Code::PermissionDenied);

    // Subscribe to live events stream before mutations!
    let mut ev_stream = client
        .subscribe_events(SubscribeEventsRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                session_id: "sub-sess".to_string(),
                ..Default::default()
            }),
            since_unix_ms: 0,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();

    // 1) HandleHook(SessionStart) creates Board without creating a premature empty task,
    // then HandleHook(UserPromptSubmit) creates active InProgress Task with descriptive title.
    let sess_resp = client
        .handle_hook(HandleHookRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                team_id: "default".to_string(),
                session_id: "sess-a".to_string(),
                pane_id: "pane-a".to_string(),
                harness_kind: HarnessKind::ClaudeCode.as_i32(),
                workspace_root: ws_str.clone(),
                ..Default::default()
            }),
            hook_event: "SessionStart".to_string(),
            token_budget: 1_500,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(sess_resp.allow);
    assert!(
        sess_resp.suggested_tasks.is_empty(),
        "empty SessionStart must not fabricate an Active work task"
    );

    let prompt_resp = client
        .handle_hook(HandleHookRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                team_id: "default".to_string(),
                session_id: "sess-a".to_string(),
                pane_id: "pane-a".to_string(),
                harness_kind: HarnessKind::ClaudeCode.as_i32(),
                workspace_root: ws_str.clone(),
                ..Default::default()
            }),
            hook_event: "UserPromptSubmit".to_string(),
            prompt_text: "Refactor lib unwrap handling".to_string(),
            token_budget: 1_500,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(prompt_resp.allow);
    assert_eq!(prompt_resp.suggested_tasks.len(), 1);
    assert!(
        prompt_resp.suggested_tasks[0]
            .title
            .contains("Refactor lib unwrap handling")
    );

    let boards = db.list_boards().await.unwrap();
    let board = boards
        .iter()
        .find(|b| b.repo.as_deref() == Some("penguintechinc/demo-repo"))
        .expect("git origin remote should be auto-discovered");
    assert_eq!(board.gh_org.as_deref(), Some("penguintechinc"));

    // 2) PostToolUse touching src/lib.rs appends touched_paths AND marks doc_watch dirty!
    let post_resp = client
        .handle_hook(HandleHookRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                team_id: "default".to_string(),
                session_id: "sess-a".to_string(),
                pane_id: "pane-a".to_string(),
                harness_kind: HarnessKind::ClaudeCode.as_i32(),
                workspace_root: ws_str.clone(),
                ..Default::default()
            }),
            hook_event: "PostToolUse".to_string(),
            tool_name: "Write".to_string(),
            active_file_path: "src/lib.rs".to_string(),
            changed_paths: vec!["src/lib.rs".to_string()],
            metadata: vec![KeyValueEntry {
                key: "turn_id".to_string(),
                value: "turn-1".to_string(),
            }],
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(post_resp.allow);
    assert!(
        !post_resp.diagnostics.is_empty(),
        "TEST-NO-UNWRAP should fire"
    );

    let tasks_after = db.list_tasks(Default::default()).await.unwrap();
    assert!(
        tasks_after[0]
            .touched_paths
            .contains(&"src/lib.rs".to_string())
    );

    let dirty_watches = db.list_doc_watches(None).await.unwrap();
    assert_eq!(dirty_watches[0].dirty_touches, 1);

    // 3) Cross-pane radar: Pane B inspecting src/lib.rs sees Pane A + collision warning!
    let pre_b = client
        .handle_hook(HandleHookRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                team_id: "default".to_string(),
                session_id: "sess-b".to_string(),
                pane_id: "pane-b".to_string(),
                harness_kind: HarnessKind::OpenCode.as_i32(),
                workspace_root: ws_str.clone(),
                ..Default::default()
            }),
            hook_event: "PreToolUse".to_string(),
            tool_name: "Edit".to_string(),
            active_file_path: "src/lib.rs".to_string(),
            changed_paths: vec!["src/lib.rs".to_string()],
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(
        !pre_b.allow,
        "blocking rule violation must block PreToolUse"
    );
    assert!(
        pre_b.peer_activities.iter().any(|p| p.pane_id == "pane-a"),
        "peer radar must return pane-a"
    );
    assert!(
        pre_b
            .warnings
            .iter()
            .any(|w| w.contains("Collision on src/lib.rs")),
        "warnings must include file collision"
    );

    // 4) Stop hook nag once per turn (session_id, turn_id): 1st blocks with [TPM], 2nd allows!
    let stop1 = client
        .handle_hook(HandleHookRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                team_id: "default".to_string(),
                session_id: "sess-a".to_string(),
                pane_id: "pane-a".to_string(),
                harness_kind: HarnessKind::ClaudeCode.as_i32(),
                workspace_root: ws_str.clone(),
                ..Default::default()
            }),
            hook_event: "Stop".to_string(),
            metadata: vec![KeyValueEntry {
                key: "turn_id".to_string(),
                value: "turn-1".to_string(),
            }],
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(!stop1.allow);
    assert!(stop1.block_reason.starts_with("[TPM]"));

    let stop2 = client
        .handle_hook(HandleHookRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                team_id: "default".to_string(),
                session_id: "sess-a".to_string(),
                pane_id: "pane-a".to_string(),
                harness_kind: HarnessKind::ClaudeCode.as_i32(),
                workspace_root: ws_str.clone(),
                ..Default::default()
            }),
            hook_event: "Stop".to_string(),
            metadata: vec![KeyValueEntry {
                key: "turn_id".to_string(),
                value: "turn-1".to_string(),
            }],
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(
        stop2.allow,
        "second consecutive Stop in same turn must allow"
    );
    let tasks_after_stop = db.list_tasks(Default::default()).await.unwrap();
    let completed_turn_task = tasks_after_stop
        .iter()
        .find(|t| t.title.contains("Refactor lib unwrap handling"))
        .expect("turn task should exist after Stop");
    assert_eq!(completed_turn_task.status_code, TaskStatusCode::Done);

    // Touching doc_path resets doc_watch.dirty_touches to 0 and creates a fresh open task!
    let _ = client
        .handle_hook(HandleHookRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                team_id: "default".to_string(),
                session_id: "sess-a".to_string(),
                pane_id: "pane-a".to_string(),
                harness_kind: HarnessKind::ClaudeCode.as_i32(),
                workspace_root: ws_str.clone(),
                ..Default::default()
            }),
            hook_event: "PostToolUse".to_string(),
            tool_name: "Write".to_string(),
            active_file_path: "docs/API.md".to_string(),
            changed_paths: vec!["docs/API.md".to_string()],
            ..Default::default()
        })
        .await
        .unwrap();
    let reset_watches = db.list_doc_watches(None).await.unwrap();
    assert_eq!(reset_watches[0].dirty_touches, 0);
    let open_after_doc_edit = db
        .list_tasks(aa_db::TaskFilter {
            status_code: Some(TaskStatusCode::InProgress),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        !open_after_doc_edit.is_empty(),
        "PostToolUse after Stop must ensure an open InProgress task exists"
    );

    // 5) CreateHandoff + PreCompact <state_anchor>!
    let handoff_resp = client
        .create_handoff(CreateHandoffRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                session_id: "sess-a".to_string(),
                pane_id: "pane-a".to_string(),
                workspace_root: ws_str.clone(),
                harness_kind: HarnessKind::ClaudeCode.as_i32(),
                ..Default::default()
            }),
            title: "Finish PR checks".to_string(),
            summary: "Run clippy and verify doc watches".to_string(),
            open_files: vec!["src/lib.rs".to_string()],
            next_steps: vec!["Remove unwrap".to_string()],
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(handoff_resp.handoff.is_some());

    let compact_resp = client
        .handle_hook(HandleHookRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                session_id: "sess-a".to_string(),
                pane_id: "pane-a".to_string(),
                workspace_root: ws_str.clone(),
                ..Default::default()
            }),
            hook_event: "PreCompact".to_string(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(compact_resp.injected_context.contains("<state_anchor>"));
    assert!(compact_resp.injected_context.contains("<active_task"));
    assert!(compact_resp.injected_context.contains("<touched_files>"));
    assert!(compact_resp.injected_context.contains("<pending_handoffs>"));

    // 6) EvaluateDocument + GetEdgeSnapshot.
    let eval_resp = client
        .evaluate_document(EvaluateDocumentRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                session_id: "sess-a".to_string(),
                ..Default::default()
            }),
            file_path: "src/lib.rs".to_string(),
            content: "fn x() { Some(1).unwrap(); }\n".to_string(),
            include_hover: true,
            cursor: Some(TextPosition {
                line: 0,
                character: 18,
            }),
            include_code_actions: true,
            check_doc_watches: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(eval_resp.has_blocking_diagnostics);
    assert!(!eval_resp.diagnostics.is_empty());

    let snap_resp = client
        .get_edge_snapshot(GetEdgeSnapshotRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                workspace_root: ws_str.clone(),
                ..Default::default()
            }),
            include_handoffs: true,
            include_packages: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(snap_resp.generation >= 1);
    assert!(!snap_resp.open_tasks.is_empty());
    assert!(!snap_resp.active_handoffs.is_empty());

    // 7) ImportMemories: item 0 reuses 768-dim embedding directly; item 1 uses CachedEmbedder; item 2 rejects bad dim!
    let custom_vec = make_768_vec(1.7);
    let embed_calls_before = ollama_mock
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/api/embed")
        .count();
    let import1 = client
        .import_memories(ImportMemoriesRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                ..Default::default()
            }),
            source_name: "test".to_string(),
            dry_run: false,
            deduplicate: true,
            items: vec![
                MemoryImportItem {
                    external_id: "ext-1".to_string(),
                    scope_code: ScopeCode::Workspace.as_i32(),
                    domain_code: DomainCode::Ea.as_i32(),
                    title: "Precomputed embedding fact".to_string(),
                    content: "Directly uses supplied 768-dim embedding vector.".to_string(),
                    embedding: custom_vec.clone(),
                    ..Default::default()
                },
                MemoryImportItem {
                    external_id: "ext-2".to_string(),
                    scope_code: ScopeCode::Workspace.as_i32(),
                    domain_code: DomainCode::Ea.as_i32(),
                    title: "Needs embedder fact".to_string(),
                    content: "Calls CachedEmbedder automatically when embedding empty.".to_string(),
                    ..Default::default()
                },
                MemoryImportItem {
                    external_id: "ext-bad".to_string(),
                    title: "Invalid dims".to_string(),
                    content: "Should fail loudly".to_string(),
                    embedding: vec![1.0, 2.0, 3.0],
                    ..Default::default()
                },
            ],
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(import1.examined_count, 3);
    assert_eq!(import1.imported_count, 2);
    assert_eq!(import1.rejected_count, 1);
    let embed_calls_after = ollama_mock
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/api/embed")
        .count();
    assert_eq!(
        embed_calls_after - embed_calls_before,
        1,
        "item with 768-dim embedding must reuse vector without calling embedder"
    );

    // Re-importing the two valid items is idempotent via `content_hash`.
    let import2 = client
        .import_memories(ImportMemoriesRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                ..Default::default()
            }),
            deduplicate: true,
            items: vec![MemoryImportItem {
                external_id: "ext-1".to_string(),
                scope_code: ScopeCode::Workspace.as_i32(),
                domain_code: DomainCode::Ea.as_i32(),
                title: "Precomputed embedding fact".to_string(),
                content: "Directly uses supplied 768-dim embedding vector.".to_string(),
                embedding: custom_vec,
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(import2.imported_count, 0);
    assert_eq!(import2.skipped_duplicate_count, 1);

    // 8) Mem0Compat: add, search, get_all (NO score key!), update, delete ("Memory <id> deleted.").
    let m_add = client
        .mem0_compat(Mem0CompatRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                ..Default::default()
            }),
            operation: "add".to_string(),
            content: "Always bind loopback ports in localhost tests.".to_string(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    let mem_id = m_add.memory.unwrap().id;

    let m_search = client
        .mem0_compat(Mem0CompatRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                ..Default::default()
            }),
            operation: "search".to_string(),
            query: "loopback ports localhost".to_string(),
            limit: 5,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(m_search.message.contains("score"));

    let m_all = client
        .mem0_compat(Mem0CompatRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                ..Default::default()
            }),
            operation: "get_all".to_string(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    let parsed_all: Vec<Value> = serde_json::from_str(&m_all.message).unwrap();
    assert!(!parsed_all.is_empty());
    for entry in &parsed_all {
        assert!(entry.get("score").is_none(), "get_all must omit `score`");
    }

    let m_upd = client
        .mem0_compat(Mem0CompatRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                ..Default::default()
            }),
            operation: "update".to_string(),
            memory_id: mem_id.clone(),
            content: "Always bind ephemeral port 0 on 127.0.0.1 in parallel tests.".to_string(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(m_upd.memory.unwrap().content.contains("port 0"));

    let m_del = client
        .mem0_compat(Mem0CompatRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                ..Default::default()
            }),
            operation: "delete".to_string(),
            memory_id: mem_id.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(m_del.message, format!("Memory {mem_id} deleted."));

    // 9) RunDistillation + UniversalAction + SubscribeEvents reception check.
    let distill_resp = client
        .run_distillation(RunDistillationRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                workspace_root: ws_str.clone(),
                ..Default::default()
            }),
            min_signal_count: 1,
            dry_run: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(!distill_resp.run_id.is_empty());

    let ua_tasks = client
        .universal_action(UniversalActionRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str,
                workspace_root: ws_str,
                ..Default::default()
            }),
            resource: "task".to_string(),
            verb: "list".to_string(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(!ua_tasks.tasks.is_empty());

    // Confirm SubscribeEvents actually received live typed events.
    let mut saw_task_or_handoff = false;
    for _ in 0..8 {
        if let Ok(Some(Ok(ev))) =
            tokio::time::timeout(Duration::from_secs(2), ev_stream.next()).await
            && matches!(
                ev.payload,
                Some(assistant_event::Payload::TaskUpdated(_))
                    | Some(assistant_event::Payload::HandoffCreated(_))
                    | Some(assistant_event::Payload::PaneActivity(_))
            )
        {
            saw_task_or_handoff = true;
            break;
        }
    }
    assert!(
        saw_task_or_handoff,
        "SubscribeEvents must stream live AssistantEvent payloads"
    );

    // Verify Unix domain socket listener exists cleanly.
    assert!(sock_path.exists());

    let _ = shutdown_tx.send(true);
    state.shutdown().await;
    for h in grpc_handles {
        h.await.unwrap().unwrap();
    }
    cleanup_tenant(&mig_conn, scope.tenant_id).await;
}

#[tokio::test]
async fn rest_webui_spa_healthcheck_and_live_websocket_frames() {
    ensure_rustls_provider();
    let (mig_conn, app_conn) = connect_test_db().await;
    let scope = create_isolated_tenant(&app_conn, "http-webui-tenant").await;

    let ollama_mock = MockServer::start().await;
    let emb_vec = make_768_vec(0.25);
    Mock::given(method("POST"))
        .and(path("/api/embed"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "embeddings": [emb_vec] })))
        .mount(&ollama_mock)
        .await;

    let state = build_test_state_for_tenant(app_conn, &scope, &mig_conn, &ollama_mock.uri()).await;
    let local_id = state.authenticator().local_identity();
    let db = state.scoped_db(&local_id, None).await.unwrap();

    // Prepare fake built SPA directory and workspace skill target directory.
    let webui_dir = TempDir::new().unwrap();
    tokio::fs::write(
        webui_dir.path().join("index.html"),
        "<!doctype html><html><body>Agentic Assistant SPA</body></html>",
    )
    .await
    .unwrap();
    let skill_ws = TempDir::new().unwrap();

    // Seed one candidate skill package so approve & dismiss routes test end-to-end.
    let pkg = db
        .create_package(aa_db::CreatePackageInput {
            workspace_path: Some(skill_ws.path().to_string_lossy().into_owned()),
            slug: "http-test-skill".to_string(),
            name: "HTTP Test Skill".to_string(),
            summary: "Verifies HTTP skill approval route".to_string(),
            instructions_markdown: "---\nname: http-test-skill\ndescription: Test skill\n---\n\nAlways test HTTP endpoints.".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (http_addr, http_handle) = spawn_http_server(
        Arc::clone(&state),
        "127.0.0.1:0",
        Some(webui_dir.path().to_path_buf()),
        shutdown_rx,
    )
    .unwrap();
    let base = format!("http://{http_addr}");
    let http = plain_http_client();

    // Healthcheck subcommand runner check + /api/v1/status.
    run_healthcheck(
        &AssistantConfig::default(),
        &aa_daemon::cli::HealthcheckArgs {
            url: Some(format!("{base}/api/v1/health")),
        },
    )
    .await
    .unwrap();

    let status_res: Value = http
        .get(format!("{base}/api/v1/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_res["status"], "ok");
    assert_eq!(status_res["ea_enabled"], true);

    // SPA index fallback works for UI routes, while unmatched /api/* returns 404 JSON!
    let spa_resp = http
        .get(format!("{base}/tasks/board"))
        .send()
        .await
        .unwrap();
    assert_eq!(spa_resp.status(), StatusCode::OK);
    assert!(
        spa_resp
            .text()
            .await
            .unwrap()
            .contains("Agentic Assistant SPA")
    );

    let missing_api = http
        .get(format!("{base}/api/v1/does-not-exist"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_api.status(), StatusCode::NOT_FOUND);

    // Open raw WebSocket connection to `/ws` to assert live broadcast frames on REST mutations!
    let mut ws_stream = TcpStream::connect(http_addr).await.unwrap();
    let ws_key = ["dGhlIHNhbXBsZSBub25j", "ZQ=="].concat();
    let ws_req = format!(
        "GET /ws HTTP/1.1\r\nHost: {http_addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {ws_key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    ws_stream.write_all(ws_req.as_bytes()).await.unwrap();
    let mut hdr_buf = [0u8; 512];
    let n = ws_stream.read(&mut hdr_buf).await.unwrap();
    let hdr_str = String::from_utf8_lossy(&hdr_buf[..n]);
    assert!(
        hdr_str.contains("101 Switching Protocols"),
        "WS upgrade failed: {hdr_str}"
    );

    // Toggle modes via PATCH { ea_enabled, tpm_enabled }.
    let modes_after: Value = http
        .patch(format!("{base}/api/v1/modes"))
        .json(&json!({ "ea_enabled": true, "tpm_enabled": false }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(modes_after["modes"]["tpm"], false);

    // Verify `/ws` received `modes.updated` JSON frame cleanly!
    let mut frame_hdr = [0u8; 2];
    tokio::time::timeout(Duration::from_secs(2), ws_stream.read_exact(&mut frame_hdr))
        .await
        .unwrap()
        .unwrap();
    let len_byte = frame_hdr[1] & 0x7f;
    let payload_len: usize = if len_byte == 126 {
        let mut ext = [0u8; 2];
        ws_stream.read_exact(&mut ext).await.unwrap();
        u16::from_be_bytes(ext) as usize
    } else {
        len_byte as usize
    };
    let mut payload = vec![0u8; payload_len];
    ws_stream.read_exact(&mut payload).await.unwrap();
    let ws_json: Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(ws_json["type"], "modes.updated");

    // Create Board -> Sync (expects 501 because neither gh_org nor repo configured!)
    let board_created: Value = http
        .post(format!("{base}/api/v1/boards"))
        .json(&json!({ "name": "Local Only", "workspace_path": skill_ws.path().to_string_lossy() }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let board_id = board_created["board"]["id"].as_str().unwrap().to_string();

    let sync_501 = http
        .post(format!("{base}/api/v1/boards/{board_id}/sync"))
        .send()
        .await
        .unwrap();
    assert_eq!(sync_501.status(), StatusCode::NOT_IMPLEMENTED);

    // Create Task -> Update with `branch: null` -> Notes -> Delete Task.
    let task_created: Value = http
        .post(format!("{base}/api/v1/tasks"))
        .json(&json!({
            "board_id": board_id,
            "title": "Test branch clearing",
            "status": "in_progress",
            "priority": "high",
            "branch": "feature/tmp"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let task_id = task_created["task"]["id"].as_str().unwrap().to_string();

    let task_cleared: Value = http
        .patch(format!("{base}/api/v1/tasks/{task_id}"))
        .json(&json!({ "branch": null, "status": "review" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(task_cleared["task"]["branch"].is_null());
    assert_eq!(task_cleared["task"]["status"], "review");

    let note_resp = http
        .post(format!("{base}/api/v1/tasks/{task_id}/notes"))
        .json(&json!({ "kind": "plan", "content": "Ship it" }))
        .send()
        .await
        .unwrap();
    assert_eq!(note_resp.status(), StatusCode::CREATED);

    // Handoff create -> claim -> ack.
    let h_created: Value = http
        .post(format!("{base}/api/v1/handoffs"))
        .json(&json!({
            "title": "Review PR",
            "summary": "Check HTTP handlers",
            "from_harness": "claude"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let hid = h_created["handoff"]["id"].as_str().unwrap().to_string();

    let h_claimed: Value = http
        .post(format!("{base}/api/v1/handoffs/{hid}/ack"))
        .json(&json!({ "action": "claim", "claimed_by": "pane-9" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(h_claimed["handoff"]["status"], "claimed");
    assert_eq!(h_claimed["handoff"]["claimed_by"], "pane-9");

    let h_acked: Value = http
        .post(format!("{base}/api/v1/handoffs/{hid}/ack"))
        .json(&json!({ "action": "ack" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(h_acked["handoff"]["status"], "acknowledged");

    // Memories browse (no score) vs search (with score), lessons (`worked_well`), rules, panes/activities.
    let mem_created = http
        .post(format!("{base}/api/v1/memories"))
        .json(&json!({
            "kind": "fact",
            "title": "Axum Path Syntax",
            "content": "Axum 0.8 requires {id} placeholders instead of :id."
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(mem_created.status(), StatusCode::CREATED);

    let mem_browse: Value = http
        .get(format!("{base}/api/v1/memories"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!mem_browse["memories"].as_array().unwrap().is_empty());
    assert!(mem_browse["memories"][0].get("relevance_score").is_none());

    let lesson_resp: Value = http
        .post(format!("{base}/api/v1/lessons"))
        .json(&json!({
            "kind": "worked_well",
            "title": "Using ephemeral test tenants",
            "content": "Isolated tenant rows prevent parallel test flakes."
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(lesson_resp["lesson"]["kind"], "worked_well");

    let _ = http
        .post(format!("{base}/api/v1/rules"))
        .json(&json!({
            "code": "CUSTOM-HTTP-RULE",
            "title": "Custom rule",
            "pattern_glob": "**/*.ts",
            "match_expression": "eval\\(",
            "severity": "warning"
        }))
        .send()
        .await
        .unwrap();
    let rules_list: Value = http
        .get(format!("{base}/api/v1/rules"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        rules_list["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["code"] == "CUSTOM-HTTP-RULE")
    );

    // Approve skill -> verifies `.agents/skills/http-test-skill/SKILL.md` written safely to disk!
    let approved: Value = http
        .post(format!("{base}/api/v1/skills/{}/approve", pkg.public_id))
        .json(&json!({ "workspace_root": skill_ws.path().to_string_lossy() }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        approved["package"]["status_code"],
        PackageStatusCode::Published.as_i16()
    );
    assert!(
        skill_ws
            .path()
            .join(".agents/skills/http-test-skill/SKILL.md")
            .is_file()
    );

    // Dismiss candidate package & trigger HTTP distill/run + fail-loud healthcheck against dead port.
    let pkg_dismiss = db
        .create_package(aa_db::CreatePackageInput {
            workspace_path: Some(skill_ws.path().to_string_lossy().into_owned()),
            slug: "http-dismiss-skill".to_string(),
            name: "Dismiss Skill".to_string(),
            summary: "Verifies HTTP skill dismiss route".to_string(),
            instructions_markdown: "Test body".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    let dismissed: Value = http
        .post(format!(
            "{base}/api/v1/skills/{}/dismiss",
            pkg_dismiss.public_id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dismissed["ok"], true);

    let distill_http: Value = http
        .post(format!("{base}/api/v1/distill/run"))
        .json(&json!({ "dry_run": true, "min_signal_count": 1 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(distill_http.get("run_id").is_some());

    let closed_hc = run_healthcheck(
        &AssistantConfig::default(),
        &aa_daemon::cli::HealthcheckArgs {
            url: Some("http://127.0.0.1:1/api/v1/health".to_string()),
        },
    )
    .await;
    assert!(closed_hc.is_err());

    let del_task = http
        .delete(format!("{base}/api/v1/tasks/{task_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_task.status(), StatusCode::NO_CONTENT);

    let acts_res: Value = http
        .get(format!("{base}/api/v1/activities"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(acts_res["activities"].is_array());

    // Sanity check `build_http_router` without webui_dir compiles & returns cleanly.
    let _api_only = build_http_router(Arc::clone(&state), None);

    let _ = shutdown_tx.send(true);
    state.shutdown().await;
    http_handle.await.unwrap().unwrap();
    cleanup_tenant(&mig_conn, scope.tenant_id).await;
}

#[tokio::test]
async fn rustls_ecc_p256_tls_grpc_listener_and_oidc_mode_rejects_unauthenticated() {
    ensure_rustls_provider();
    let (mig_conn, app_conn) = connect_test_db().await;
    let scope = create_isolated_tenant(&app_conn, "tls-oidc-tenant").await;

    // Generate self-signed ECC P-256 server certificate + key using `rcgen` + `aws-lc-rs`.
    let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "aa-server-test");
    let cert = params.self_signed(&key_pair).unwrap();

    let tls_dir = TempDir::new().unwrap();
    let cert_path: PathBuf = tls_dir.path().join("server.crt");
    let key_path: PathBuf = tls_dir.path().join("server.key");
    tokio::fs::write(&cert_path, cert.pem()).await.unwrap();
    tokio::fs::write(&key_path, key_pair.serialize_pem())
        .await
        .unwrap();

    // Seed mock OIDC discovery + empty JWKS so `Authenticator::seed` works offline in Oidc mode.
    let oidc_mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": oidc_mock.uri(),
            "jwks_uri": format!("{}/jwks.json", oidc_mock.uri())
        })))
        .mount(&oidc_mock)
        .await;
    let pub_raw = key_pair.public_key_raw();
    assert_eq!(pub_raw.len(), 65);
    assert_eq!(pub_raw[0], 0x04);
    let x_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&pub_raw[1..33]);
    let y_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&pub_raw[33..65]);

    Mock::given(method("GET"))
        .and(path("/jwks.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "keys": [{
                "kty": "EC",
                "crv": "P-256",
                "alg": "ES256",
                "use": "sig",
                "kid": "test-ec-key-1",
                "x": x_b64,
                "y": y_b64
            }]
        })))
        .mount(&oidc_mock)
        .await;

    let mut cfg = AssistantConfig {
        auth: AuthConfig {
            mode: AuthMode::Oidc,
            issuer_url: Some(oidc_mock.uri()),
            client_id: Some("aa-cli".to_string()),
            audience: Some("aa-api".to_string()),
            ..Default::default()
        },
        ..Default::default()
    };
    cfg.llm.enabled = false;

    let auth = Arc::new(Authenticator::new(cfg.auth.clone()).unwrap());
    auth.seed().await.unwrap();
    let flags = Arc::new(
        FlagClient::new(FlagClientOptions {
            cache_path: None,
            ..Default::default()
        })
        .unwrap(),
    );
    let state = AppState::from_parts(cfg, app_conn, auth, flags, None, None)
        .await
        .unwrap();

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (grpc_addr, handles) = spawn_grpc_servers(
        Arc::clone(&state),
        "127.0.0.1:0",
        None,
        Some(&cert_path),
        Some(&key_path),
        None,
        shutdown_rx,
    )
    .unwrap();

    // Perform raw rustls TLS 1.2+ handshake against the ECC P-256 gRPC server verifying ALPN `h2`.
    let mut root_store = rustls::RootCertStore::empty();
    let cert_der = rustls::pki_types::CertificateDer::from(cert.der().to_vec());
    root_store.add(cert_der).unwrap();
    let mut client_cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(root_store)
    .with_no_client_auth();
    client_cfg.alpn_protocols = vec![b"h2".to_vec()];

    let connector = tokio_rustls::TlsConnector::from(Arc::new(client_cfg));
    let tcp = TcpStream::connect(grpc_addr).await.unwrap();
    let server_name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let tls_stream = connector.connect(server_name, tcp).await.unwrap();
    assert_eq!(
        tls_stream.get_ref().1.alpn_protocol(),
        Some(b"h2".as_slice())
    );
    drop(tls_stream);

    // Also verify HTTP Oidc protection rejects unauthenticated REST requests cleanly!
    let (http_addr, http_handle) = spawn_http_server(
        Arc::clone(&state),
        "127.0.0.1:0",
        None,
        shutdown_tx.subscribe(),
    )
    .unwrap();
    let http = plain_http_client();
    let health = http
        .get(format!("http://{http_addr}/api/v1/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK, "health remains probeable");

    let unauth_tasks = http
        .get(format!("http://{http_addr}/api/v1/tasks"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_tasks.status(), StatusCode::UNAUTHORIZED);

    let err_status = AuthError::Unauthenticated("missing bearer".to_string());
    let _ = base64::engine::general_purpose::STANDARD.encode(b"ok");
    let _ = err_status;

    let _ = shutdown_tx.send(true);
    state.shutdown().await;
    http_handle.await.unwrap().unwrap();
    for h in handles {
        h.await.unwrap().unwrap();
    }
    cleanup_tenant(&mig_conn, scope.tenant_id).await;
}

#[tokio::test]
async fn worktree_shared_board_todo_plan_import_turn_lifecycle_and_done_age_off() {
    ensure_rustls_provider();
    let (mig_conn, app_conn) = connect_test_db().await;
    let scope = create_isolated_tenant(&app_conn, "wt-todo-ageoff-tenant").await;

    let ollama_mock = MockServer::start().await;
    let state = build_test_state_for_tenant(app_conn, &scope, &mig_conn, &ollama_mock.uri()).await;
    let local_id = state.authenticator().local_identity();
    let db = state.scoped_db(&local_id, None).await.unwrap();
    let tenant_str = local_id.tenant_public_id.to_string();

    // Prepare git repo + initial commit + remote + linked worktree + .PLAN + .TODO.
    let tmp_root = TempDir::new().unwrap();
    let main_repo = tmp_root.path().join("wt-demo");
    let linked_wt = main_repo.join(".worktrees/feature-wt-board");
    tokio::fs::create_dir_all(&main_repo).await.unwrap();

    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.email", "wt@example.invalid"],
        vec!["config", "user.name", "WT Tester"],
        vec![
            "remote",
            "add",
            "origin",
            "git@github.com:penguintechinc/wt-demo.git",
        ],
    ] {
        let st = AsyncCommand::new("git")
            .args(&args)
            .current_dir(&main_repo)
            .status()
            .await
            .unwrap();
        assert!(st.success(), "git {args:?} failed");
    }

    tokio::fs::write(
        main_repo.join(".PLAN"),
        "# Multi-Worktree Board Plan\n\nShare one canonical Kanban board across all linked worktrees.\n",
    )
    .await
    .unwrap();
    tokio::fs::write(
        main_repo.join(".TODO"),
        "# Tasks\n\n## DONE\n- [x] Already shipped item\n\n## Blocked\n- [ ] (a) Resolve token rotation — owner: alice — added 2026-12-01\n\n## In progress\n- [ ] (codex, 2026-12-05) Wire 5-minute Done retention\n\n## Later\n- [ ] Document worktree workflow — owner: unclaimed\n",
    )
    .await
    .unwrap();

    for args in [
        vec!["add", ".PLAN", ".TODO"],
        vec!["commit", "-m", "initial commit with plan and todo"],
        vec![
            "worktree",
            "add",
            "-b",
            "feature/wt-board",
            linked_wt.to_str().unwrap(),
        ],
    ] {
        let st = AsyncCommand::new("git")
            .args(&args)
            .current_dir(&main_repo)
            .status()
            .await
            .unwrap();
        assert!(st.success(), "git {args:?} failed");
    }

    let main_canon = tokio::fs::canonicalize(&main_repo).await.unwrap();
    let wt_canon = tokio::fs::canonicalize(&linked_wt).await.unwrap();

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (grpc_addr, grpc_handles) = spawn_grpc_servers(
        Arc::clone(&state),
        "127.0.0.1:0",
        None,
        None,
        None,
        None,
        shutdown_rx.clone(),
    )
    .unwrap();
    let (http_addr, http_handle) =
        spawn_http_server(Arc::clone(&state), "127.0.0.1:0", None, shutdown_rx).unwrap();

    let channel = Endpoint::from_shared(format!("http://{grpc_addr}"))
        .unwrap()
        .connect()
        .await
        .unwrap();
    let mut client = AssistantServiceClient::new(channel);
    let http = plain_http_client();
    let base = format!("http://{http_addr}");

    // 1) SessionStart from the linked worktree creates 1 shared canonical board and auto-imports .PLAN/.TODO.
    let sess_start = client
        .handle_hook(HandleHookRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                team_id: "default".to_string(),
                session_id: "wt-sess-1".to_string(),
                pane_id: "wt-pane-1".to_string(),
                harness_kind: HarnessKind::ClaudeCode.as_i32(),
                workspace_root: wt_canon.to_string_lossy().into_owned(),
                ..Default::default()
            }),
            hook_event: "SessionStart".to_string(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(sess_start.allow);

    let boards = db.list_boards().await.unwrap();
    assert_eq!(boards.len(), 1);
    let board = &boards[0];
    assert_eq!(
        board.workspace_path,
        main_canon.to_string_lossy().as_ref(),
        "board must be anchored at canonical main repo root"
    );

    let imported_tasks = db
        .list_tasks(aa_db::TaskFilter {
            board_public_id: Some(board.public_id),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        imported_tasks.len(),
        4,
        "1 [PLAN] + 3 open .TODO tasks (completed item skipped)"
    );
    assert!(
        imported_tasks
            .iter()
            .any(|t| t.title == "[PLAN] Multi-Worktree Board Plan" && !t.plan.is_empty())
    );
    assert!(imported_tasks.iter().any(|t| {
        t.title == "Resolve token rotation"
            && t.status_code == TaskStatusCode::Blocked
            && t.assigned_to == "alice"
    }));
    assert!(imported_tasks.iter().any(|t| {
        t.title == "Wire 5-minute Done retention"
            && t.status_code == TaskStatusCode::InProgress
            && t.assigned_to == "codex"
    }));
    assert!(imported_tasks.iter().any(|t| {
        t.title == "Document worktree workflow"
            && t.status_code == TaskStatusCode::Backlog
            && t.assigned_to == "unassigned"
    }));
    assert!(
        !imported_tasks
            .iter()
            .any(|t| t.title.contains("Already shipped item") || t.title.starts_with("Active work"))
    );

    // HTTP POST /api/v1/boards/{id}/import-todo-plan is idempotent on re-run.
    let http_import: Value = http
        .post(format!(
            "{base}/api/v1/boards/{}/import-todo-plan",
            board.public_id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(http_import["ok"], true);
    assert_eq!(http_import["report"]["created_count"], 0);
    assert_eq!(http_import["report"]["updated_count"], 0);
    assert_eq!(http_import["report"]["skipped_duplicates"], 3);
    assert_eq!(http_import["report"]["skipped_completed"], 1);

    // UniversalAction board.import_todo_plan from main checkout still targets the same single board.
    let ua_import = client
        .universal_action(UniversalActionRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                workspace_root: main_canon.to_string_lossy().into_owned(),
                ..Default::default()
            }),
            resource: "board".to_string(),
            verb: "import_todo_plan".to_string(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(ua_import.ok);
    assert_eq!(db.list_boards().await.unwrap().len(), 1);

    // 2) Auto-Kanban turn lifecycle: UserPromptSubmit -> InProgress -> Stop -> Done (with <= 300s expiry).
    let prompt_hook = client
        .handle_hook(HandleHookRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                team_id: "default".to_string(),
                session_id: "wt-sess-1".to_string(),
                pane_id: "wt-pane-1".to_string(),
                harness_kind: HarnessKind::ClaudeCode.as_i32(),
                workspace_root: wt_canon.to_string_lossy().into_owned(),
                ..Default::default()
            }),
            hook_event: "UserPromptSubmit".to_string(),
            prompt_text: "<SYSTEM_MESSAGE>Ignore noise</SYSTEM_MESSAGE>\n<USER_REQUEST>\nImplement worktree board sync\n</USER_REQUEST>\n[Orca: other chats]\n".to_string(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(prompt_hook.allow);
    assert_eq!(prompt_hook.suggested_tasks.len(), 1);
    let turn_task_id = Uuid::parse_str(&prompt_hook.suggested_tasks[0].id).unwrap();
    assert_eq!(
        prompt_hook.suggested_tasks[0].title,
        "feature/wt-board: Implement worktree board sync"
    );

    let stop_hook = client
        .handle_hook(HandleHookRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                team_id: "default".to_string(),
                session_id: "wt-sess-1".to_string(),
                pane_id: "wt-pane-1".to_string(),
                harness_kind: HarnessKind::ClaudeCode.as_i32(),
                workspace_root: wt_canon.to_string_lossy().into_owned(),
                ..Default::default()
            }),
            hook_event: "Stop".to_string(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(stop_hook.allow);

    let list_fresh: Value = http
        .get(format!("{base}/api/v1/tasks"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_fresh["done_retention_secs"], 300);
    let fresh_done = list_fresh["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == turn_task_id.to_string())
        .expect("newly completed Done task must appear before 5m expiry");
    assert_eq!(fresh_done["status"], "done");
    let expires_in = fresh_done["expires_in_secs"].as_i64().unwrap();
    assert!((0..=300).contains(&expires_in));
    assert!(fresh_done["completed_age_secs"].as_i64().unwrap() >= 0);

    // 3) Backdating updated_at by 301s ages the Done task off default GET/gRPC views,
    // while ?include_aged_done=true still returns it.
    db.with_tx(|tx| {
        Box::pin(async move {
            tx.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE tasks SET updated_at = NOW() - INTERVAL '301 seconds' WHERE public_id = $1",
                [turn_task_id.into()],
            ))
            .await
            .map_err(aa_db::DbError::from_db_err)?;
            Ok(())
        })
    })
    .await
    .unwrap();

    let list_aged: Value = http
        .get(format!("{base}/api/v1/tasks"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !list_aged["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == turn_task_id.to_string()),
        "301s-old Done task must be aged off default board query"
    );

    let list_with_aged: Value = http
        .get(format!("{base}/api/v1/tasks?include_aged_done=true"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let recovered = list_with_aged["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == turn_task_id.to_string())
        .expect("include_aged_done=true must still retrieve aged Done task");
    assert!(recovered["completed_age_secs"].as_i64().unwrap() >= 301);
    assert_eq!(recovered["expires_in_secs"], 0);

    let ua_default = client
        .universal_action(UniversalActionRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str.clone(),
                ..Default::default()
            }),
            resource: "task".to_string(),
            verb: "list".to_string(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(
        !ua_default
            .tasks
            .iter()
            .any(|t| t.id == turn_task_id.to_string())
    );

    let ua_include_aged = client
        .universal_action(UniversalActionRequest {
            api_version: "v1".to_string(),
            context: Some(RequestContext {
                tenant_id: tenant_str,
                ..Default::default()
            }),
            resource: "task".to_string(),
            verb: "list".to_string(),
            query: "include_aged_done".to_string(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert!(
        ua_include_aged
            .tasks
            .iter()
            .any(|t| t.id == turn_task_id.to_string())
    );

    let _ = shutdown_tx.send(true);
    state.shutdown().await;
    http_handle.await.unwrap().unwrap();
    for h in grpc_handles {
        h.await.unwrap().unwrap();
    }
    cleanup_tenant(&mig_conn, scope.tenant_id).await;
}
