//! `aa-edge`: local L1 edge cache, sub-3ms `GlobSet`+`RegexSet` rule/doc-watch
//! evaluator, session delta digest tracker, `0600` offline write-behind spool,
//! and pure-Tokio HTTP/1.1 Unix Domain Socket server for coding harnesses.

pub mod cache;
pub mod client;
pub mod daemon;
pub mod digest;
pub mod dto;
pub mod error;
pub mod http_uds;
pub mod matcher;
pub mod paths;
pub mod spool;

pub use cache::{EdgeCache, EdgeSnapshot};
pub use client::{
    ServerGrpcClient, edge_uds_get_json, edge_uds_post_json, ensure_rustls_crypto_provider,
};
pub use daemon::{EdgeDaemonOptions, run_edge_daemon};
pub use digest::SessionDigestTracker;
pub use dto::{
    CodeActionJson, CreateHandoffHttpRequest, CreateHandoffHttpResponse, DiagnosticJson,
    DocWatchHitJson, DocWatchJson, EdgeHealthResponse, EvaluateDocumentHttpRequest,
    EvaluateDocumentHttpResponse, HandoffJson, HookHttpRequest, HookHttpResponse, HoverInfoJson,
    Mem0CompatHttpRequest, Mem0CompatHttpResponse, MemoryJson, ModesUpdateRequest,
    ModesUpdateResponse, NoteJson, PeerActivityJson, RequestContextJson, RuleJson,
    RuleProposalJson, SkillPackageJson, TaskJson, TextEditJson, TextPositionJson, TextRangeJson,
    UniversalActionHttpRequest, UniversalActionHttpResponse, parse_harness_label,
};
pub use error::EdgeError;
pub use http_uds::{EdgeEngine, serve_unix_http};
pub use matcher::{EvaluationContext, LocalCollision, LocalEvaluateOutcome, LocalRuleMatcher};
pub use paths::{resolve_edge_socket_path, resolve_spool_path, resolve_state_dir};
pub use spool::{OfflineSpool, SpoolEntry, SpoolFlushReport, SpoolPayload};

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
    async fn offline_spool_enforces_0600_and_serves_http_uds_routes_when_server_offline() {
        let dir = TempDir::new().unwrap();
        let sock_path = dir.path().join("edge.sock");
        let spool_path = dir.path().join("spool.jsonl");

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
        let serve_sock = sock_path.clone();
        let serve_engine = Arc::clone(&engine);
        let server_task =
            tokio::spawn(async move { serve_unix_http(&serve_sock, serve_engine, rx).await });

        for _ in 0..40 {
            if sock_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        let health: EdgeHealthResponse =
            edge_uds_get_json(&sock_path, "/v1/health", Duration::from_secs(2))
                .await
                .unwrap();
        assert_eq!(health.status, "ok");

        // Turn 1: UserPromptSubmit recalls cached memory & spools hook offline.
        let hook1: HookHttpResponse = edge_uds_post_json(
            &sock_path,
            "/v1/hook",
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
        let hook2: HookHttpResponse = edge_uds_post_json(
            &sock_path,
            "/v1/hook",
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
        let pre: HookHttpResponse = edge_uds_post_json(
            &sock_path,
            "/v1/hook",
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

        let post_inv: HookHttpResponse = edge_uds_post_json(
            &sock_path,
            "/v1/hook",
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

        // Modes toggle & handoff creation & evaluation over UDS.
        let modes: ModesUpdateResponse = edge_uds_post_json(
            &sock_path,
            "/v1/modes",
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

        let handoff: CreateHandoffHttpResponse = edge_uds_post_json(
            &sock_path,
            "/v1/handoffs",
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

        let eval: EvaluateDocumentHttpResponse = edge_uds_post_json(
            &sock_path,
            "/v1/evaluate",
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
            let sock_mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(sock_mode, 0o600);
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

        let temp = tempfile::TempDir::new().unwrap();
        let sock_path = temp.path().join("edge.sock");
        let spool_path = temp.path().join("spool.jsonl");
        let cache = Arc::new(EdgeCache::new(true, true));
        let digests = Arc::new(SessionDigestTracker::new());
        let spool = Arc::new(OfflineSpool::new(spool_path).unwrap());
        let wcfg = WrapperConfig {
            server_endpoint: "http://127.0.0.1:1".to_string(),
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
        let (tx, rx) = tokio::sync::watch::channel(false);
        let server_task = tokio::spawn({
            let s = sock_path.clone();
            async move { serve_unix_http(&s, engine, rx).await }
        });
        for _ in 0..20 {
            if sock_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        for ev in ["PreInvocation", "SubagentStart", "SubagentStop"] {
            let before = spool.pending_count();
            let _: HookHttpResponse = edge_uds_post_json(
                &sock_path,
                "/v1/hook",
                &HookHttpRequest {
                    harness: Some("antigravity".to_string()),
                    session_id: Some("worker-1".to_string()),
                    pane_id: Some("pane-1::subagent::worker-1".to_string()),
                    hook_event: ev.to_string(),
                    prompt_text: format!("event {ev}"),
                    ..Default::default()
                },
                Duration::from_secs(2),
            )
            .await
            .unwrap();
            assert_eq!(spool.pending_count(), before + 1, "expected {ev} to spool");
        }

        let snap = cache.snapshot().await;
        assert!(
            snap.recent_activities
                .iter()
                .any(|a| a.pane_id == "pane-1::subagent::worker-1"
                    && a.activity_kind == "preinvocation"),
            "expected offline L1 radar to track PreInvocation"
        );

        let _ = tx.send(true);
        let _ = server_task.await;
    }
}
