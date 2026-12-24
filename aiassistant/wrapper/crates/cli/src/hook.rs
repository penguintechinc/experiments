//! 5-harness lifecycle hook adapter (`aia hook <claude|codex|antigravity|opencode|orca> <event>`)
//! normalizing stdin JSON into canonical `HookHttpRequest` envelopes and emitting
//! exact per-harness stdout JSON without ever emitting empty stdout.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use aa_edge::dto::{format_state_anchor, now_unix_ms, truncate_chars};
use aa_edge::{HookHttpRequest, HookHttpResponse, RequestContextJson};
use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::config::{AssistantConfig, HooksConfig};
use aa_protocol::enums::{HarnessKind, SeverityCode};
use aa_protocol::proto::{Diagnostic, HandoffRecord, TaskRecord};
use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::backend::{WrapperClient, read_git_branch};

/// Supported CLI hook harness adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum HookHarness {
    /// Anthropic Claude Code.
    Claude,
    /// OpenAI Codex CLI.
    Codex,
    /// Google Gemini CLI / Antigravity.
    #[value(alias = "agy", alias = "gemini")]
    Antigravity,
    /// OpenCode plugin / CLI fallback.
    #[value(alias = "open-code")]
    Opencode,
    /// Orca IDE agent hook adapter.
    Orca,
}

impl HookHarness {
    /// Returns the canonical lowercase harness string forwarded to `aa-edge`.
    pub const fn as_label(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Opencode => "opencode",
            Self::Orca => "orca",
        }
    }

    /// Returns the corresponding protocol [`HarnessKind`] integer code.
    pub const fn to_proto_kind(self) -> HarnessKind {
        match self {
            Self::Claude => HarnessKind::ClaudeCode,
            Self::Codex => HarnessKind::Codex,
            Self::Antigravity => HarnessKind::GeminiCli,
            Self::Opencode => HarnessKind::OpenCode,
            Self::Orca => HarnessKind::GenericMcp,
        }
    }
}

/// Runs `aia hook <harness> <event>`, reading stdin JSON and printing the exact
/// harness-formatted JSON response to stdout.
pub async fn run_hook_command(
    harness: HookHarness,
    event: &str,
    config: &AssistantConfig,
) -> Result<()> {
    if std::env::var("AA_HOOKS_DISABLED")
        .ok()
        .as_deref()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
    {
        let out = format_harness_stdout(
            harness,
            event,
            &HookHttpResponse {
                allow: true,
                ..Default::default()
            },
            false,
            &config.hooks,
        )?;
        println!("{out}");
        return Ok(());
    }

    let mut raw_stdin = String::new();
    let _ = std::io::stdin()
        .take(4 * 1024 * 1024)
        .read_to_string(&mut raw_stdin);
    let stdin_json: Value = if raw_stdin.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(&raw_stdin).unwrap_or_else(|err| {
            tracing::debug!(error = %err, "hook stdin was not valid JSON; using empty payload");
            json!({})
        })
    };

    let stop_hook_active = stdin_json
        .get("stop_hook_active")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let req = normalize_stdin_to_hook_request(harness, event, &stdin_json, config);
    let ws_root = req
        .workspace_root
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let client = WrapperClient::new(config.clone(), ws_root);
    let timeout = Duration::from_millis(config.hooks.sync_timeout_ms.max(250));

    let resp = match client.dispatch_hook(req, timeout).await {
        Ok(r) => r,
        Err(err) => {
            tracing::debug!(
                error = %err,
                harness = harness.as_label(),
                event = %event,
                "hook backend unreachable; degrading gracefully"
            );
            HookHttpResponse {
                allow: true,
                degraded: true,
                error: Some(err.to_string()),
                ..Default::default()
            }
        }
    };

    let out = format_harness_stdout(harness, event, &resp, stop_hook_active, &config.hooks)?;
    println!("{out}");
    Ok(())
}

