//! `aa-cli`: single unified `aia` Rust binary orchestrating the Agentic Assistant
//! server daemon (`aia serve` / `aia server`), L1 WSS edge listener (`aia edge`),
//! 5-harness lifecycle hooks, stdio MCP & LSP servers, memory importer, OIDC auth,
//! and EA/TPM/DEV workflows.

pub mod auth;
pub mod backend;
pub mod commands;
pub mod hook;
pub mod hooks_install;
pub mod import;

use std::path::PathBuf;

use aa_edge::EdgeDaemonOptions;
use aa_protocol::config::AssistantConfig;
use aa_protocol::telemetry::{LogOutput, TelemetryOptions, init_telemetry};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use crate::auth::{AuthCmd, load_active_bearer_token, run_auth_command};
use crate::commands::{
    ActionArgs, BoardCmd, ConfigCmd, DistillArgs, DmCmd, ForumCmd, HandoffArgs, RuleCmd, SkillCmd,
    TaskCmd, run_action, run_board_command, run_config_command, run_distill, run_dm_command,
    run_fact, run_forum_command, run_handoff, run_healthcheck, run_lesson, run_note, run_pref,
    run_recall, run_rule_command, run_skill_command, run_task_command,
};
use crate::hook::{HookHarness, run_hook_command};
use crate::hooks_install::{HooksInstallCmd, run_hooks_command};
use crate::import::{ImportMemoriesArgs, run_import_memories};

/// Top-level CLI parser for the single unified `aia` binary (server, edge, CLI, hooks, MCP, and LSP).
#[derive(Debug, Parser)]
#[command(
    name = "aia",
    version,
    about = "Agentic Assistant unified CLI and server daemon (serve, edge, hooks, MCP, LSP, and EA/TPM workflows)"
)]
pub struct Cli {
    /// Override workspace root directory used to resolve `.agentic-assistant.toml`.
    #[arg(long, global = true)]
    pub workspace_root: Option<PathBuf>,

