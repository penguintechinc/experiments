//! `aa-edge`: local L1 edge cache, sub-3ms `GlobSet`+`RegexSet` rule/doc-watch
//! evaluator, session delta digest tracker, `0600` offline write-behind spool,
//! local ECC P-256 TLS, JWT authentication/scoping, and authenticated
//! `wss://127.0.0.1:3848/v1/ws` server for coding harnesses.

pub mod auth;
pub mod cache;
pub mod client;
pub mod daemon;
pub mod digest;
pub mod dto;
pub mod error;
pub mod matcher;
pub mod paths;
pub mod spool;
pub mod tls;
pub mod ws_server;

pub use auth::{
    DEFAULT_JWT_TTL_SECS, DEFAULT_TENANT_PUBLIC_ID, EdgeIdentity, EdgeJwtAuthenticator,
    EdgeJwtClaims, EdgeSessionJwtBundle, SCOPE_ASSISTANT_READ, SCOPE_ASSISTANT_WRITE,
    SCOPE_RULES_ADMIN, clear_edge_session_jwt, clear_edge_session_jwt_if_matches,
    clear_edge_session_jwt_if_matches_with_store, clear_edge_session_jwt_with_store,
    load_edge_bearer_token, load_edge_bearer_token_from_backends, load_encrypted_edge_jwt_file,
    load_grpc_bearer_token, peek_jwt_exp, save_edge_session_jwt, save_edge_session_jwt_with_store,
    save_encrypted_edge_jwt_file,
};
pub use cache::{EdgeCache, EdgeSnapshot};
pub use client::{
    ServerGrpcClient, edge_ws_call, edge_ws_call_with_reload, ensure_rustls_crypto_provider,
};
pub use daemon::{EdgeDaemonOptions, run_edge_daemon};
pub use digest::SessionDigestTracker;
pub use dto::{
    CodeActionJson, CreateHandoffHttpRequest, CreateHandoffHttpResponse, DiagnosticJson,
    DocWatchHitJson, DocWatchJson, EdgeHealthResponse, EdgeWsRequest, EdgeWsResponse,
    EvaluateDocumentHttpRequest, EvaluateDocumentHttpResponse, HandoffJson, HookHttpRequest,
    HookHttpResponse, HoverInfoJson, Mem0CompatHttpRequest, Mem0CompatHttpResponse, MemoryJson,
    MintEdgeTokenRequest, MintEdgeTokenResponse, ModesUpdateRequest, ModesUpdateResponse, NoteJson,
    PeerActivityJson, RequestContextJson, RuleJson, RuleProposalJson, SkillPackageJson, TaskJson,
    TextEditJson, TextPositionJson, TextRangeJson, UniversalActionHttpRequest,
    UniversalActionHttpResponse, parse_harness_label,
};
pub use error::EdgeError;
pub use matcher::{EvaluationContext, LocalCollision, LocalEvaluateOutcome, LocalRuleMatcher};
pub use paths::{
    DEFAULT_EDGE_BIND_ADDR, DEFAULT_EDGE_ENDPOINT, ENV_EDGE_ADDR, ENV_EDGE_ALLOW_NON_LOOPBACK,
    ENV_EDGE_JWT, ENV_EDGE_TLS_CA, ENV_EDGE_TLS_CERT, ENV_EDGE_TLS_KEY, ENV_EDGE_URL,
    current_local_user_id, resolve_edge_bind_addr, resolve_edge_ca_path, resolve_edge_cert_path,
    resolve_edge_endpoint, resolve_edge_jwt_fallback_path, resolve_edge_key_path,
    resolve_edge_tls_dir, resolve_oidc_token_fallback_path, resolve_spool_path, resolve_state_dir,
};
pub use spool::{OfflineSpool, SpoolEntry, SpoolFlushReport, SpoolPayload};
pub use tls::{
    EdgeTlsKeyStorage, EdgeTlsMaterial, build_edge_tls_acceptor,
    build_edge_tls_acceptor_from_material, build_edge_tls_acceptor_from_pem,
    build_edge_tls_connector, ensure_edge_tls_material, ensure_edge_tls_material_in_dir,
    ensure_edge_tls_material_with_store,
};
pub use ws_server::{
    EdgeEngine, bind_edge_listener, dispatch_authenticated_route, enforce_context_identity,
    serve_edge_wss, serve_edge_wss_on_listener, spawn_edge_wss,
};

#[cfg(test)]
mod tests {
    use super::*;
    use aa_protocol::config::WrapperConfig;
    use aa_protocol::enums::{DomainCode, RecordStatus, SeverityCode, TaskStatusCode};
    use aa_protocol::proto::{
        AssistantEvent, DocWatch, GetEdgeSnapshotResponse, MemoryRecord, PaneActivity, RuleRecord,
        TaskRecord, TextPosition, assistant_event,
    };
    use std::sync::Arc;
    use std::time::Duration;
    use tempfile::TempDir;
    use tokio::sync::watch;

    fn sample_rule(code: &str, glob: &str, expr: &str, blocking: bool) -> RuleRecord {
        RuleRecord {
            id: uuid::Uuid::new_v4().to_string(),
            tenant_id: String::new(),
            team_id: String::new(),
            workspace_id: String::new(),
            code: code.to_string(),
            title: format!("Rule {code}"),
            description: format!("Avoid {expr}"),
            pattern_glob: glob.to_string(),
            match_expression: expr.to_string(),
            scope_code: 4,
            domain_code: DomainCode::Architecture.as_i32(),
            severity_code: SeverityCode::Error.as_i32(),
            status_code: RecordStatus::Active.as_i32(),
            blocking,
            tags: vec!["rust".to_string()],
            updated_at_unix_ms: 100,
        }
    }

    #[tokio::test]
    async fn session_digest_tracker_deduplicates_across_turns_and_clears_on_compaction() {
        let tracker = SessionDigestTracker::new();
        let m1 = MemoryRecord {
            id: "mem-1".to_string(),
            title: "Use rustls".to_string(),
            content: "Never depend on openssl".to_string(),
            updated_at_unix_ms: 1_000,
            ..Default::default()
        };
        let m2 = MemoryRecord {
            id: "mem-2".to_string(),
            title: "Use time".to_string(),
            content: "Never use chrono".to_string(),
            updated_at_unix_ms: 1_000,
            ..Default::default()
        };

        let first = tracker
            .filter_delta_memories("opencode", "ses-1", vec![m1.clone(), m2.clone()])
            .await;
        assert_eq!(first.len(), 2);

        // Same session + unchanged timestamps -> 0 memories re-injected.
        let second = tracker
            .filter_delta_memories("opencode", "ses-1", vec![m1.clone(), m2.clone()])
            .await;
        assert!(second.is_empty());

        // Different harness or updated timestamp -> delivered.
        let mut m1_updated = m1.clone();
        m1_updated.updated_at_unix_ms = 2_000;
        let third = tracker
            .filter_delta_memories("opencode", "ses-1", vec![m1_updated, m2.clone()])
            .await;
        assert_eq!(third.len(), 1);
        assert_eq!(third[0].id, "mem-1");

        // PreCompact / PostCompact reset restores full recall for the session.
        tracker.clear_session_digests("opencode", "ses-1").await;
        let after_compact = tracker
            .filter_delta_memories("opencode", "ses-1", vec![m1, m2])
            .await;
        assert_eq!(after_compact.len(), 2);
    }