/// Normalizes harness-specific stdin JSON into a canonical [`HookHttpRequest`].
pub fn normalize_stdin_to_hook_request(
    harness: HookHarness,
    event: &str,
    stdin: &Value,
    config: &AssistantConfig,
) -> HookHttpRequest {
    let workspace_root = first_non_empty_str(
        stdin,
        &[
            "workspace_root",
            "cwd",
            "workspace",
            "directory",
            "worktree",
        ],
    )
    .or_else(|| {
        std::env::var("AA_WORKSPACE_ROOT")
            .ok()
            .filter(|s| !s.trim().is_empty())
    })
    .or_else(|| {
        std::env::current_dir()
            .ok()
            .map(|p| p.display().to_string())
    })
    .unwrap_or_default();

    let base_session_id = first_non_empty_str(
        stdin,
        &["session_id", "sessionId", "conversation_id", "thread_id"],
    )
    .or_else(|| {
        std::env::var("AA_SESSION_ID")
            .ok()
            .filter(|s| !s.trim().is_empty())
    })
    .unwrap_or_else(|| "default".to_string());

    let canonical_event = canonical_hook_event(event);
    let agent_id =
        first_non_empty_str(stdin, &["agent_id", "subagent_id", "agentId", "subagentId"]).or_else(
            || {
                std::env::var("AA_SUBAGENT_ID")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            },
        );
    let agent_type =
        first_non_empty_str(stdin, &["agent_type", "subagent_type", "agentType", "role"]);
    let explicit_parent_sid = first_non_empty_str(
        stdin,
        &[
            "parent_session_id",
            "parentSessionId",
            "parent_conversation_id",
        ],
    );

    let mut metadata: std::collections::BTreeMap<String, String> = Default::default();
    let is_subagent_event = matches!(canonical_event.as_str(), "SubagentStart" | "SubagentStop");
    let effective_agent_id = agent_id.or_else(|| {
        is_subagent_event.then(|| agent_type.clone().unwrap_or_else(|| "subagent".to_string()))
    });

    let session_id = if let Some(ref aid) = effective_agent_id {
        let parent_sid = explicit_parent_sid
            .clone()
            .unwrap_or_else(|| base_session_id.clone());
        metadata.insert("parent_session_id".to_string(), parent_sid.clone());
        metadata.insert("agent_id".to_string(), aid.clone());
        if let Some(ref at) = agent_type {
            metadata.insert("agent_type".to_string(), at.clone());
        }
        format!("{parent_sid}::subagent::{aid}")
    } else if let Some(ref parent_sid) = explicit_parent_sid {
        metadata.insert("parent_session_id".to_string(), parent_sid.clone());
        metadata.insert("agent_id".to_string(), base_session_id.clone());
        if let Some(ref at) = agent_type {
            metadata.insert("agent_type".to_string(), at.clone());
        }
        base_session_id.clone()
    } else {
        base_session_id.clone()
    };

    let base_pane_id = first_non_empty_str(stdin, &["pane_id", "orca_pane_key", "terminal_id"])
        .or_else(|| {
            std::env::var("ORCA_PANE_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            std::env::var("AA_PANE_ID")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| format!("{}:{base_session_id}", harness.as_label()));

    let pane_id = if let Some(ref aid) = effective_agent_id {
        format!("{base_pane_id}::subagent::{aid}")
    } else {
        base_pane_id
    };

    let tool_name =
        first_non_empty_str(stdin, &["tool_name", "tool", "toolName"]).unwrap_or_default();
    let prompt_text = first_non_empty_str(
        stdin,
        &[
            "prompt_text",
            "prompt",
            "user_prompt",
            "userMessage",
            "message",
            "last_assistant_message",
            "summary",
        ],
    )
    .map(|s| truncate_chars(&s, 2_000))
    .unwrap_or_default();

    let tool_input = stdin
        .get("tool_input")
        .or_else(|| stdin.get("arguments"))
        .or_else(|| stdin.get("input"))
        .or_else(|| stdin.get("args"))
        .cloned();
    let tool_output = stdin
        .get("tool_output")
        .or_else(|| stdin.get("tool_response"))
        .or_else(|| stdin.get("result"))
        .or_else(|| stdin.get("output"))
        .cloned();

    let mut changed_paths = Vec::new();
    if let Some(arr) = stdin.get("changed_paths").and_then(Value::as_array) {
        for item in arr {
            if let Some(p) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                push_unique(&mut changed_paths, p.to_string());
            }
        }
    }
    if let Some(ref input_val) = tool_input {
        collect_paths_from_value(input_val, &mut changed_paths);
    }
    if let Some(active) = first_non_empty_str(stdin, &["active_file_path", "file_path", "filePath"])
    {
        push_unique(&mut changed_paths, active);
    }

    let active_file_path =
        first_non_empty_str(stdin, &["active_file_path", "file_path", "filePath"])
            .or_else(|| changed_paths.first().cloned())
            .unwrap_or_default();

    let command_line = first_non_empty_str(stdin, &["command_line", "command"])
        .or_else(|| {
            tool_input
                .as_ref()
                .and_then(|v| first_non_empty_str(v, &["command", "cmd"]))
        })
        .map(|s| truncate_chars(&s, 500))
        .unwrap_or_default();

    let tool_output_summary = first_non_empty_str(stdin, &["tool_output_summary"])
        .or_else(|| {
            tool_output.as_ref().map(|v| match v {
                Value::String(s) => truncate_chars(s.trim(), 400),
                other => truncate_chars(&other.to_string(), 400),
            })
        })
        .unwrap_or_default();

    let git_branch = first_non_empty_str(stdin, &["git_branch"])
        .unwrap_or_else(|| read_git_branch(&PathBuf::from(&workspace_root)));

    HookHttpRequest {
        api_version: SUPPORTED_API_VERSION.to_string(),
        context: Some(RequestContextJson {
            workspace_root: workspace_root.clone(),
            session_id: session_id.clone(),
            pane_id: pane_id.clone(),
            harness_kind: Some(harness.to_proto_kind().as_i32()),
            harness: Some(harness.as_label().to_string()),
            request_id: uuid::Uuid::new_v4().to_string(),
            ..Default::default()
        }),
        hook_event: canonical_event,
        harness: Some(harness.as_label().to_string()),
        harness_kind: Some(harness.to_proto_kind().as_i32()),
        session_id: Some(session_id),
        pane_id: Some(pane_id),
        workspace_root: Some(workspace_root),
        tool_name,
        prompt_text,
        active_file_path,
        changed_paths,
        command_line,
        tool_output_summary,
        token_budget: config.hooks.recall_token_budget,
        git_branch,
        timestamp_unix_ms: now_unix_ms(),
        tool_input,
        tool_output,
        metadata,
        ..Default::default()
    }
}

/// Formats the canonical [`HookHttpResponse`] into the exact JSON stdout schema
/// required by the target harness (`claude`, `codex`, `antigravity`, `opencode`, `orca`).
pub fn format_harness_stdout(
    harness: HookHarness,
    raw_event: &str,
    resp: &HookHttpResponse,
    stop_hook_active: bool,
    hooks_cfg: &HooksConfig,
) -> Result<String> {
    let event = canonical_hook_event(raw_event);
    let out_val = match harness {
        HookHarness::Opencode | HookHarness::Orca => serde_json::to_value(resp)?,
        HookHarness::Claude | HookHarness::Codex => {
            format_claude_or_codex(&event, resp, stop_hook_active, hooks_cfg)
        }
        HookHarness::Antigravity => format_antigravity(&event, resp, stop_hook_active, hooks_cfg),
    };
    let serialized = serde_json::to_string(&out_val)?;
    if serialized.trim().is_empty() {
        bail!("formatter produced empty stdout");
    }
    Ok(serialized)
}

fn format_claude_or_codex(
    event: &str,
    resp: &HookHttpResponse,
    stop_hook_active: bool,
    hooks_cfg: &HooksConfig,
) -> Value {
    match event {
        "SubagentStop" => json!({}),
        "Stop" => {
            if stop_hook_active {
                return json!({});
            }
            if let Some(reason) = build_stop_reason(resp, hooks_cfg) {
                json!({
                    "decision": "block",
                    "reason": reason
                })
            } else {
                json!({})
            }
        }
        "PreCompact" => {
            let anchor = resp
                .state_anchor
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| synthesize_anchor(resp));
            if anchor.trim().is_empty() {
                json!({})
            } else {
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreCompact",
                        "additionalContext": anchor
                    }
                })
            }
        }
        "PreToolUse" => {
            if !resp.allow {
                let reason = resp
                    .block_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Blocked by Agentic Assistant policy rule");
                return json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "permissionDecision": "deny",
                        "permissionDecisionReason": reason
                    }
                });
            }
            let ctx = render_additional_context(resp);
            if ctx.is_empty() {
                json!({})
            } else {
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "additionalContext": ctx
                    }
                })
            }
        }
        "UserPromptSubmit" => {
            if !resp.allow {
                let reason = resp
                    .block_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Prompt blocked by Agentic Assistant policy");
                return json!({
                    "decision": "block",
                    "reason": reason
                });
            }
            let ctx = render_additional_context(resp);
            if ctx.is_empty() {
                json!({})
            } else {
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "UserPromptSubmit",
                        "additionalContext": ctx
                    }
                })
            }
        }
        other => {
            let ctx = render_additional_context(resp);
            if ctx.is_empty() {
                json!({})
            } else {
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": other,
                        "additionalContext": ctx
                    }
                })
            }
        }
    }
}