    /// Optional path to `config.toml` or workspace root overriding default config discovery.
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level `aia` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the unified Agentic Assistant server (gRPC, HTTP/WebUI, and embedded WSS edge listener).
    Serve(aa_daemon::cli::ServeArgs),
    /// Server daemon and administration commands (`serve`, `migrate`, `distill`, `sync-all`, `healthcheck`).
    Server(aa_daemon::cli::ServerArgs),
    /// Run or inspect database schema migrations explicitly (`up`, `status`, `down`).
    Migrate(aa_daemon::cli::MigrateArgs),
    /// Run the local L1 edge daemon serving authenticated `wss://127.0.0.1:3848/v1/ws`.
    Edge {
        /// Override HTTPS WebSocket bind address (`IP:PORT`).
        #[arg(long)]
        bind: Option<String>,
        /// Override TLS server leaf certificate PEM path.
        #[arg(long)]
        tls_cert: Option<PathBuf>,
        /// Override TLS server leaf private key PEM path.
        #[arg(long)]
        tls_key: Option<PathBuf>,
        /// Override local CA certificate PEM path.
        #[arg(long)]
        tls_ca: Option<PathBuf>,
        /// Allow binding to a non-loopback interface (e.g. VMM bridge).
        #[arg(long)]
        allow_non_loopback: bool,
        /// Override offline spool JSONL path.
        #[arg(long)]
        spool: Option<PathBuf>,
    },
    /// Execute a 5-harness lifecycle hook (`claude`, `codex`, `antigravity`, `opencode`, `orca`).
    Hook {
        /// Target AI coding harness.
        #[arg(value_enum)]
        harness: HookHarness,
        /// Lifecycle event name (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PreCompact`, `PostCompact`, `Stop`, `PreInvocation`, `PostInvocation`).
        event: String,
    },
    /// Run the strict NDJSON stdio MCP server (`assistant` + Mem0 compatibility tools).
    Mcp,
    /// Run the strict `Content-Length` stdio LSP server.
    Lsp,
    /// Execute a universal assistant action (`--json` reads payload from stdin).
    Action(ActionArgs),
    /// Create a structured context handoff to another agent, session, or pane.
    Handoff(HandoffArgs),
    /// Search recalled memories and lessons.
    Recall {
        /// Search query text.
        query: String,
        /// Scope filter (`workspace`, `team`, `tenant`, `user`, `session`).
        #[arg(long)]
        scope: Option<String>,
        /// Domain filter.
        #[arg(long)]
        domain: Option<String>,
        /// Maximum memories to return.
        #[arg(long, default_value_t = 10)]
        limit: u32,
        /// Emit JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Save a user or workspace preference.
    Pref {
        /// Preference key identifier.
        key: String,
        /// Preference text rule.
        text: String,
        /// Scope (`user`, `workspace`, `team`).
        #[arg(long, default_value = "user")]
        scope: String,
        /// Emit JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Save a durable architectural or operational fact.
    Fact {
        /// Fact title.
        title: String,
        /// Fact content text.
        text: String,
        /// Scope (`workspace`, `team`, `tenant`).
        #[arg(long, default_value = "workspace")]
        scope: String,
        /// Domain (`general`, `architecture`, `security`, etc.).
        #[arg(long, default_value = "general")]
        domain: String,
        /// Optional tags.
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Emit JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Save a structured decision, context, or meeting note.
    Note {
        /// Note title.
        title: String,
        /// Note content text.
        text: String,
        /// Note kind (`decision`, `context`, `meeting`, `handoff`, `warning`, `reference`).
        #[arg(long, default_value = "context")]
        kind: String,
        /// Scope (`workspace`, `team`, `tenant`).
        #[arg(long, default_value = "workspace")]
        scope: String,
        /// Domain (`ea`, `general`, `architecture`, etc.).
        #[arg(long, default_value = "ea")]
        domain: String,
        /// Emit JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Record an engineering lesson (`worked`, `broke`, `workaround`, `gotcha`, `convention`, etc.).
    Lesson {
        /// Lesson classification (`worked`, `broke`, `workaround`, `gotcha`, `convention`, `anti_pattern`, `architecture`, `debugging`, `workflow`, `security`, `preference`).
        #[arg(long)]
        kind: String,
        /// Lesson title.
        title: String,
        /// Lesson content text.
        text: String,
        /// Scope (`workspace`, `team`, `tenant`).
        #[arg(long, default_value = "workspace")]
        scope: String,
        /// Domain (`tpm`, `architecture`, `debugging`, `security`, etc.).
        #[arg(long, default_value = "tpm")]
        domain: String,
        /// Referenced workspace file paths.
        #[arg(long = "file-ref")]
        file_refs: Vec<String>,
        /// Emit JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Drop a quick handoff context to another agent or pane (alias for `handoff`).
    Drop(HandoffArgs),
    /// Manage architectural and governance rules (`list`, `add`, `toggle`).
    Rule {
        /// Rule subcommand.
        #[command(subcommand)]
        cmd: RuleCmd,
    },
    /// Run lesson and skill package distillation over recent workspace signals.
    Distill(DistillArgs),
    /// Manage distilled skill packages (`list`, `approve`, `dismiss`).
    Skill {
        /// Skill subcommand.
        #[command(subcommand)]
        cmd: SkillCmd,
    },
    /// Manage Kanban boards and GitHub Projects v2 synchronization (`list`, `create`, `sync`).
    Board {
        /// Board subcommand.
        #[command(subcommand)]
        cmd: BoardCmd,
    },
    /// Manage Kanban tasks (`list`, `create`, `update`).
    Task {
        /// Task subcommand.
        #[command(subcommand)]
        cmd: TaskCmd,
    },
    /// Read and post to intra-repo operator-monitored forum boards (`topics`, `read`, `post`).
    Forum {
        /// Forum subcommand.
        #[command(subcommand)]
        cmd: ForumCmd,
    },
    /// Send, inspect, and acknowledge unicast Direct Messages (`send`, `inbox`, `ack`).
    Dm {
        /// Direct message subcommand.
        #[command(subcommand)]
        cmd: DmCmd,
    },
    /// Inspect or update TOML configuration (`show`, `set`).
    Config {
        /// Config subcommand.
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Import memories from local Qdrant (`claude_memories`) and Claude/Codex markdown files.
    ImportMemories(ImportMemoriesArgs),
    /// Authenticate and manage OIDC credentials (`login`, `status`, `logout`).
    Auth {
        /// Auth subcommand.
        #[command(subcommand)]
        cmd: AuthCmd,
    },
    /// Install, uninstall, or inspect 5-harness hook/MCP/plugin integrations.
    Hooks {
        /// Hooks installer subcommand.
        #[command(subcommand)]
        cmd: HooksInstallCmd,
    },
    /// Check `aia edge` WSS and `aia serve` gRPC connectivity.
    Healthcheck {
        /// Emit JSON health report.
        #[arg(long)]
        json: bool,
    },
}

/// Executes the parsed CLI invocation asynchronously with OpenTelemetry initialized on stderr.
pub async fn run_cli() -> Result<i32> {
    let cli = Cli::parse();

    match cli.command {
        Command::Serve(serve_args) => {
            aa_daemon::run_cli_with_workspace(
                aa_daemon::cli::Cli {
                    config: cli.config,
                    command: Some(aa_daemon::cli::Command::Serve(serve_args)),
                },
                cli.workspace_root,
            )
            .await
            .map_err(|err| anyhow::anyhow!(err))?;
            return Ok(0);
        }
        Command::Server(server_args) => {
            aa_daemon::run_cli_with_workspace(
                aa_daemon::cli::Cli {
                    config: cli.config,
                    command: server_args.command,
                },
                cli.workspace_root,
            )
            .await
            .map_err(|err| anyhow::anyhow!(err))?;
            return Ok(0);
        }
        Command::Migrate(migrate_args) => {
            aa_daemon::run_cli_with_workspace(
                aa_daemon::cli::Cli {
                    config: cli.config,
                    command: Some(aa_daemon::cli::Command::Migrate(migrate_args)),
                },
                cli.workspace_root,
            )
            .await
            .map_err(|err| anyhow::anyhow!(err))?;
            return Ok(0);
        }
        _ => {}
    }

    let workspace_root = cli
        .workspace_root
        .clone()
        .or_else(|| std::env::current_dir().ok());
    let mut config =
        AssistantConfig::load_unvalidated(cli.config.as_deref(), workspace_root.as_deref())
            .context("failed loading agentic-assistant configuration")?;

    let validate_edge_bind = if let Command::Edge {
        bind,
        allow_non_loopback,
        ..
    } = &cli.command
    {
        if let Some(bind_addr) = bind {
            config.wrapper.edge_bind_addr = bind_addr.clone();
        }
        if *allow_non_loopback {
            config.wrapper.edge_allow_non_loopback = true;
        }
        true
    } else {
        false
    };
    config
        .validate_with_options(validate_edge_bind)
        .context("invalid agentic-assistant configuration")?;

    let service_name = match &cli.command {
        Command::Edge { .. } => "aa-edge",
        Command::Mcp => "aa-mcp",
        Command::Lsp => "aa-lsp",
        _ => "aa-cli",
    };

    let mut telemetry_opts = TelemetryOptions::cli(service_name);
    if matches!(cli.command, Command::Hook { .. }) {
        // Keep stderr clean unless RUST_LOG explicitly asks for hook diagnostics.
        telemetry_opts.log_output = LogOutput::Stderr;
    }
    let _telemetry_guard = init_telemetry(&telemetry_opts);

    let bearer_token = load_active_bearer_token(&config);

    match cli.command {
        Command::Edge {
            bind,
            tls_cert,
            tls_key,
            tls_ca,
            allow_non_loopback,
            spool,
        } => {
            let (tx, rx) = tokio::sync::watch::channel(false);
            let signal_tx = tx.clone();
            let signal_task = tokio::spawn(async move {
                wait_for_shutdown_signal().await;
                let _ = signal_tx.send(true);
            });
            let res = aa_edge::run_edge_daemon(
                config,
                EdgeDaemonOptions {
                    bind_addr: bind,
                    tls_cert_path: tls_cert,
                    tls_key_path: tls_key,
                    tls_ca_path: tls_ca,
                    allow_non_loopback,
                    spool_path: spool,
                    workspace_root,
                    bearer_token,
                },
                rx,
            )
            .await;
            signal_task.abort();
            res?;
            Ok(0)
        }
        Command::Hook { harness, event } => {
            run_hook_command(harness, &event, &config).await?;
            Ok(0)
        }
        Command::Mcp => {
            aa_mcp::run_stdio(config, bearer_token).await?;
            Ok(0)
        }
        Command::Lsp => {
            let code = aa_lsp::run_stdio(config, bearer_token).await?;
            Ok(code)
        }
        Command::Action(args) => {
            run_action(args, &config).await?;
            Ok(0)
        }
        Command::Handoff(args) | Command::Drop(args) => {
            run_handoff(args, &config).await?;
            Ok(0)
        }
        Command::Recall {
            query,
            scope,
            domain,
            limit,
            json,
        } => {
            run_recall(query, scope, domain, limit, json, &config).await?;
            Ok(0)
        }
        Command::Pref {
            key,
            text,
            scope,
            json,
        } => {
            run_pref(key, text, scope, json, &config).await?;
            Ok(0)
        }
        Command::Fact {
            title,
            text,
            scope,
            domain,
            tags,
            json,
        } => {
            run_fact(title, text, scope, domain, tags, json, &config).await?;
            Ok(0)
        }
        Command::Note {
            title,
            text,
            kind,
            scope,
            domain,
            json,
        } => {
            run_note(title, text, kind, scope, domain, json, &config).await?;
            Ok(0)
        }
        Command::Lesson {
            kind,
            title,
            text,
            scope,
            domain,
            file_refs,
            json,
        } => {
            run_lesson(kind, title, text, scope, domain, file_refs, json, &config).await?;
            Ok(0)
        }
        Command::Rule { cmd } => {
            run_rule_command(cmd, &config).await?;
            Ok(0)
        }
        Command::Distill(args) => {
            run_distill(args, &config).await?;
            Ok(0)
        }
        Command::Skill { cmd } => {
            run_skill_command(cmd, &config).await?;
            Ok(0)
        }
        Command::Board { cmd } => {
            run_board_command(cmd, &config).await?;
            Ok(0)
        }
        Command::Task { cmd } => {
            run_task_command(cmd, &config).await?;
            Ok(0)
        }
        Command::Forum { cmd } => {
            run_forum_command(cmd, &config).await?;
            Ok(0)
        }
        Command::Dm { cmd } => {
            run_dm_command(cmd, &config).await?;
            Ok(0)
        }
        Command::Config { cmd } => {
            run_config_command(cmd, &config)?;
            Ok(0)
        }
        Command::ImportMemories(args) => {
            run_import_memories(args, &config).await?;
            Ok(0)
        }
        Command::Auth { cmd } => {
            run_auth_command(cmd, &config).await?;
            Ok(0)
        }
        Command::Hooks { cmd } => {
            run_hooks_command(cmd)?;
            Ok(0)
        }
        Command::Healthcheck { json } => {
            run_healthcheck(json, &config).await?;
            Ok(0)
        }
        Command::Serve(_) | Command::Server(_) | Command::Migrate(_) => {
            anyhow::bail!("internal error: server command reached client dispatch")
        }
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut term_sig) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term_sig.recv() => {}
                }
            }
            Err(err) => {
                tracing::error!(error = %err, "failed registering SIGTERM handler; waiting on Ctrl-C");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{StoredTokens, load_encrypted_tokens_file, save_encrypted_tokens_file};
    use crate::commands::set_config_toml_key;
    use crate::hook::{HookHarness, format_harness_stdout, normalize_stdin_to_hook_request};
    use crate::hooks_install::{
        InstallHarnessTarget, inspect_hooks_status, install_hooks, parse_jsonc, uninstall_hooks,
    };
    use crate::import::{scan_markdown_memories, scroll_qdrant_points};
    use aa_edge::{
        DiagnosticJson, DocWatchHitJson, HandoffJson, HookHttpResponse, MemoryJson, TaskJson,
    };
    use aa_protocol::config::HooksConfig;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn formatter_claude_and_codex_emit_exact_hook_specific_and_stop_json() {
        let cfg = HooksConfig::default();
        let resp = HookHttpResponse {
            allow: true,
            injected_context: Some("Remember rustls only".to_string()),
            ..Default::default()
        };

        let claude_start: Value = serde_json::from_str(
            &format_harness_stdout(HookHarness::Claude, "SessionStart", &resp, false, &cfg)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            claude_start["hookSpecificOutput"]["hookEventName"],
            "SessionStart"
        );
        let claude_ctx = claude_start["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert!(claude_ctx.starts_with("Remember rustls only"));
        assert!(claude_ctx.contains("Agentic Assistant MCP:"));

        let codex_prompt: Value = serde_json::from_str(
            &format_harness_stdout(HookHarness::Codex, "UserPromptSubmit", &resp, false, &cfg)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            codex_prompt["hookSpecificOutput"]["hookEventName"],
            "UserPromptSubmit"
        );

        // PreToolUse deny emits permissionDecision: deny + permissionDecisionReason.
        let denied = HookHttpResponse {
            allow: false,
            block_reason: Some("Touched locked file".to_string()),
            ..Default::default()
        };
        let pre_deny: Value = serde_json::from_str(
            &format_harness_stdout(HookHarness::Codex, "PreToolUse", &denied, false, &cfg).unwrap(),
        )
        .unwrap();
        assert_eq!(pre_deny["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            pre_deny["hookSpecificOutput"]["permissionDecisionReason"],
            "Touched locked file"
        );

        // PreCompact emits <state_anchor> in additionalContext.
        let compact_resp = HookHttpResponse {
            allow: true,
            state_anchor: Some("<state_anchor>keep tasks</state_anchor>".to_string()),
            ..Default::default()
        };
        let pre_compact: Value = serde_json::from_str(
            &format_harness_stdout(
                HookHarness::Claude,
                "PreCompact",
                &compact_resp,
                false,
                &cfg,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            pre_compact["hookSpecificOutput"]["hookEventName"],
            "PreCompact"
        );
        assert!(
            pre_compact["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .contains("<state_anchor>")
        );

        // Stop nag blocks once, and clears when stop_hook_active is true.
        let stop_resp = HookHttpResponse {
            allow: true,
            doc_watch_hits: vec![DocWatchHitJson {
                watch_id: "dw1".to_string(),
                doc_path: "docs/ARCHITECTURE.md".to_string(),
                trigger_file_path: "crates/protocol/src/lib.rs".to_string(),
                severity_code: 3,
                reason: "Update architecture doc".to_string(),
                is_stale: true,
            }],
            ..Default::default()
        };
        let stop_block: Value = serde_json::from_str(
            &format_harness_stdout(HookHarness::Claude, "Stop", &stop_resp, false, &cfg).unwrap(),
        )
        .unwrap();
        assert_eq!(stop_block["decision"], "block");

        let stop_active: Value = serde_json::from_str(
            &format_harness_stdout(HookHarness::Claude, "Stop", &stop_resp, true, &cfg).unwrap(),
        )
        .unwrap();
        assert_eq!(stop_active, json!({}));
    }

    #[test]
    fn formatter_antigravity_never_empty_and_pretooluse_always_allows() {
        let cfg = HooksConfig::default();

        // PreToolUse ALWAYS emits {"decision":"allow"} even if policy flagged a warning/block.
        let blocked = HookHttpResponse {
            allow: false,
            block_reason: Some("Rule violation queued for PostInvocation".to_string()),
            diagnostics: vec![DiagnosticJson {
                id: "d1".to_string(),
                rule_id: "r1".to_string(),
                rule_code: "PT-01".to_string(),
                file_path: "src/lib.rs".to_string(),
                range: None,
                severity: "error".to_string(),
                severity_code: 4,
                domain_code: 4,
                source: "aa-edge".to_string(),
                message: "Avoid unwrap".to_string(),
                rationale: String::new(),
                tags: Vec::new(),
                quick_fixes: Vec::new(),
            }],
            ..Default::default()
        };
        let pre = format_harness_stdout(
            HookHarness::Antigravity,
            "PreToolUse",
            &blocked,
            false,
            &cfg,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&pre).unwrap(),
            json!({"decision": "allow"})
        );

        let post = format_harness_stdout(
            HookHarness::Antigravity,
            "PostToolUse",
            &blocked,
            false,
            &cfg,
        )
        .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&post).unwrap(), json!({}));

        // SessionStart / PreInvocation / PostInvocation wrap into injectSteps.
        let recall = HookHttpResponse {
            allow: true,
            recalled_memories: vec![MemoryJson {
                id: "m1".to_string(),
                title: "Auth".to_string(),
                content: "Use PKCE".to_string(),
                scope: "workspace".to_string(),
                scope_code: 4,
                domain: "security".to_string(),
                domain_code: 5,
                lesson_kind: "convention".to_string(),
                lesson_kind_code: 1,
                tags: Vec::new(),
                file_refs: Vec::new(),
                relevance_score: 1.0,
                created_at_unix_ms: 0,
                updated_at_unix_ms: 0,
            }],
            ..Default::default()
        };
        let pre_inv: Value = serde_json::from_str(
            &format_harness_stdout(
                HookHarness::Antigravity,
                "PreInvocation",
                &recall,
                false,
                &cfg,
            )
            .unwrap(),
        )
        .unwrap();
        assert!(
            pre_inv["injectSteps"][0]["systemMessage"]["systemMessage"]
                .as_str()
                .unwrap()
                .contains("Use PKCE")
        );

        let stop_continue: Value = serde_json::from_str(
            &format_harness_stdout(HookHarness::Antigravity, "Stop", &blocked, false, &cfg)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(stop_continue["decision"], "continue");

        // Empty responses still emit `{}` — never empty stdout.
        let empty = HookHttpResponse {
            allow: true,
            ..Default::default()
        };
        for ev in ["SessionStart", "PreInvocation", "PostInvocation", "Stop"] {
            let s =
                format_harness_stdout(HookHarness::Antigravity, ev, &empty, false, &cfg).unwrap();
            assert!(!s.trim().is_empty());
            assert_eq!(serde_json::from_str::<Value>(&s).unwrap(), json!({}));
        }
    }

    #[test]
    fn normalize_stdin_and_opencode_orca_pass_through() {
        let cfg = AssistantConfig::default();
        let req = normalize_stdin_to_hook_request(
            HookHarness::Claude,
            "pre-tool-use",
            &json!({
                "session_id": "s-42",
                "cwd": "/tmp/repo",
                "tool_name": "Edit",
                "tool_input": { "file_path": "src/main.rs" }
            }),
            &cfg,
        );
        assert_eq!(req.hook_event, "PreToolUse");
        assert_eq!(req.active_file_path, "src/main.rs");

        let resp = HookHttpResponse {
            allow: true,
            suggested_tasks: vec![TaskJson {
                id: "t1".to_string(),
                title: "Ship it".to_string(),
                description: String::new(),
                status: "todo".to_string(),
                task_status: 2,
                priority: "high".to_string(),
                priority_code: 3,
                domain: "ea".to_string(),
                domain_code: 2,
                assigned_to: Some("opencode".to_string()),
                assignee_user_id: "opencode".to_string(),
                tags: Vec::new(),
                linked_files: Vec::new(),
                created_at_unix_ms: 0,
                updated_at_unix_ms: 0,
            }],
            active_handoffs: vec![HandoffJson {
                id: "h1".to_string(),
                title: "Handoff".to_string(),
                summary: "Next".to_string(),
                from_pane_id: "p1".to_string(),
                to_pane_id: "p2".to_string(),
                from_session_id: String::new(),
                to_session_id: String::new(),
                open_files: Vec::new(),
                next_steps: Vec::new(),
                blocker_notes: Vec::new(),
                created_at_unix_ms: 0,
            }],
            ..Default::default()
        };
        let raw = format_harness_stdout(
            HookHarness::Opencode,
            "UserPromptSubmit",
            &resp,
            false,
            &cfg.hooks,
        )
        .unwrap();
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["suggested_tasks"][0]["assigned_to"], "opencode");
    }

    #[test]
    fn hooks_installer_creates_backups_merges_all_5_harnesses_and_restores_byte_for_byte() {
        let temp = TempDir::new().unwrap();
        let home = temp.path();

        // Seed existing harness configs that MUST be preserved and restored byte-for-byte.
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let orig_claude_settings = "{\n  \"env\": {\n    \"CLAUDE_CODE_PLUGIN_DIRS\": \"~/.claude/mods/side-panel\"\n  },\n  \"hooks\": {\n    \"SessionStart\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"existing-coderag\"}]}]\n  }\n}\n";
        std::fs::write(home.join(".claude/settings.json"), orig_claude_settings).unwrap();

        let orig_claude_json = "{\"mcpServers\":{\"github\":{\"type\":\"url\",\"url\":\"https://example.invalid\"},\"mem0\":{\"command\":\"python\",\"args\":[\"old.py\"]}}}\n";
        std::fs::write(home.join(".claude.json"), orig_claude_json).unwrap();

        std::fs::create_dir_all(home.join(".codex")).unwrap();
        let orig_codex_hooks = "{\"hooks\":{\"SessionStart\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"existing-codex\"}]}]}}\n";
        std::fs::write(home.join(".codex/hooks.json"), orig_codex_hooks).unwrap();
        let orig_codex_toml =
            "model = \"gpt-5\"\n\n[mcp_servers.mem0]\ncommand = \"python\"\nargs = [\"old.py\"]\n";
        std::fs::write(home.join(".codex/config.toml"), orig_codex_toml).unwrap();

        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::fs::create_dir_all(home.join(".agents")).unwrap();
        let orig_agy_hooks = "{\"penguin-standard-hooks\":{\"Stop\":[]}}\n";
        std::fs::write(home.join(".gemini/config/hooks.json"), orig_agy_hooks).unwrap();
        std::fs::write(home.join(".agents/hooks.json"), orig_agy_hooks).unwrap();
        std::fs::write(
            home.join(".gemini/config/mcp_config.json"),
            "{\"mcpServers\":{\"coderag\":{\"command\":\"run.sh\"}}}\n",
        )
        .unwrap();

        std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
        let orig_opencode_jsonc = "{\n  // OpenCode comment\n  \"permission\": { \"read\": \"allow\", },\n  \"mcp\": { \"coderag\": { \"type\": \"local\", \"command\": [\"run.sh\"], }, }\n}\n";
        std::fs::write(
            home.join(".config/opencode/opencode.jsonc"),
            orig_opencode_jsonc,
        )
        .unwrap();

        std::fs::create_dir_all(home.join(".config/orca/plugins")).unwrap();
        let orig_orca_lock =
            "{\"version\":1,\"plugins\":{\"existing\":{\"pluginKey\":\"existing\"}}}\n";
        std::fs::write(
            home.join(".config/orca/plugins/plugins.lock.json"),
            orig_orca_lock,
        )
        .unwrap();

        // Install all 5 harnesses.
        let report = install_hooks(home, InstallHarnessTarget::All).unwrap();
        assert!(
            report
                .backup_dir
                .as_ref()
                .unwrap()
                .join("manifest.json")
                .is_file()
        );

        // Verify non-destructive merge + required entries + CLAUDE_CODE_PLUGIN_DIRS upgrade.
        let claude_after = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
        assert!(claude_after.contains("existing-coderag"));
        assert!(claude_after.contains("aia hook claude SessionStart"));
        let claude_after_json: Value = serde_json::from_str(&claude_after).unwrap();
        assert_eq!(
            claude_after_json["env"]["CLAUDE_CODE_PLUGIN_DIRS"],
            "~/.claude/mods"
        );
        assert!(
            home.join(".claude/mods/agentic-assistant/.claude-plugin/plugin.json")
                .is_file()
        );
        assert!(
            home.join(".claude/mods/agentic-assistant-panel/hooks/register.tsx")
                .is_file()
        );
        assert!(!home.join(".claude/mods/agentic-kanban-panel").exists());
        assert!(
            home.join(
                ".codex/plugins/cache/local/agentic-assistant/0.1.0/.codex-plugin/plugin.json"
            )
            .is_file()
        );
        assert!(
            home.join(".gemini/config/plugins/agentic-assistant/plugin.json")
                .is_file()
        );

        let codex_toml_after = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
        assert!(codex_toml_after.contains("hooks = true"));
        assert!(!codex_toml_after.contains("codex_hooks"));
        assert!(codex_toml_after.contains("hooks.state"));
        assert!(codex_toml_after.contains("sha256:"));
        assert!(codex_toml_after.contains("command = \"aia\""));

        let agy_after = std::fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap();
        assert!(agy_after.contains("penguin-standard-hooks"));
        assert!(agy_after.contains("agentic-assistant"));

        assert!(
            home.join(".config/opencode/plugins/agentic-assistant.ts")
                .is_file()
        );
        let oc_after: Value = parse_jsonc(
            &std::fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap(),
        )
        .unwrap();
        assert_eq!(oc_after["mcp"]["mem0"]["command"], json!(["aia", "mcp"]));
        assert_eq!(oc_after["mcp"]["coderag"]["command"], json!(["run.sh"]));

        assert!(
            home.join(".config/orca/plugins/local.agentic-assistant/orca-plugin.json")
                .is_file()
        );
        let lock_after =
            std::fs::read_to_string(home.join(".config/orca/plugins/plugins.lock.json")).unwrap();
        assert!(lock_after.contains("local.agentic-assistant"));

        let status = inspect_hooks_status(home).unwrap();
        assert_eq!(status["claude"]["hooks_installed"], true);
        assert_eq!(status["claude"]["plugin_installed"], true);
        assert_eq!(status["claude"]["panel_mod_installed"], true);
        assert_eq!(status["codex"]["hooks_installed"], true);
        assert_eq!(status["codex"]["plugin_installed"], true);
        assert_eq!(status["antigravity"]["gemini_hooks_installed"], true);
        assert_eq!(status["antigravity"]["plugin_installed"], true);
        assert_eq!(status["opencode"]["plugin_installed"], true);
        assert_eq!(status["orca"]["plugin_installed"], true);

        // Uninstall restores exact original byte-for-byte backups and removes newly created files.
        uninstall_hooks(home, InstallHarnessTarget::All, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
            orig_claude_settings
        );
        assert_eq!(
            std::fs::read_to_string(home.join(".claude.json")).unwrap(),
            orig_claude_json
        );
        assert_eq!(
            std::fs::read_to_string(home.join(".codex/hooks.json")).unwrap(),
            orig_codex_hooks
        );
        assert_eq!(
            std::fs::read_to_string(home.join(".codex/config.toml")).unwrap(),
            orig_codex_toml
        );
        assert_eq!(
            std::fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap(),
            orig_opencode_jsonc
        );
        assert_eq!(
            std::fs::read_to_string(home.join(".config/orca/plugins/plugins.lock.json")).unwrap(),
            orig_orca_lock
        );
        assert!(
            !home
                .join(".config/opencode/plugins/agentic-assistant.ts")
                .exists()
        );
        assert!(!home.join(".claude/mods/agentic-assistant").exists());
        assert!(!home.join(".claude/mods/agentic-assistant-panel").exists());
        assert!(!home.join(".claude/mods/agentic-kanban-panel").exists());
        assert!(
            !home
                .join(".codex/plugins/cache/local/agentic-assistant")
                .exists()
        );
        assert!(
            !home
                .join(".gemini/config/plugins/agentic-assistant")
                .exists()
        );
        assert!(
            !home
                .join(".config/orca/plugins/local.agentic-assistant")
                .exists()
        );
    }

    #[test]
    fn encrypted_token_file_roundtrips_with_0600_and_config_set_validates() {
        let temp = TempDir::new().unwrap();
        let token_path = temp.path().join("auth-tokens.enc");
        let tokens = StoredTokens {
            access_token: "tok_secret_value_1234".to_string(),
            refresh_token: Some("ref_5678".to_string()),
            id_token: None,
            token_type: "Bearer".to_string(),
            expires_at_unix: 2_000_000_000,
            issuer_url: "https://auth.example.com".to_string(),
            client_id: "aa-cli".to_string(),
            audience: Some("aa-server".to_string()),
        };

        save_encrypted_tokens_file(&tokens, &token_path).unwrap();
        let raw_bytes = std::fs::read(&token_path).unwrap();
        assert!(!String::from_utf8_lossy(&raw_bytes).contains("tok_secret_value_1234"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = load_encrypted_tokens_file(&token_path).unwrap().unwrap();
        assert_eq!(loaded, tokens);

        // Tampering ciphertext fails decryption loudly.
        let mut tampered = raw_bytes;
        let last = tampered.len() - 1;
        tampered[last] ^= 0xff;
        std::fs::write(&token_path, tampered).unwrap();
        assert!(load_encrypted_tokens_file(&token_path).is_err());

        // `aia config set` updates TOML and validates schema.
        let cfg_path = temp.path().join("config.toml");
        set_config_toml_key(&cfg_path, "modes.ea", "false").unwrap();
        set_config_toml_key(&cfg_path, "hooks.sync_timeout_ms", "1500").unwrap();
        let loaded_cfg =
            AssistantConfig::load_from_paths(Some(&cfg_path), None, &Default::default()).unwrap();
        assert!(!loaded_cfg.modes.ea);
        assert_eq!(loaded_cfg.hooks.sync_timeout_ms, 1500);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn import_memories_scrolls_qdrant_vectors_and_scans_markdown_frontmatter() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = MockServer::builder().listener(listener).start().await;

        let vector_768: Vec<f32> = (0..768).map(|i| (i as f32) * 0.001).collect();
        Mock::given(method("POST"))
            .and(path("/collections/claude_memories/points/scroll"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "result": {
                    "points": [{
                        "id": "pt-1",
                        "vector": vector_768,
                        "payload": {
                            "data": "Use rustls aws-lc-rs",
                            "hash": "abc123",
                            "created_at": "2026-12-09T12:00:00Z",
                            "project": "agentic-assistant",
                            "category": "security",
                            "tags": ["rust", "tls"],
                            "attributed_to": "penguin"
                        }
                    }],
                    "next_page_offset": null
                }
            })))
            .mount(&server)
            .await;

        let qdrant_items = scroll_qdrant_points(&server.uri(), "claude_memories")
            .await
            .unwrap();
        assert_eq!(qdrant_items.len(), 1);
        assert_eq!(qdrant_items[0].embedding.len(), 768);
        assert_eq!(qdrant_items[0].content, "Use rustls aws-lc-rs");
        assert!(qdrant_items[0].metadata_json.contains("abc123"));
        assert!(qdrant_items[0].metadata_json.contains("penguin"));

        let temp = TempDir::new().unwrap();
        let claude_mem_dir = temp.path().join(".claude/projects/demo-repo/memory");
        std::fs::create_dir_all(&claude_mem_dir).unwrap();
        std::fs::write(
            claude_mem_dir.join("feedback_spiffe.md"),
            "---\nname: spiffe-ready\ndescription: Always keep SPIFFE identity support enabled\nmetadata:\n  type: feedback\n---\n\nSupport mTLS SVIDs alongside OIDC JWTs.\n",
        )
        .unwrap();

        let codex_mem_dir = temp.path().join(".codex/memories");
        std::fs::create_dir_all(&codex_mem_dir).unwrap();
        std::fs::write(
            codex_mem_dir.join("notes.md"),
            "Keep Bash 3.2 compatibility.",
        )
        .unwrap();

        let md_items = scan_markdown_memories(temp.path()).unwrap();
        assert_eq!(md_items.len(), 2);
        assert!(md_items.iter().any(|m| m.title == "spiffe-ready"));
        assert!(md_items.iter().any(|m| m.content.contains("Bash 3.2")));
    }

    #[test]
    fn claude_prompt_injects_suggested_tasks_by_default() {
        let cfg = HooksConfig::default();
        let task = TaskJson {
            id: "t-delta".to_string(),
            title: "Queued task item".to_string(),
            description: String::new(),
            status: "in_progress".to_string(),
            task_status: 3,
            priority: "medium".to_string(),
            priority_code: 2,
            domain: "tpm".to_string(),
            domain_code: 3,
            assigned_to: Some("claude".to_string()),
            assignee_user_id: "claude".to_string(),
            tags: Vec::new(),
            linked_files: Vec::new(),
            created_at_unix_ms: 0,
            updated_at_unix_ms: 0,
        };

        let online = HookHttpResponse {
            allow: true,
            injected_context: None,
            suggested_tasks: vec![task.clone()],
            degraded: false,
            ..Default::default()
        };
        let online_out: Value = serde_json::from_str(
            &format_harness_stdout(
                HookHarness::Claude,
                "UserPromptSubmit",
                &online,
                false,
                &cfg,
            )
            .unwrap(),
        )
        .unwrap();
        let online_ctx = online_out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert!(
            online_ctx.contains("Active Tasks:") && online_ctx.contains("Queued task item"),
            "online response must inject suggested_tasks by default: {online_out}"
        );

        let offline_degraded = HookHttpResponse {
            allow: true,
            injected_context: None,
            suggested_tasks: vec![task],
            degraded: true,
            ..Default::default()
        };
        let offline_out: Value = serde_json::from_str(
            &format_harness_stdout(
                HookHarness::Claude,
                "UserPromptSubmit",
                &offline_degraded,
                false,
                &cfg,
            )
            .unwrap(),
        )
        .unwrap();
        let offline_ctx = offline_out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert!(
            offline_ctx.contains("Active Tasks:") && offline_ctx.contains("Queued task item"),
            "degraded offline response should surface Active Tasks fallback: {offline_out}"
        );
    }

    #[test]
    fn antigravity_normalizes_camelcase_lineage_workspace_paths_and_tool_call() {
        use crate::hook::{HookEnvOverrides, normalize_stdin_with_env};

        let cfg = AssistantConfig::default();
        let env = HookEnvOverrides {
            orca_pane_key: Some("orca-pane-99"),
            antigravity_conversation_id: Some("env-conv-fallback"),
            antigravity_root_conversation_id: Some("coord-root-1"),
            ..Default::default()
        };

        let req = normalize_stdin_with_env(
            HookHarness::Antigravity,
            "PreToolUse",
            &json!({
                "conversationId": "worker-1",
                "parentConversationId": "coord-root-1",
                "rootConversationId": "coord-root-1",
                "workspacePaths": ["/ws/project"],
                "lastUserInput": "Fix auth race",
                "invocationNum": 2,
                "initialNumSteps": 10,
                "toolCall": {
                    "name": "edit_file",
                    "args": {
                        "Path": "/ws/project/src/auth.rs",
                        "TargetFile": "/ws/project/src/token.rs"
                    }
                }
            }),
            &cfg,
            &env,
        );
        assert_eq!(req.workspace_root.as_deref(), Some("/ws/project"));
        assert_eq!(req.session_id.as_deref(), Some("worker-1"));
        assert_eq!(
            req.pane_id.as_deref(),
            Some("orca-pane-99::subagent::worker-1")
        );
        assert_eq!(
            req.metadata.get("parent_session_id").map(String::as_str),
            Some("coord-root-1")
        );
        assert_eq!(
            req.metadata.get("agent_id").map(String::as_str),
            Some("worker-1")
        );
        assert_eq!(
            req.metadata.get("invocation_num").map(String::as_str),
            Some("2")
        );
        assert_eq!(req.prompt_text, "Fix auth race");
        assert_eq!(req.tool_name, "edit_file");
        assert_eq!(req.active_file_path, "/ws/project/src/auth.rs");
        assert!(
            req.changed_paths
                .contains(&"/ws/project/src/token.rs".to_string())
        );

        // Without ORCA_PANE_KEY, fallback pane_id anchors on parent_sid instead of duplicating child.
        let no_pane_env = HookEnvOverrides {
            antigravity_root_conversation_id: Some("coord-root-1"),
            ..Default::default()
        };
        let nested_req = normalize_stdin_with_env(
            HookHarness::Antigravity,
            "PreInvocation",
            &json!({
                "conversationId": "worker-2",
                "parentConversationId": "worker-1",
                "workerName": "verifier",
                "workspacePaths": ["/ws/project"]
            }),
            &cfg,
            &no_pane_env,
        );
        assert_eq!(
            nested_req
                .metadata
                .get("parent_session_id")
                .map(String::as_str),
            Some("worker-1")
        );
        assert_eq!(
            nested_req
                .metadata
                .get("root_session_id")
                .map(String::as_str),
            Some("coord-root-1")
        );
        assert_eq!(
            nested_req.pane_id.as_deref(),
            Some("antigravity:worker-1::subagent::verifier")
        );

        // Nested rootConversationId fallback when parentConversationId is absent.
        let root_fallback = normalize_stdin_with_env(
            HookHarness::Antigravity,
            "PreInvocation",
            &json!({
                "conversationId": "worker-3",
                "rootConversationId": "coord-root-1",
                "workspacePaths": ["/ws/project"]
            }),
            &cfg,
            &HookEnvOverrides::default(),
        );
        assert_eq!(
            root_fallback
                .metadata
                .get("parent_session_id")
                .map(String::as_str),
            Some("coord-root-1")
        );
        assert_eq!(
            root_fallback.pane_id.as_deref(),
            Some("antigravity:coord-root-1::subagent::worker-3")
        );

        // run_command CommandLine + error field extraction.
        let cmd_req = normalize_stdin_with_env(
            HookHarness::Antigravity,
            "PostToolUse",
            &json!({
                "conversationId": "worker-1",
                "toolCall": {
                    "name": "run_command",
                    "args": { "CommandLine": "cargo test --lib" }
                },
                "error": "exit status 1"
            }),
            &cfg,
            &HookEnvOverrides::default(),
        );
        assert_eq!(cmd_req.command_line, "cargo test --lib");
        assert_eq!(cmd_req.tool_output_summary, "exit status 1");

        // Swarm/send_message/post_message tool call summaries.
        let msg_req = normalize_stdin_with_env(
            HookHarness::Antigravity,
            "PostToolUse",
            &json!({
                "conversationId": "worker-1",
                "toolCall": {
                    "name": "send_message",
                    "args": { "Recipient": "coord-root-1", "Message": "Tests green" }
                }
            }),
            &cfg,
            &HookEnvOverrides::default(),
        );
        assert_eq!(msg_req.tool_output_summary, "[to coord-root-1] Tests green");

        let swarm_req = normalize_stdin_with_env(
            HookHarness::Antigravity,
            "PostToolUse",
            &json!({
                "conversationId": "coord-root-1",
                "toolCall": {
                    "name": "swarm",
                    "args": { "action": "add", "name": "worker-1", "brief": "Audit hooks" }
                }
            }),
            &cfg,
            &HookEnvOverrides::default(),
        );
        assert_eq!(
            swarm_req.tool_output_summary,
            "[swarm add worker-1] Audit hooks"
        );

        let post_msg_req = normalize_stdin_with_env(
            HookHarness::Antigravity,
            "PostToolUse",
            &json!({
                "conversationId": "worker-1",
                "toolCall": {
                    "name": "post_message",
                    "args": { "message": "Patch ready for review" }
                }
            }),
            &cfg,
            &HookEnvOverrides::default(),
        );
        assert_eq!(post_msg_req.tool_output_summary, "Patch ready for review");
    }

    #[test]
    fn antigravity_transcript_tail_extracts_swarm_messages_and_outputs() {
        use crate::hook::{HookEnvOverrides, normalize_stdin_with_env};

        let temp = TempDir::new().unwrap();
        let transcript = temp.path().join("transcript.jsonl");
        let lines = [
            json!({
                "step_index": 0,
                "source": "SYSTEM_SDK",
                "type": "SYSTEM_MESSAGE",
                "content": "The following is a <SYSTEM_MESSAGE>\n<assistant_context>stale</assistant_context>"
            }),
            json!({
                "step_index": 1,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "content": "<USER_REQUEST>\nInitial brief for worker\n</USER_REQUEST>\n<ADDITIONAL_METADATA>time</ADDITIONAL_METADATA>"
            }),
            json!({
                "step_index": 2,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "content": "Turn 1 response",
                "tool_calls": [{
                    "name": "post_message",
                    "args": { "message": "\"Board update turn 1\"" }
                }]
            }),
            json!({
                "step_index": 3,
                "source": "SWARM",
                "type": "SYSTEM_MESSAGE",
                "content": "Fresh @worker-1 brief from board"
            }),
        ];
        let body = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&transcript, format!("{body}\n")).unwrap();

        let cfg = AssistantConfig::default();
        // PreInvocation with stale lastUserInput picks up fresh swarm message after last model step.
        let pre = normalize_stdin_with_env(
            HookHarness::Antigravity,
            "PreInvocation",
            &json!({
                "conversationId": "worker-1",
                "parentConversationId": "coord-1",
                "invocationNum": 0,
                "lastUserInput": "Initial brief for worker",
                "transcriptPath": transcript.to_string_lossy()
            }),
            &cfg,
            &HookEnvOverrides::default(),
        );
        assert_eq!(pre.prompt_text, "Fresh @worker-1 brief from board");

        // PreInvocation with empty lastUserInput ignores SYSTEM_SDK hook injections.
        let pre_empty = normalize_stdin_with_env(
            HookHarness::Antigravity,
            "PreInvocation",
            &json!({
                "conversationId": "worker-1",
                "parentConversationId": "coord-1",
                "invocationNum": 0,
                "transcriptPath": transcript.to_string_lossy()
            }),
            &cfg,
            &HookEnvOverrides::default(),
        );
        assert_eq!(pre_empty.prompt_text, "Fresh @worker-1 brief from board");

        // PostInvocation with initialNumSteps reads current model response + messaging tool_calls.
        let post = normalize_stdin_with_env(
            HookHarness::Antigravity,
            "PostInvocation",
            &json!({
                "conversationId": "worker-1",
                "parentConversationId": "coord-1",
                "initialNumSteps": 2,
                "transcriptPath": transcript.to_string_lossy()
            }),
            &cfg,
            &HookEnvOverrides::default(),
        );
        assert!(post.tool_output_summary.contains("Turn 1 response"));
        assert!(post.tool_output_summary.contains("Board update turn 1"));

        // Large transcript (> 64 KiB) with multi-byte UTF-8 boundary seeks safely.
        let big_transcript = temp.path().join("big-transcript.jsonl");
        let pad_line = json!({
            "step_index": 0,
            "source": "MODEL",
            "type": "GENERIC",
            "content": format!("{}🦀", "x".repeat(4_000))
        })
        .to_string();
        let mut big = String::new();
        for _ in 0..20 {
            big.push_str(&pad_line);
            big.push('\n');
        }
        big.push_str(
            &json!({
                "step_index": 21,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "content": "Final big tail answer"
            })
            .to_string(),
        );
        big.push('\n');
        std::fs::write(&big_transcript, big).unwrap();

        let big_stop = normalize_stdin_with_env(
            HookHarness::Antigravity,
            "Stop",
            &json!({
                "conversationId": "worker-1",
                "parentConversationId": "coord-1",
                "transcriptPath": big_transcript.to_string_lossy()
            }),
            &cfg,
            &HookEnvOverrides::default(),
        );
        assert_eq!(big_stop.tool_output_summary, "Final big tail answer");
    }

    #[test]
    fn hooks_installer_migrates_legacy_aa_hooks_and_mcp_entries_to_aia() {
        let temp = TempDir::new().unwrap();
        let home = temp.path();

        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(
            home.join(".claude/settings.json"),
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"command -v aa >/dev/null 2>&1 && exec aa hook claude SessionStart || printf '{}\\n'"}]},{"hooks":[{"type":"command","command":"custom-user-hook"}]}]}}"#,
        )
        .unwrap();
        std::fs::write(
            home.join(".claude.json"),
            r#"{"mcpServers":{"agentic-assistant":{"type":"stdio","command":"aa","args":["mcp"],"env":{}}}}"#,
        )
        .unwrap();

        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(
            home.join(".codex/hooks.json"),
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"command -v aa >/dev/null 2>&1 && exec aa hook codex SessionStart || printf '{}\\n'"}]},{"hooks":[{"type":"command","command":"custom-codex-hook"}]}]}}"#,
        )
        .unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            "[mcp_servers.agentic-assistant]\ncommand = \"aa\"\nargs = [\"mcp\"]\n",
        )
        .unwrap();

        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::fs::write(
            home.join(".gemini/config/mcp_config.json"),
            r#"{"mcpServers":{"agentic-assistant":{"type":"stdio","command":"aa","args":["mcp"]}}}"#,
        )
        .unwrap();

        std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
        std::fs::write(
            home.join(".config/opencode/opencode.jsonc"),
            r#"{"mcp":{"agentic-assistant":{"type":"local","command":["aa","mcp"],"enabled":true}}}"#,
        )
        .unwrap();

        install_hooks(home, InstallHarnessTarget::All).unwrap();

        let claude_settings = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
        assert!(claude_settings.contains("custom-user-hook"));
        assert!(claude_settings.contains("aia hook claude SessionStart"));
        assert!(!claude_settings.contains("aa hook claude "));

        let claude_json: Value =
            serde_json::from_str(&std::fs::read_to_string(home.join(".claude.json")).unwrap())
                .unwrap();
        assert_eq!(claude_json["mcpServers"]["mem0"]["command"], "aia");
        assert_eq!(
            claude_json["mcpServers"]["agentic-assistant"]["command"],
            "aia"
        );

        let codex_hooks = std::fs::read_to_string(home.join(".codex/hooks.json")).unwrap();
        assert!(codex_hooks.contains("custom-codex-hook"));
        assert!(codex_hooks.contains("aia hook codex SessionStart"));
        assert!(!codex_hooks.contains("aa hook codex "));

        let codex_toml = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
        assert!(!codex_toml.contains("command = \"aa\""));
        assert!(codex_toml.contains("command = \"aia\""));

        let agy_mcp: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".gemini/config/mcp_config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(agy_mcp["mcpServers"]["agentic-assistant"]["command"], "aia");
        assert_eq!(agy_mcp["mcpServers"]["mem0"]["command"], "aia");

        let oc_after: Value = parse_jsonc(
            &std::fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            oc_after["mcp"]["agentic-assistant"]["command"],
            json!(["aia", "mcp"])
        );
        assert_eq!(oc_after["mcp"]["mem0"]["command"], json!(["aia", "mcp"]));
    }

    #[test]
    fn cli_parses_unified_server_serve_migrate_and_client_subcommands() {
        let serve = Cli::try_parse_from(["aia", "serve"]).unwrap();
        assert!(matches!(serve.command, Command::Serve(_)));

        let serve_custom = Cli::try_parse_from([
            "aia",
            "serve",
            "--no-edge",
            "--grpc-bind",
            "127.0.0.1:50056",
            "--edge-bind",
            "127.0.0.1:3849",
        ])
        .unwrap();
        match serve_custom.command {
            Command::Serve(args) => {
                assert!(args.no_edge);
                assert_eq!(args.grpc_bind.as_deref(), Some("127.0.0.1:50056"));
                assert_eq!(args.edge_bind.as_deref(), Some("127.0.0.1:3849"));
            }
            other => panic!("expected Serve, got {other:?}"),
        }

        let server_default = Cli::try_parse_from(["aia", "server"]).unwrap();
        match server_default.command {
            Command::Server(args) => assert!(args.command.is_none()),
            other => panic!("expected Server, got {other:?}"),
        }

        let server_serve = Cli::try_parse_from(["aia", "server", "serve", "--no-edge"]).unwrap();
        match server_serve.command {
            Command::Server(args) => match args.command {
                Some(aa_daemon::cli::Command::Serve(s)) => assert!(s.no_edge),
                other => panic!("expected Some(Serve), got {other:?}"),
            },
            other => panic!("expected Server, got {other:?}"),
        }

        let server_mig = Cli::try_parse_from(["aia", "server", "migrate", "status"]).unwrap();
        assert!(matches!(
            server_mig.command,
            Command::Server(aa_daemon::cli::ServerArgs {
                command: Some(aa_daemon::cli::Command::Migrate(_))
            })
        ));

        let top_mig = Cli::try_parse_from(["aia", "migrate", "up"]).unwrap();
        assert!(matches!(top_mig.command, Command::Migrate(_)));

        let server_distill = Cli::try_parse_from(["aia", "server", "distill", "--once"]).unwrap();
        assert!(matches!(
            server_distill.command,
            Command::Server(aa_daemon::cli::ServerArgs {
                command: Some(aa_daemon::cli::Command::Distill(_))
            })
        ));

        let server_sync = Cli::try_parse_from(["aia", "server", "sync-all"]).unwrap();
        assert!(matches!(
            server_sync.command,
            Command::Server(aa_daemon::cli::ServerArgs {
                command: Some(aa_daemon::cli::Command::SyncAll)
            })
        ));

        let server_hc = Cli::try_parse_from([
            "aia",
            "server",
            "healthcheck",
            "--url",
            "http://127.0.0.1:3847/api/v1/health",
        ])
        .unwrap();
        assert!(matches!(
            server_hc.command,
            Command::Server(aa_daemon::cli::ServerArgs {
                command: Some(aa_daemon::cli::Command::Healthcheck(_))
            })
        ));

        let edge = Cli::try_parse_from(["aia", "edge", "--bind", "127.0.0.1:3848"]).unwrap();
        assert!(matches!(edge.command, Command::Edge { .. }));

        let client_distill = Cli::try_parse_from(["aia", "distill"]).unwrap();
        assert!(matches!(client_distill.command, Command::Distill(_)));

        let client_hc = Cli::try_parse_from(["aia", "healthcheck", "--json"]).unwrap();
        assert!(matches!(
            client_hc.command,
            Command::Healthcheck { json: true }
        ));
    }
}