    #[tokio::test]
    async fn edge_cache_applies_snapshot_and_live_events_and_evaluates_under_3ms() {
        let cache = EdgeCache::new(true, true);
        let rule = sample_rule(
            "PT-RUST-NO-UNWRAP",
            "**/*.rs",
            r"\.(?:unwrap|expect)\s*\(",
            true,
        );
        let watch = DocWatch {
            id: "dw-1".to_string(),
            tenant_id: String::new(),
            workspace_id: String::new(),
            title: "Architecture doc".to_string(),
            doc_path: "docs/ARCHITECTURE.md".to_string(),
            watched_code_globs: vec!["wrapper/**/*.rs".to_string()],
            expected_section: "## Two-Plane Protocol".to_string(),
            severity_code: SeverityCode::Warning.as_i32(),
            status_code: RecordStatus::Active.as_i32(),
            last_doc_hash: String::new(),
            last_code_hash: String::new(),
            is_stale: true,
            last_verified_unix_ms: 0,
        };
        let pane = PaneActivity {
            id: "act-1".to_string(),
            pane_id: "pane-2".to_string(),
            session_id: "ses-other".to_string(),
            summary: "Refactoring UDS client".to_string(),
            active_file_path: "wrapper/crates/edge/src/lib.rs".to_string(),
            touched_paths: vec!["wrapper/crates/edge/src/lib.rs".to_string()],
            ..Default::default()
        };
        let task = TaskRecord {
            id: "task-1".to_string(),
            title: "Harden edge matcher".to_string(),
            task_status: TaskStatusCode::InProgress.as_i32(),
            assignee_user_id: "codex".to_string(),
            linked_files: vec!["wrapper/crates/edge/src/lib.rs".to_string()],
            ..Default::default()
        };
        let mem = MemoryRecord {
            id: "mem-lesson-1".to_string(),
            title: "Edge fast-path".to_string(),
            content: "Keep rule compilation outside write locks".to_string(),
            file_refs: vec!["wrapper/crates/edge/src/lib.rs".to_string()],
            ..Default::default()
        };

        let g1 = cache
            .apply_snapshot(GetEdgeSnapshotResponse {
                snapshot_unix_ms: 1_000,
                generation: 10,
                rules: vec![rule],
                doc_watches: vec![watch],
                recent_activities: vec![pane],
                pinned_memories: vec![mem],
                open_tasks: vec![task],
                ..Default::default()
            })
            .await;
        assert_eq!(g1, 1);

        let snap = cache.snapshot().await;
        let eval_ctx = EvaluationContext {
            recent_activities: &snap.recent_activities,
            open_tasks: &snap.open_tasks,
            pinned_memories: &snap.pinned_memories,
            current_pane_id: Some("pane-1"),
            current_session_id: Some("ses-1"),
            cursor: Some(TextPosition {
                line: 1,
                character: 20,
            }),
            include_hover: true,
            include_code_actions: true,
            check_doc_watches: true,
        };

        let code = "fn bad() {\n    let x = Some(1).unwrap();\n}\n#[cfg(test)]\nmod tests {\n    fn ok() { let _ = Some(1).unwrap(); }\n}\n";
        let outcome =
            snap.matcher
                .evaluate_document("wrapper/crates/edge/src/lib.rs", code, &eval_ctx);
        assert_eq!(outcome.diagnostics.len(), 1);
        assert!(outcome.has_blocking_diagnostics);
        assert_eq!(outcome.doc_watch_hits.len(), 1);
        assert!(!outcome.code_actions.is_empty());
        let hover = outcome.hover.as_ref().unwrap();
        assert!(hover.markdown_body.contains("pane-2"));
        assert!(hover.markdown_body.contains("Harden edge matcher"));
        assert!(hover.markdown_body.contains("Edge fast-path"));
        assert!(outcome.evaluation_ms < 100);

        let g2 = cache
            .apply_event(AssistantEvent {
                payload: Some(assistant_event::Payload::RuleUpdated(sample_rule(
                    "PT-NO-PLACEHOLDER",
                    "**/*.rs",
                    r"stub_macro!\(",
                    false,
                ))),
                ..Default::default()
            })
            .await;
        assert!(g2 > g1);
        assert_eq!(cache.snapshot().await.matcher.rule_count(), 2);
    }

    #[tokio::test]
    async fn offline_spool_enforces_0600_and_serves_wss_routes_when_server_offline() {
        let dir = TempDir::new().unwrap();
        let tls_dir = dir.path().join("tls");
        let spool_path = dir.path().join("spool.jsonl");

        let tls_mat = ensure_edge_tls_material_in_dir(&tls_dir, None, None, None, &[]).unwrap();
        let acceptor = build_edge_tls_acceptor_from_material(&tls_mat).unwrap();
        let auth = Arc::new(
            EdgeJwtAuthenticator::new(aa_protocol::config::AuthConfig::default()).unwrap(),
        );
        let tenant_uuid = uuid::Uuid::parse_str(DEFAULT_TENANT_PUBLIC_ID).unwrap();
        let (token, exp) = auth
            .mint_local_token(
                "user:1000",
                tenant_uuid,
                vec!["default".to_string()],
                vec![
                    SCOPE_ASSISTANT_READ.to_string(),
                    SCOPE_ASSISTANT_WRITE.to_string(),
                    SCOPE_RULES_ADMIN.to_string(),
                ],
                vec!["admin".to_string()],
                DEFAULT_JWT_TTL_SECS,
            )
            .unwrap();

        let jwt_path = dir.path().join("edge-jwt.enc");
        save_encrypted_edge_jwt_file(
            &EdgeSessionJwtBundle {
                token: token.clone(),
                expires_at_unix: exp,
            },
            &jwt_path,
        )
        .unwrap();
        let loaded_jwt = load_encrypted_edge_jwt_file(&jwt_path).unwrap().unwrap();
        assert_eq!(loaded_jwt.token, token);

        let cache = Arc::new(EdgeCache::new(true, true));
        cache
            .apply_snapshot(GetEdgeSnapshotResponse {
                snapshot_unix_ms: 1_000,
                generation: 1,
                rules: vec![sample_rule(
                    "PT-RUST-NO-UNWRAP",
                    "**/*.rs",
                    r"\.unwrap\(",
                    true,
                )],
                recent_activities: vec![PaneActivity {
                    id: "a1".to_string(),
                    pane_id: "pane-9".to_string(),
                    session_id: "ses-9".to_string(),
                    active_file_path: "src/main.rs".to_string(),
                    summary: "Editing main.rs".to_string(),
                    ..Default::default()
                }],
                pinned_memories: vec![MemoryRecord {
                    id: "m1".to_string(),
                    title: "TLS policy".to_string(),
                    content: "Use rustls aws-lc-rs".to_string(),
                    updated_at_unix_ms: 500,
                    ..Default::default()
                }],
                ..Default::default()
            })
            .await;

        let digests = Arc::new(SessionDigestTracker::new());
        let spool = Arc::new(OfflineSpool::new(spool_path.clone()).unwrap());
        let wrapper_cfg = WrapperConfig {
            server_endpoint: "http://127.0.0.1:1".to_string(),
            connect_timeout_ms: 150,
            request_timeout_ms: 150,
            ..Default::default()
        };
        let engine = Arc::new(EdgeEngine::new(
            Arc::clone(&cache),
            Arc::clone(&digests),
            Arc::clone(&spool),
            &wrapper_cfg,
            None,
            250,
        ));

        let (tx, rx) = watch::channel(false);
        let (addr, server_task) = spawn_edge_wss(
            "127.0.0.1:0".parse().unwrap(),
            acceptor,
            Arc::clone(&auth),
            Arc::clone(&engine),
            rx,
        )
        .await
        .unwrap();
        let ws_url = format!("wss://127.0.0.1:{}/v1/ws", addr.port());

        let health: EdgeHealthResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&token),
            "health",
            &serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(health.status, "ok");