fn format_antigravity(
    event: &str,
    resp: &HookHttpResponse,
    stop_hook_active: bool,
    hooks_cfg: &HooksConfig,
) -> Value {
    match event {
        // Antigravity PreToolUse MUST ALWAYS output `{"decision":"allow"}`.
        // Warnings are already queued in edge/server session state for PostInvocation.
        "PreToolUse" => json!({ "decision": "allow" }),
        // Antigravity PostToolUse MUST ALWAYS output `{}`.
        "PostToolUse" => json!({}),
        "SubagentStop" => json!({}),
        "Stop" => {
            if stop_hook_active {
                return json!({});
            }
            if let Some(reason) = build_stop_reason(resp, hooks_cfg) {
                json!({
                    "decision": "continue",
                    "reason": reason
                })
            } else {
                json!({})
            }
        }
        // SessionStart / PreInvocation / PostInvocation inject systemMessage steps.
        _ => {
            let msg = if event == "PreCompact" {
                resp.state_anchor
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| render_additional_context(resp))
            } else {
                render_additional_context(resp)
            };
            if msg.is_empty() {
                json!({})
            } else {
                json!({
                    "injectSteps": [{
                        "systemMessage": {
                            "systemMessage": msg
                        }
                    }]
                })
            }
        }
    }
}

fn build_stop_reason(resp: &HookHttpResponse, hooks_cfg: &HooksConfig) -> Option<String> {
    let mut reasons = Vec::new();
    if !resp.allow {
        if let Some(ref reason) = resp.block_reason
            && !reason.trim().is_empty()
        {
            reasons.push(reason.trim().to_string());
        } else {
            reasons.push("Agentic Assistant stop gate check failed".to_string());
        }
    }
    if hooks_cfg.stop_nag_docs {
        for hit in &resp.doc_watch_hits {
            if hit.is_stale {
                reasons.push(format!(
                    "Doc watch stale: {} ({})",
                    hit.doc_path, hit.reason
                ));
            }
        }
    }
    if hooks_cfg.stop_nag_arch {
        for diag in &resp.diagnostics {
            let severe = matches!(
                SeverityCode::try_from(diag.severity_code),
                Ok(SeverityCode::Error | SeverityCode::Critical)
            );
            if severe {
                reasons.push(format!("[{}] {}", diag.rule_code, diag.message));
            }
        }
    }
    if reasons.is_empty() {
        None
    } else {
        Some(reasons.join(" | "))
    }
}

fn render_additional_context(resp: &HookHttpResponse) -> String {
    let mut sections = Vec::new();
    let injected_has_memories = resp
        .injected_context
        .as_deref()
        .is_some_and(|ctx| ctx.contains("Recalled Context:"));
    let injected_has_tasks = resp
        .injected_context
        .as_deref()
        .is_some_and(|ctx| ctx.contains("Active Tasks:"));
    if let Some(ref ctx) = resp.injected_context
        && !ctx.trim().is_empty()
    {
        sections.push(ctx.trim().to_string());
    }
    if !injected_has_memories && !resp.recalled_memories.is_empty() {
        let items: Vec<String> = resp
            .recalled_memories
            .iter()
            .take(8)
            .map(|m| {
                if m.title.trim().is_empty() {
                    format!("- {}", truncate_chars(&m.content, 200))
                } else {
                    format!("- {}: {}", m.title, truncate_chars(&m.content, 180))
                }
            })
            .collect();
        sections.push(format!("Recalled Context:\n{}", items.join("\n")));
    }

    if !injected_has_tasks && !resp.suggested_tasks.is_empty() {
        let items: Vec<String> = resp
            .suggested_tasks
            .iter()
            .take(6)
            .map(|t| {
                let owner = t
                    .assigned_to
                    .as_deref()
                    .map(|o| format!(" (@{o})"))
                    .unwrap_or_default();
                format!("- [{}] {}{owner}", t.status, t.title)
            })
            .collect();
        sections.push(format!("Active Tasks:\n{}", items.join("\n")));
    }

    if !resp.active_handoffs.is_empty() {
        let items: Vec<String> = resp
            .active_handoffs
            .iter()
            .take(4)
            .map(|h| {
                let from = if h.from_pane_id.trim().is_empty() {
                    String::new()
                } else {
                    format!(" from {}", h.from_pane_id)
                };
                format!("- {}{from}: {}", h.title, truncate_chars(&h.summary, 160))
            })
            .collect();
        sections.push(format!("Inbound Handoffs:\n{}", items.join("\n")));
    }

    if !resp.warnings.is_empty() {
        let items: Vec<String> = resp.warnings.iter().map(|w| format!("- {w}")).collect();
        sections.push(format!("Warnings:\n{}", items.join("\n")));
    }
    if !resp.diagnostics.is_empty() {
        let items: Vec<String> = resp
            .diagnostics
            .iter()
            .take(5)
            .map(|d| format!("- [{}] {} ({})", d.rule_code, d.message, d.file_path))
            .collect();
        sections.push(format!("Diagnostics:\n{}", items.join("\n")));
    }
    if !resp.doc_watch_hits.is_empty() {
        let items: Vec<String> = resp
            .doc_watch_hits
            .iter()
            .filter(|h| h.is_stale)
            .take(4)
            .map(|h| format!("- {}: {}", h.doc_path, h.reason))
            .collect();
        if !items.is_empty() {
            sections.push(format!("Stale Doc Watches:\n{}", items.join("\n")));
        }
    }
    if !resp.peer_activities.is_empty() {
        let items: Vec<String> = resp
            .peer_activities
            .iter()
            .take(4)
            .map(|p| format!("- {} ({}): {}", p.pane_id, p.active_file_path, p.summary))
            .collect();
        sections.push(format!("Peer Pane Activity:\n{}", items.join("\n")));
    }

    if !sections.is_empty() {
        sections.push(
            "Agentic Assistant MCP: more memories, tasks, and code-graph context available via `aa_discover` / `aa_exec` (or `aia` CLI)."
                .to_string(),
        );
    }

    sections.join("\n\n")
}