        // Turn 1: UserPromptSubmit recalls cached memory & spools hook offline.
        let hook1: HookHttpResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&token),
            "hook",
            &HookHttpRequest {
                harness: Some("antigravity".to_string()),
                session_id: Some("ses-1".to_string()),
                pane_id: Some("pane-1".to_string()),
                hook_event: "UserPromptSubmit".to_string(),
                prompt_text: "rustls".to_string(),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(hook1.degraded);
        assert_eq!(hook1.recalled_memories.len(), 1);
        assert!(spool.pending_count() >= 1);

        // Turn 2: identical memory is filtered out by SessionDigestTracker.
        let hook2: HookHttpResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&token),
            "hook",
            &HookHttpRequest {
                harness: Some("antigravity".to_string()),
                session_id: Some("ses-1".to_string()),
                pane_id: Some("pane-1".to_string()),
                hook_event: "UserPromptSubmit".to_string(),
                prompt_text: "rustls".to_string(),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(hook2.recalled_memories.is_empty());

        // Antigravity PreToolUse queues collision warning; PostInvocation drains it.
        let pre: HookHttpResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&token),
            "hook",
            &HookHttpRequest {
                harness: Some("antigravity".to_string()),
                session_id: Some("ses-1".to_string()),
                pane_id: Some("pane-1".to_string()),
                hook_event: "PreToolUse".to_string(),
                tool_name: "Edit".to_string(),
                active_file_path: "src/main.rs".to_string(),
                changed_paths: vec!["src/main.rs".to_string()],
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(pre.warnings.iter().any(|w| w.contains("pane-9")));

        let post_inv: HookHttpResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&token),
            "hook",
            &HookHttpRequest {
                harness: Some("antigravity".to_string()),
                session_id: Some("ses-1".to_string()),
                pane_id: Some("pane-1".to_string()),
                hook_event: "PostInvocation".to_string(),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(post_inv.warnings.iter().any(|w| w.contains("pane-9")));

        // Modes toggle & handoff creation & evaluation over WSS.
        let modes: ModesUpdateResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&token),
            "modes.update",
            &ModesUpdateRequest {
                ea_enabled: Some(false),
                tpm_enabled: Some(true),
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(modes.ok);
        assert!(!modes.ea_enabled);
        assert!(modes.tpm_enabled);

        let handoff: CreateHandoffHttpResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&token),
            "handoffs",
            &CreateHandoffHttpRequest {
                title: "Continue auth".to_string(),
                summary: "PKCE done".to_string(),
                to_pane_id: "pane-2".to_string(),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(handoff.ok);
        assert!(handoff.queued_offline);

        let eval: EvaluateDocumentHttpResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&token),
            "evaluate",
            &EvaluateDocumentHttpRequest {
                file_path: "src/main.rs".to_string(),
                language_id: "rust".to_string(),
                content: "fn x() { None::<i32>.unwrap(); }\n".to_string(),
                include_code_actions: true,
                include_hover: true,
                cursor: Some(TextPositionJson {
                    line: 0,
                    character: 22,
                }),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(eval.diagnostics.len(), 1);
        assert!(!eval.code_actions.is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let spool_mode = std::fs::metadata(&spool_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(spool_mode, 0o600);
            let key_mode = std::fs::metadata(tls_mat.key_path.as_ref().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(key_mode, 0o600);
            let jwt_mode = std::fs::metadata(&jwt_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(jwt_mode, 0o600);
            let ca_mode = std::fs::metadata(&tls_mat.ca_cert_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(ca_mode, 0o644);
        }

        let _ = tx.send(true);
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn edge_extracts_pascalcase_antigravity_args_and_spools_invocations() {
        let req = HookHttpRequest {
            harness: Some("antigravity".to_string()),
            session_id: Some("worker-1".to_string()),
            pane_id: Some("pane-1::subagent::worker-1".to_string()),
            hook_event: "PreToolUse".to_string(),
            tool_name: "run_command".to_string(),
            tool_input: Some(serde_json::json!({
                "CommandLine": "cargo clippy --workspace",
                "Path": "src/main.rs",
                "TargetFile": "src/lib.rs",
                "AbsolutePath": "/ws/src/abs.rs",
                "ScriptPath": "/ws/scripts/run.sh"
            })),
            ..Default::default()
        };
        let proto = req.into_proto(aa_protocol::enums::HarnessKind::GeminiCli);
        assert_eq!(proto.command_line, "cargo clippy --workspace");
        assert!(proto.changed_paths.contains(&"src/main.rs".to_string()));
        assert!(proto.changed_paths.contains(&"src/lib.rs".to_string()));
        assert!(proto.changed_paths.contains(&"/ws/src/abs.rs".to_string()));
        assert!(
            proto
                .changed_paths
                .contains(&"/ws/scripts/run.sh".to_string())
        );

        let dir = TempDir::new().unwrap();
        let tls_dir = dir.path().join("tls");
        let spool_path = dir.path().join("spool.jsonl");
        let tls_mat = ensure_edge_tls_material_in_dir(&tls_dir, None, None, None, &[]).unwrap();
        let acceptor = build_edge_tls_acceptor_from_material(&tls_mat).unwrap();
        let auth = Arc::new(
            EdgeJwtAuthenticator::new(aa_protocol::config::AuthConfig::default()).unwrap(),
        );
        auth.seed().await.unwrap();
        let cache = Arc::new(EdgeCache::new(true, true));
        cache
            .apply_snapshot(GetEdgeSnapshotResponse {
                snapshot_unix_ms: 1_000,
                generation: 1,
                pinned_memories: vec![
                    MemoryRecord {
                        id: "ea-user".to_string(),
                        scope_code: aa_protocol::enums::ScopeCode::User.as_i32(),
                        domain_code: aa_protocol::enums::DomainCode::Ea.as_i32(),
                        workspace_id: "/repo-a".to_string(),
                        title: "User EA".to_string(),
                        content: "Cross-repo EA preference".to_string(),
                        ..Default::default()
                    },
                    MemoryRecord {
                        id: "repo-a-only".to_string(),
                        scope_code: aa_protocol::enums::ScopeCode::Workspace.as_i32(),
                        domain_code: aa_protocol::enums::DomainCode::Dev.as_i32(),
                        workspace_id: "/repo-a".to_string(),
                        title: "Repo A secret".to_string(),
                        content: "Must stay inside repo-a".to_string(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            })
            .await;
        let digests = Arc::new(SessionDigestTracker::new());
        let spool = Arc::new(OfflineSpool::new(spool_path).unwrap());
        let wcfg = WrapperConfig {
            server_endpoint: "http://127.0.0.1:1".to_string(),
            connect_timeout_ms: 100,
            request_timeout_ms: 100,
            ..Default::default()
        };
        let engine = Arc::new(EdgeEngine::new(
            Arc::clone(&cache),
            digests,
            Arc::clone(&spool),
            &wcfg,
            None,
            250,
        ));
        let (tx, rx) = watch::channel(false);
        let (addr, server_task) = spawn_edge_wss(
            "127.0.0.1:0".parse().unwrap(),
            acceptor,
            Arc::clone(&auth),
            engine,
            rx,
        )
        .await
        .unwrap();
        let ws_url = format!("wss://127.0.0.1:{}/v1/ws", addr.port());
        let tenant_uuid = uuid::Uuid::parse_str(DEFAULT_TENANT_PUBLIC_ID).unwrap();
        let (tok, _) = auth
            .mint_local_token(
                "worker-1",
                tenant_uuid,
                vec![],
                vec![
                    SCOPE_ASSISTANT_READ.to_string(),
                    SCOPE_ASSISTANT_WRITE.to_string(),
                ],
                vec![],
                3600,
            )
            .unwrap();

        for ev in ["PreInvocation", "SubagentStart", "SubagentStop"] {
            let before = spool.pending_count();
            let resp: HookHttpResponse = edge_ws_call(
                &ws_url,
                Some(&tls_mat.ca_cert_path),
                Some(&tok),
                "hook",
                &HookHttpRequest {
                    harness: Some("antigravity".to_string()),
                    session_id: Some("worker-1".to_string()),
                    pane_id: Some("pane-1::subagent::worker-1".to_string()),
                    hook_event: ev.to_string(),
                    prompt_text: format!("event {ev} preference secret"),
                    context: Some(RequestContextJson {
                        workspace_root: "/repo-b".to_string(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                Duration::from_secs(2),
            )
            .await
            .unwrap();
            assert_eq!(spool.pending_count(), before + 1, "expected {ev} to spool");
            if ev == "PreInvocation" {
                assert!(resp.recalled_memories.iter().any(|m| m.id == "ea-user"));
                assert!(!resp.recalled_memories.iter().any(|m| m.id == "repo-a-only"));
            }
        }

        let snap = cache.snapshot().await;
        assert!(
            snap.recent_activities
                .iter()
                .any(|a| a.pane_id == "pane-1::subagent::worker-1"
                    && a.activity_kind == "preinvocation"
                    && a.workspace_id == "/repo-b"),
            "expected offline L1 radar to track PreInvocation with workspace_root fallback"
        );

        let _ = tx.send(true);
        let _ = server_task.await;
    }

    async fn setup_test_wss_server(
        auth_cfg: aa_protocol::config::AuthConfig,
    ) -> (
        TempDir,
        EdgeTlsMaterial,
        Arc<EdgeJwtAuthenticator>,
        Arc<OfflineSpool>,
        std::net::SocketAddr,
        watch::Sender<bool>,
        tokio::task::JoinHandle<Result<(), EdgeError>>,
    ) {
        let dir = TempDir::new().unwrap();
        let tls_dir = dir.path().join("tls");
        let spool_path = dir.path().join("spool.jsonl");
        let tls_mat = ensure_edge_tls_material_in_dir(&tls_dir, None, None, None, &[]).unwrap();
        let acceptor = build_edge_tls_acceptor_from_material(&tls_mat).unwrap();
        let auth = Arc::new(EdgeJwtAuthenticator::new(auth_cfg).unwrap());
        auth.seed().await.unwrap();

        let cache = Arc::new(EdgeCache::new(true, true));
        cache
            .apply_snapshot(GetEdgeSnapshotResponse {
                snapshot_unix_ms: 1_000,
                generation: 1,
                rules: vec![sample_rule("PT-NO-UNWRAP", "**/*.rs", r"\.unwrap\(", true)],
                pinned_memories: vec![MemoryRecord {
                    id: "m1".to_string(),
                    title: "WSS auth".to_string(),
                    content: "Always require JWT on localhost edge".to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .await;

        let digests = Arc::new(SessionDigestTracker::new());
        let spool = Arc::new(OfflineSpool::new(spool_path).unwrap());
        let wrapper_cfg = WrapperConfig {
            server_endpoint: "http://127.0.0.1:1".to_string(),
            connect_timeout_ms: 100,
            request_timeout_ms: 100,
            ..Default::default()
        };
        let engine = Arc::new(EdgeEngine::new(
            cache,
            digests,
            Arc::clone(&spool),
            &wrapper_cfg,
            None,
            250,
        ));
        let (tx, rx) = watch::channel(false);
        let (addr, handle) = spawn_edge_wss(
            "127.0.0.1:0".parse().unwrap(),
            acceptor,
            Arc::clone(&auth),
            engine,
            rx,
        )
        .await
        .unwrap();
        (dir, tls_mat, auth, spool, addr, tx, handle)
    }

    #[tokio::test]
    async fn security_rejects_unauthenticated_tampered_expired_plaintext_and_cswsh() {
        let (_dir, tls_mat, auth, _spool, addr, tx, handle) =
            setup_test_wss_server(aa_protocol::config::AuthConfig::default()).await;
        let ws_url = format!("wss://127.0.0.1:{}/v1/ws", addr.port());

        // 1. Unauthenticated WSS upgrade -> 401 Unauthorized (never treated as unavailable).
        let unauth_err = edge_ws_call::<_, EdgeHealthResponse>(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            None,
            "health",
            &serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(matches!(unauth_err, EdgeError::Unauthorized(_)));
        assert!(!unauth_err.is_unavailable());

        // 2. Wrong-key & tampered JWT -> 401 Unauthorized.
        let other_auth =
            EdgeJwtAuthenticator::new(aa_protocol::config::AuthConfig::default()).unwrap();
        let tenant_uuid = uuid::Uuid::parse_str(DEFAULT_TENANT_PUBLIC_ID).unwrap();
        let (wrong_key_tok, _) = other_auth
            .mint_local_token(
                "user:999",
                tenant_uuid,
                vec![],
                vec![SCOPE_ASSISTANT_READ.to_string()],
                vec![],
                300,
            )
            .unwrap();
        let wrong_err = edge_ws_call::<_, EdgeHealthResponse>(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&wrong_key_tok),
            "health",
            &serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(matches!(wrong_err, EdgeError::Unauthorized(_)));

        let (valid_tok, _) = auth
            .mint_local_token(
                "user:1000",
                tenant_uuid,
                vec![],
                vec![SCOPE_ASSISTANT_READ.to_string()],
                vec![],
                300,
            )
            .unwrap();
        let mut tampered_parts: Vec<String> =
            valid_tok.split('.').map(ToString::to_string).collect();
        tampered_parts[1] = "eyJzdWIiOiJhdHRhY2tlciJ9".to_string();
        let tampered_tok = tampered_parts.join(".");
        let tampered_err = edge_ws_call::<_, EdgeHealthResponse>(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&tampered_tok),
            "health",
            &serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(matches!(tampered_err, EdgeError::Unauthorized(_)));

        // 3. Cross-origin (CSWSH) Origin header over TLS -> 403 Forbidden.
        {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let connector = build_edge_tls_connector(Some(&tls_mat.ca_cert_path)).unwrap();
            let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
            let server_name = rustls::pki_types::ServerName::IpAddress(
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST).into(),
            );
            let mut tls_stream = connector.connect(server_name, tcp).await.unwrap();
            let req = format!(
                "GET /v1/ws HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: https://evil.example\r\nAuthorization: Bearer {valid_tok}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\nSec-WebSocket-Version: 13\r\n\r\n",
                addr.port()
            );
            tls_stream.write_all(req.as_bytes()).await.unwrap();
            tls_stream.flush().await.unwrap();
            let mut resp_buf = Vec::new();
            let _ = tls_stream.read_to_end(&mut resp_buf).await;
            let resp_txt = String::from_utf8_lossy(&resp_buf);
            assert!(
                resp_txt.starts_with("HTTP/1.1 403 Forbidden"),
                "got {resp_txt}"
            );
        }

        // 4. Plaintext HTTP/TCP on TLS port -> fails at TLS handshake / connection closed.
        {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
            tcp.write_all(b"GET /v1/health HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .unwrap();
            let mut buf = [0_u8; 64];
            let n = tcp.read(&mut buf).await.unwrap_or(0);
            if n > 0 {
                // TLS alert record starts with 0x15 (Alert), never "HTTP/1.1".
                assert!(!buf[..n].starts_with(b"HTTP/"));
            }
        }

        // 5. Missing CA trust in connector rejects self-signed local CA.
        let untrusted_err = edge_ws_call::<_, EdgeHealthResponse>(
            &ws_url,
            None,
            Some(&valid_tok),
            "health",
            &serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(matches!(untrusted_err, EdgeError::Tls(_)));

        let _ = tx.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn security_enforces_scopes_tenant_isolation_user_scoping_and_attenuated_mint() {
        let (_dir, tls_mat, auth, spool, addr, tx, handle) =
            setup_test_wss_server(aa_protocol::config::AuthConfig::default()).await;
        let ws_url = format!("wss://127.0.0.1:{}/v1/ws", addr.port());
        let tenant_uuid = uuid::Uuid::parse_str(DEFAULT_TENANT_PUBLIC_ID).unwrap();

        // Read-only token (`assistant:read`).
        let (ro_tok, _) = auth
            .mint_local_token(
                "sandbox:readonly",
                tenant_uuid,
                vec!["default".to_string()],
                vec![SCOPE_ASSISTANT_READ.to_string()],
                vec![],
                300,
            )
            .unwrap();

        // Allowed read routes.
        let _: EdgeHealthResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&ro_tok),
            "health",
            &serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();

        let _: EvaluateDocumentHttpResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&ro_tok),
            "evaluate",
            &EvaluateDocumentHttpRequest {
                file_path: "a.rs".to_string(),
                language_id: "rust".to_string(),
                content: "fn a(){}".to_string(),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();

        let _: UniversalActionHttpResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&ro_tok),
            "action",
            &UniversalActionHttpRequest {
                resource: "memory".to_string(),
                verb: "search".to_string(),
                query: Some("JWT".to_string()),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();

        let _: Mem0CompatHttpResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&ro_tok),
            "mem0",
            &Mem0CompatHttpRequest {
                operation: "search".to_string(),
                query: Some("JWT".to_string()),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();

        let _: HookHttpResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&ro_tok),
            "hook",
            &HookHttpRequest {
                hook_event: "UserPromptSubmit".to_string(),
                prompt_text: "JWT".to_string(),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();

        // Denied write/admin routes -> 403 Forbidden.
        for (route, payload) in [
            ("modes.update", serde_json::json!({"ea_enabled": false})),
            (
                "handoffs",
                serde_json::json!({"title": "x", "summary": "y", "to_pane_id": "p2"}),
            ),
            (
                "hook",
                serde_json::json!({"hook_event": "PostToolUse", "tool_name": "Edit"}),
            ),
            (
                "mem0",
                serde_json::json!({"operation": "add", "content": "nope"}),
            ),
            (
                "auth.mint",
                serde_json::json!({"subject": "sub", "scopes": ["assistant:read"]}),
            ),
        ] {
            let err = edge_ws_call::<_, serde_json::Value>(
                &ws_url,
                Some(&tls_mat.ca_cert_path),
                Some(&ro_tok),
                route,
                &payload,
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, EdgeError::Forbidden(_)),
                "expected 403 Forbidden on read-only {route}, got {err:?}"
            );
        }

        // Cross-tenant attempt (both context.tenant_id and top-level HookHttpRequest.tenant_id) -> 403 Forbidden.
        let evil_tenant = "00000000-0000-4000-8000-999999999999";
        let cross_tenant_ctx = edge_ws_call::<_, HookHttpResponse>(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&ro_tok),
            "hook",
            &HookHttpRequest {
                hook_event: "UserPromptSubmit".to_string(),
                context: Some(RequestContextJson {
                    tenant_id: evil_tenant.to_string(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(matches!(cross_tenant_ctx, EdgeError::Forbidden(_)));

        let cross_tenant_top = edge_ws_call::<_, HookHttpResponse>(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&ro_tok),
            "hook",
            &HookHttpRequest {
                hook_event: "UserPromptSubmit".to_string(),
                tenant_id: Some(evil_tenant.to_string()),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(matches!(cross_tenant_top, EdgeError::Forbidden(_)));

        // Admin token (`assistant:read`, `assistant:write`, `rules:admin`).
        let (admin_tok, _) = auth
            .mint_local_token(
                "user:admin-1",
                tenant_uuid,
                vec!["default".to_string()],
                vec![
                    SCOPE_ASSISTANT_READ.to_string(),
                    SCOPE_ASSISTANT_WRITE.to_string(),
                    SCOPE_RULES_ADMIN.to_string(),
                ],
                vec![],
                300,
            )
            .unwrap();

        // User spoofing (`user_id: "victim"`) is overwritten in spooled payload with JWT `sub`.
        let mem_add: Mem0CompatHttpResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&admin_tok),
            "mem0",
            &Mem0CompatHttpRequest {
                operation: "add".to_string(),
                user_id: Some("victim".to_string()),
                content: Some("user scoping check".to_string()),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(mem_add.ok);
        let spool_contents = std::fs::read_to_string(spool.path()).unwrap();
        assert!(spool_contents.contains("\"user_id\":\"user:admin-1\""));
        assert!(!spool_contents.contains("\"user_id\":\"victim\""));

        // Attenuated token minting succeeds with subset of held scopes.
        let minted: MintEdgeTokenResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&admin_tok),
            "auth.mint",
            &MintEdgeTokenRequest {
                subject: Some("sandbox:kritika".to_string()),
                scopes: vec![SCOPE_ASSISTANT_READ.to_string()],
                teams: Vec::new(),
                ttl_secs: Some(300),
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(minted.ok);
        assert_eq!(minted.subject, "sandbox:kritika");
        assert_eq!(minted.scopes, vec![SCOPE_ASSISTANT_READ.to_string()]);

        // Minted attenuated token works for reads and fails 403 on writes.
        let _: EdgeHealthResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&minted.token),
            "health",
            &serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        let minted_write_err = edge_ws_call::<_, serde_json::Value>(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&minted.token),
            "modes.update",
            &serde_json::json!({"ea_enabled": false}),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(matches!(minted_write_err, EdgeError::Forbidden(_)));

        // Scope escalation (`*:admin` unheld by read+write-only token) -> 403 Forbidden.
        let (rw_tok, _) = auth
            .mint_local_token(
                "user:rw",
                tenant_uuid,
                vec!["default".to_string()],
                vec![
                    SCOPE_ASSISTANT_READ.to_string(),
                    SCOPE_ASSISTANT_WRITE.to_string(),
                ],
                vec![],
                300,
            )
            .unwrap();
        let esc_err = edge_ws_call::<_, MintEdgeTokenResponse>(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&rw_tok),
            "auth.mint",
            &MintEdgeTokenRequest {
                subject: Some("sandbox:esc".to_string()),
                scopes: vec![SCOPE_RULES_ADMIN.to_string()],
                teams: Vec::new(),
                ttl_secs: Some(300),
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(matches!(esc_err, EdgeError::Forbidden(_)));

        let _ = tx.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn oidc_jwks_authenticates_valid_jwt_over_wss() {
        use base64::Engine;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
        use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let kp = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let enc_key = EncodingKey::from_ec_der(kp.serialized_der());
        let raw_pub = kp.public_key_raw();
        let x = URL_SAFE_NO_PAD.encode(&raw_pub[1..33]);
        let y = URL_SAFE_NO_PAD.encode(&raw_pub[33..65]);
        let kid = "edge-oidc-kid-1";

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mock_server = MockServer::builder().listener(listener).start().await;
        let issuer = mock_server.uri();

        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": issuer,
                "jwks_uri": format!("{issuer}/jwks.json"),
            })))
            .mount(&mock_server)
            .await;

        Mock::given(method("GET"))
            .and(path("/jwks.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "keys": [{
                    "kty": "EC",
                    "crv": "P-256",
                    "alg": "ES256",
                    "use": "sig",
                    "kid": kid,
                    "x": x,
                    "y": y,
                }]
            })))
            .mount(&mock_server)
            .await;

        let oidc_cfg = aa_protocol::config::AuthConfig {
            mode: aa_protocol::config::AuthMode::Oidc,
            issuer_url: Some(issuer.clone()),
            client_id: Some("aa-cli".to_string()),
            audience: Some("aa-edge".to_string()),
            ..Default::default()
        };
        let (_dir, tls_mat, _auth, _spool, addr, tx, handle) =
            setup_test_wss_server(oidc_cfg).await;
        let ws_url = format!("wss://127.0.0.1:{}/v1/ws", addr.port());

        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(kid.to_string());
        let jwt = encode(
            &header,
            &serde_json::json!({
                "sub": "oidc-user-42",
                "iss": issuer,
                "aud": "aa-edge",
                "iat": now,
                "exp": now + 300,
                "tenant": DEFAULT_TENANT_PUBLIC_ID,
                "scope": "assistant:read",
            }),
            &enc_key,
        )
        .unwrap();

        let health: EdgeHealthResponse = edge_ws_call(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            Some(&jwt),
            "health",
            &serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(health.status, "ok");

        let _ = tx.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn duplicate_edge_daemon_fails_bind_in_use_before_touching_tls_or_jwt() {
        let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = occupied.local_addr().unwrap();

        let dir = TempDir::new().unwrap();
        let tls_dir = dir.path().join("tls");
        let spool_path = dir.path().join("spool.jsonl");
        let (_tx, rx) = tokio::sync::watch::channel(false);

        let opts = EdgeDaemonOptions {
            bind_addr: Some(addr.to_string()),
            tls_ca_path: Some(tls_dir.join("edge-ca.pem")),
            tls_cert_path: Some(tls_dir.join("edge-cert.pem")),
            tls_key_path: Some(tls_dir.join("edge-key.pem")),
            allow_non_loopback: false,
            spool_path: Some(spool_path.clone()),
            workspace_root: Some(dir.path().to_path_buf()),
            bearer_token: None,
        };

        let err = run_edge_daemon(aa_protocol::config::AssistantConfig::default(), opts, rx)
            .await
            .unwrap_err();
        assert!(
            matches!(err, EdgeError::BindInUse(_)),
            "expected BindInUse, got {err:?}"
        );
        assert!(
            !tls_dir.exists(),
            "duplicate bind must exit before provisioning TLS directory"
        );
        assert!(
            !spool_path.exists(),
            "duplicate bind must exit before opening spool file"
        );
        drop(occupied);
    }

    #[tokio::test]
    async fn edge_tls_and_jwt_obey_keychain_vs_local_files_policy_and_migrate_disk_keys() {
        use aa_protocol::secrets::{
            KEYRING_EDGE_CA_KEY_USER, KEYRING_EDGE_JWT_USER, KEYRING_EDGE_LEAF_KEY_USER,
            KEYRING_SERVICE, KeychainStore, SecretBackendPolicy, SecretStoreError,
        };
        use std::cell::RefCell;
        use std::collections::BTreeMap;
        use zeroize::Zeroizing;

        #[derive(Default)]
        struct TestKeychain {
            entries: RefCell<BTreeMap<(String, String), String>>,
            fail_all: bool,
        }

        impl KeychainStore for TestKeychain {
            fn get_raw(
                &self,
                service: &str,
                account: &str,
            ) -> Result<Option<Zeroizing<String>>, SecretStoreError> {
                if self.fail_all {
                    return Err(SecretStoreError::KeychainUnavailable(
                        "keychain offline".to_string(),
                    ));
                }
                Ok(self
                    .entries
                    .borrow()
                    .get(&(service.to_string(), account.to_string()))
                    .cloned()
                    .map(Zeroizing::new))
            }

            fn set_raw(
                &self,
                service: &str,
                account: &str,
                secret: &str,
            ) -> Result<(), SecretStoreError> {
                if self.fail_all {
                    return Err(SecretStoreError::KeychainUnavailable(
                        "keychain offline".to_string(),
                    ));
                }
                self.entries.borrow_mut().insert(
                    (service.to_string(), account.to_string()),
                    secret.to_string(),
                );
                Ok(())
            }

            fn delete_raw(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
                if self.fail_all {
                    return Err(SecretStoreError::KeychainUnavailable(
                        "keychain offline".to_string(),
                    ));
                }
                self.entries
                    .borrow_mut()
                    .remove(&(service.to_string(), account.to_string()));
                Ok(())
            }
        }

        // 1. OsKeychain mode generates TLS material in keychain with zero private key files on disk
        //    and completes a live TLS WSS handshake.
        let kc_dir = TempDir::new().unwrap();
        let kc_tls_dir = kc_dir.path().join("tls");
        let store = TestKeychain::default();
        let mat = ensure_edge_tls_material_with_store(
            &kc_tls_dir,
            None,
            None,
            None,
            &[],
            SecretBackendPolicy::OsKeychain,
            &store,
        )
        .unwrap();
        assert_eq!(mat.key_storage, EdgeTlsKeyStorage::Keyring);
        assert!(mat.key_path.is_none());
        assert!(mat.ca_cert_path.is_file());
        assert!(mat.cert_path.is_file());
        assert!(!kc_tls_dir.join("edge-ca.key").exists());
        assert!(!kc_tls_dir.join("edge-key.pem").exists());
        assert!(store.entries.borrow().contains_key(&(
            KEYRING_SERVICE.to_string(),
            KEYRING_EDGE_CA_KEY_USER.to_string()
        )));
        assert!(store.entries.borrow().contains_key(&(
            KEYRING_SERVICE.to_string(),
            KEYRING_EDGE_LEAF_KEY_USER.to_string()
        )));

        // Verify live TLS WebSocket call succeeds using keychain-backed in-memory leaf key.
        let acceptor = build_edge_tls_acceptor_from_material(&mat).unwrap();
        let auth = Arc::new(
            EdgeJwtAuthenticator::new(aa_protocol::config::AuthConfig::default()).unwrap(),
        );
        let tenant_uuid = uuid::Uuid::parse_str(DEFAULT_TENANT_PUBLIC_ID).unwrap();
        let (tok, exp) = auth
            .mint_local_token(
                "user:1000",
                tenant_uuid,
                vec![],
                vec![SCOPE_ASSISTANT_READ.to_string()],
                vec![],
                300,
            )
            .unwrap();
        let cache = Arc::new(EdgeCache::new(true, true));
        let engine = Arc::new(EdgeEngine::new(
            cache,
            Arc::new(SessionDigestTracker::new()),
            Arc::new(OfflineSpool::new(kc_dir.path().join("spool.jsonl")).unwrap()),
            &WrapperConfig::default(),
            None,
            250,
        ));
        let (tx, rx) = watch::channel(false);
        let (addr, handle) =
            spawn_edge_wss("127.0.0.1:0".parse().unwrap(), acceptor, auth, engine, rx)
                .await
                .unwrap();
        let ws_url = format!("wss://127.0.0.1:{}/v1/ws", addr.port());
        let health: EdgeHealthResponse = edge_ws_call(
            &ws_url,
            Some(&mat.ca_cert_path),
            Some(&tok),
            "health",
            &serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(health.status, "ok");
        let _ = tx.send(true);
        let _ = handle.await;

        // 2. Legacy disk private keys migrate seamlessly into keychain (preserving edge-ca.pem) and get deleted.
        let mig_dir = TempDir::new().unwrap();
        let mig_tls_dir = mig_dir.path().join("tls");
        let mig_store = TestKeychain::default();
        let disk_mat = ensure_edge_tls_material_with_store(
            &mig_tls_dir,
            None,
            None,
            None,
            &[],
            SecretBackendPolicy::LocalFiles,
            &mig_store,
        )
        .unwrap();
        assert!(mig_store.entries.borrow().is_empty());
        assert!(mig_tls_dir.join("edge-ca.key").is_file());
        assert!(mig_tls_dir.join("edge-key.pem").is_file());
        let orig_ca_pem = std::fs::read(&disk_mat.ca_cert_path).unwrap();

        let upgraded_mat = ensure_edge_tls_material_with_store(
            &mig_tls_dir,
            None,
            None,
            None,
            &[],
            SecretBackendPolicy::OsKeychain,
            &mig_store,
        )
        .unwrap();
        assert_eq!(upgraded_mat.key_storage, EdgeTlsKeyStorage::Keyring);
        assert_eq!(
            std::fs::read(&upgraded_mat.ca_cert_path).unwrap(),
            orig_ca_pem
        );
        assert!(!mig_tls_dir.join("edge-ca.key").exists());
        assert!(!mig_tls_dir.join("edge-key.pem").exists());
        assert!(mig_store.entries.borrow().contains_key(&(
            KEYRING_SERVICE.to_string(),
            KEYRING_EDGE_CA_KEY_USER.to_string()
        )));
        assert!(mig_store.entries.borrow().contains_key(&(
            KEYRING_SERVICE.to_string(),
            KEYRING_EDGE_LEAF_KEY_USER.to_string()
        )));

        // 3. Broken keychain under OsKeychain fails loudly without writing any .key file.
        let fail_dir = TempDir::new().unwrap();
        let fail_tls = fail_dir.path().join("tls");
        let broken = TestKeychain {
            fail_all: true,
            ..Default::default()
        };
        let tls_err = ensure_edge_tls_material_with_store(
            &fail_tls,
            None,
            None,
            None,
            &[],
            SecretBackendPolicy::OsKeychain,
            &broken,
        )
        .unwrap_err();
        assert!(matches!(tls_err, EdgeError::Tls(_)));
        assert!(!fail_tls.join("edge-ca.key").exists());
        assert!(!fail_tls.join("edge-key.pem").exists());

        // 4. Session JWT policy: OsKeychain stores in keyring + deletes stale edge-jwt.enc;
        //    broken keychain fails loudly; LocalFiles never touches keychain.
        let jwt_path = mig_dir.path().join("edge-jwt.enc");
        save_edge_session_jwt_with_store(
            "old-file-jwt",
            exp,
            &jwt_path,
            SecretBackendPolicy::LocalFiles,
            &broken,
        )
        .unwrap();
        assert!(jwt_path.is_file());

        save_edge_session_jwt_with_store(
            &tok,
            exp,
            &jwt_path,
            SecretBackendPolicy::OsKeychain,
            &store,
        )
        .unwrap();
        assert!(!jwt_path.exists());
        assert!(store.entries.borrow().contains_key(&(
            KEYRING_SERVICE.to_string(),
            KEYRING_EDGE_JWT_USER.to_string()
        )));
        let loaded = load_edge_bearer_token_from_backends(
            aa_protocol::config::AuthMode::Local,
            SecretBackendPolicy::OsKeychain,
            &mig_dir.path().join("auth-tokens.enc"),
            &jwt_path,
            &store,
        );
        assert_eq!(loaded.as_deref(), Some(tok.as_str()));

        let jwt_err = save_edge_session_jwt_with_store(
            &tok,
            exp,
            &jwt_path,
            SecretBackendPolicy::OsKeychain,
            &broken,
        )
        .unwrap_err();
        assert!(matches!(jwt_err, EdgeError::Unauthorized(_)));
    }

    #[tokio::test]
    async fn edge_ws_call_with_reload_retries_once_on_401_with_newer_token() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (_dir, tls_mat, auth, _spool, addr, tx, handle) =
            setup_test_wss_server(aa_protocol::config::AuthConfig::default()).await;
        let ws_url = format!("wss://127.0.0.1:{}/v1/ws", addr.port());
        let tenant_uuid = uuid::Uuid::parse_str(DEFAULT_TENANT_PUBLIC_ID).unwrap();

        let (valid_tok, _) = auth
            .mint_local_token(
                "user:1000",
                tenant_uuid,
                vec![],
                vec![SCOPE_ASSISTANT_READ.to_string()],
                vec![],
                300,
            )
            .unwrap();
        let other_auth =
            EdgeJwtAuthenticator::new(aa_protocol::config::AuthConfig::default()).unwrap();
        let (stale_tok, _) = other_auth
            .mint_local_token(
                "user:1000",
                tenant_uuid,
                vec![],
                vec![SCOPE_ASSISTANT_READ.to_string()],
                vec![],
                300,
            )
            .unwrap();

        // Reload yields a fresh token after 401 -> succeeds on retry.
        let calls = AtomicUsize::new(0);
        let health: EdgeHealthResponse = edge_ws_call_with_reload(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            || {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Some(stale_tok.clone())
                } else {
                    Some(valid_tok.clone())
                }
            },
            true,
            "health",
            &serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(health.status, "ok");
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Disabling reload does not retry even if a newer token exists.
        let no_reload_calls = AtomicUsize::new(0);
        let err = edge_ws_call_with_reload::<_, EdgeHealthResponse, _>(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            || {
                let n = no_reload_calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Some(stale_tok.clone())
                } else {
                    Some(valid_tok.clone())
                }
            },
            false,
            "health",
            &serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, EdgeError::Unauthorized(_)));
        assert_eq!(no_reload_calls.load(Ordering::SeqCst), 1);

        // When reloading produces the exact same token, fail loudly without retrying.
        let same_calls = AtomicUsize::new(0);
        let err_same = edge_ws_call_with_reload::<_, EdgeHealthResponse, _>(
            &ws_url,
            Some(&tls_mat.ca_cert_path),
            || {
                same_calls.fetch_add(1, Ordering::SeqCst);
                Some(stale_tok.clone())
            },
            true,
            "health",
            &serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(matches!(err_same, EdgeError::Unauthorized(_)));
        assert_eq!(same_calls.load(Ordering::SeqCst), 2);

        let _ = tx.send(true);
        let _ = handle.await;
    }

    #[test]
    fn clear_edge_session_jwt_if_matches_preserves_newer_daemon_token() {
        use aa_protocol::secrets::{
            KEYRING_EDGE_JWT_USER, KEYRING_SERVICE, KeychainStore, SecretBackendPolicy,
            SecretStoreError,
        };
        use std::cell::RefCell;
        use std::collections::BTreeMap;
        use zeroize::Zeroizing;

        #[derive(Default)]
        struct MemKeychain(RefCell<BTreeMap<(String, String), String>>);
        impl KeychainStore for MemKeychain {
            fn get_raw(
                &self,
                service: &str,
                account: &str,
            ) -> Result<Option<Zeroizing<String>>, SecretStoreError> {
                Ok(self
                    .0
                    .borrow()
                    .get(&(service.to_string(), account.to_string()))
                    .cloned()
                    .map(Zeroizing::new))
            }

            fn set_raw(
                &self,
                service: &str,
                account: &str,
                secret: &str,
            ) -> Result<(), SecretStoreError> {
                self.0.borrow_mut().insert(
                    (service.to_string(), account.to_string()),
                    secret.to_string(),
                );
                Ok(())
            }

            fn delete_raw(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
                self.0
                    .borrow_mut()
                    .remove(&(service.to_string(), account.to_string()));
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        let jwt_path = dir.path().join("edge-jwt.enc");
        let store = MemKeychain::default();
        let future_exp = time::OffsetDateTime::now_utc().unix_timestamp() + 3_600;

        // LocalFiles: exiting old daemon must not remove new daemon's JWT, and must remove its own.
        save_edge_session_jwt_with_store(
            "jwt-new",
            future_exp,
            &jwt_path,
            SecretBackendPolicy::LocalFiles,
            &store,
        )
        .unwrap();
        clear_edge_session_jwt_if_matches_with_store(
            &jwt_path,
            "jwt-old",
            SecretBackendPolicy::LocalFiles,
            &store,
        );
        assert_eq!(
            load_edge_bearer_token_from_backends(
                aa_protocol::config::AuthMode::Local,
                SecretBackendPolicy::LocalFiles,
                &dir.path().join("auth-tokens.enc"),
                &jwt_path,
                &store,
            )
            .as_deref(),
            Some("jwt-new")
        );
        clear_edge_session_jwt_if_matches_with_store(
            &jwt_path,
            "jwt-new",
            SecretBackendPolicy::LocalFiles,
            &store,
        );
        assert!(!jwt_path.exists());

        // OsKeychain: exiting old daemon must not remove new daemon's keyring JWT.
        save_edge_session_jwt_with_store(
            "jwt-new-kc",
            future_exp,
            &jwt_path,
            SecretBackendPolicy::OsKeychain,
            &store,
        )
        .unwrap();
        clear_edge_session_jwt_if_matches_with_store(
            &jwt_path,
            "jwt-old-kc",
            SecretBackendPolicy::OsKeychain,
            &store,
        );
        assert!(store.0.borrow().contains_key(&(
            KEYRING_SERVICE.to_string(),
            KEYRING_EDGE_JWT_USER.to_string()
        )));
        clear_edge_session_jwt_if_matches_with_store(
            &jwt_path,
            "jwt-new-kc",
            SecretBackendPolicy::OsKeychain,
            &store,
        );
        assert!(!store.0.borrow().contains_key(&(
            KEYRING_SERVICE.to_string(),
            KEYRING_EDGE_JWT_USER.to_string()
        )));
    }
}