fn synthesize_anchor(resp: &HookHttpResponse) -> String {
    if resp.injected_context.is_none()
        && resp.suggested_tasks.is_empty()
        && resp.active_handoffs.is_empty()
        && resp.diagnostics.is_empty()
    {
        return String::new();
    }
    let tasks: Vec<TaskRecord> = resp
        .suggested_tasks
        .iter()
        .map(|t| TaskRecord {
            id: t.id.clone(),
            title: t.title.clone(),
            task_status: t.task_status,
            assignee_user_id: t.assignee_user_id.clone(),
            ..Default::default()
        })
        .collect();
    let handoffs: Vec<HandoffRecord> = resp
        .active_handoffs
        .iter()
        .map(|h| HandoffRecord {
            id: h.id.clone(),
            title: h.title.clone(),
            summary: h.summary.clone(),
            ..Default::default()
        })
        .collect();
    let diags: Vec<Diagnostic> = resp
        .diagnostics
        .iter()
        .map(|d| Diagnostic {
            rule_code: d.rule_code.clone(),
            message: d.message.clone(),
            ..Default::default()
        })
        .collect();
    format_state_anchor(
        "session",
        "",
        resp.injected_context.as_deref(),
        &tasks,
        &handoffs,
        &diags,
        &BTreeSet::new(),
    )
}

fn canonical_hook_event(raw: &str) -> String {
    match raw
        .trim()
        .to_ascii_lowercase()
        .replace(['-', '_'], "")
        .as_str()
    {
        "sessionstart" => "SessionStart".to_string(),
        "userpromptsubmit" => "UserPromptSubmit".to_string(),
        "preinvocation" => "PreInvocation".to_string(),
        "postinvocation" => "PostInvocation".to_string(),
        "pretooluse" => "PreToolUse".to_string(),
        "posttooluse" => "PostToolUse".to_string(),
        "precompact" => "PreCompact".to_string(),
        "postcompact" => "PostCompact".to_string(),
        "stop" => "Stop".to_string(),
        "subagentstart" => "SubagentStart".to_string(),
        "subagentstop" => "SubagentStop".to_string(),
        _ => raw.trim().to_string(),
    }
}

fn first_non_empty_str(obj: &Value, keys: &[&str]) -> Option<String> {
    let map = obj.as_object()?;
    for key in keys {
        if let Some(s) = map.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn collect_paths_from_value(val: &Value, out: &mut Vec<String>) {
    let Some(obj) = val.as_object() else {
        return;
    };
    for key in [
        "filePath",
        "file_path",
        "path",
        "notebook_path",
        "target_file",
    ] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                push_unique(out, trimmed.to_string());
            }
        }
    }
    if let Some(arr) = obj.get("paths").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                push_unique(out, s.to_string());
            }
        }
    }
    if let Some(arr) = obj.get("edits").and_then(Value::as_array) {
        for item in arr {
            collect_paths_from_value(item, out);
        }
    }
}

fn push_unique(vec: &mut Vec<String>, item: String) {
    if !vec.iter().any(|existing| existing == &item) {
        vec.push(item);
    }
}
