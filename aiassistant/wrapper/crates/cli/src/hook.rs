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
        .or_else(|| stdin_json.get("continuationActive"))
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

/// Optional environment variable snapshot injected into hook normalization for
/// race-free unit testing without mutating process-global state.
#[derive(Debug, Default, Clone)]
pub struct HookEnvOverrides<'a> {
    pub workspace_root: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub antigravity_conversation_id: Option<&'a str>,
    pub antigravity_root_conversation_id: Option<&'a str>,
    pub subagent_id: Option<&'a str>,
    pub orca_pane_key: Option<&'a str>,
    pub pane_id: Option<&'a str>,
}

/// Normalizes harness-specific stdin JSON into a canonical [`HookHttpRequest`].
pub fn normalize_stdin_to_hook_request(
    harness: HookHarness,
    event: &str,
    stdin: &Value,
    config: &AssistantConfig,
) -> HookHttpRequest {
    let ws_env = std::env::var("AA_WORKSPACE_ROOT").ok();
    let sess_env = std::env::var("AA_SESSION_ID").ok();
    let agy_conv_env = std::env::var("ANTIGRAVITY_CONVERSATION_ID").ok();
    let agy_root_env = std::env::var("ANTIGRAVITY_ROOT_CONVERSATION_ID").ok();
    let subagent_env = std::env::var("AA_SUBAGENT_ID").ok();
    let orca_pane_env = std::env::var("ORCA_PANE_KEY").ok();
    let pane_env = std::env::var("AA_PANE_ID").ok();

    normalize_stdin_with_env(
        harness,
        event,
        stdin,
        config,
        &HookEnvOverrides {
            workspace_root: non_empty_ref(&ws_env),
            session_id: non_empty_ref(&sess_env),
            antigravity_conversation_id: non_empty_ref(&agy_conv_env),
            antigravity_root_conversation_id: non_empty_ref(&agy_root_env),
            subagent_id: non_empty_ref(&subagent_env),
            orca_pane_key: non_empty_ref(&orca_pane_env),
            pane_id: non_empty_ref(&pane_env),
        },
    )
}

/// Normalizes harness-specific stdin JSON using explicit environment overrides.
pub fn normalize_stdin_with_env(
    harness: HookHarness,
    event: &str,
    stdin: &Value,
    config: &AssistantConfig,
    env: &HookEnvOverrides<'_>,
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
    .or_else(|| first_non_empty_array_str(stdin, &["workspacePaths", "workspace_paths"]))
    .or_else(|| {
        env.workspace_root
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    })
    .or_else(|| {
        std::env::current_dir()
            .ok()
            .map(|p| p.display().to_string())
    })
    .unwrap_or_default();

    let base_session_id = first_non_empty_str(
        stdin,
        &[
            "session_id",
            "sessionId",
            "conversation_id",
            "conversationId",
            "thread_id",
        ],
    )
    .or_else(|| {
        env.session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    })
    .or_else(|| {
        (harness == HookHarness::Antigravity)
            .then_some(env.antigravity_conversation_id)
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    })
    .unwrap_or_else(|| "default".to_string());

    let root_conversation_id =
        first_non_empty_str(stdin, &["root_conversation_id", "rootConversationId"]).or_else(|| {
            (harness == HookHarness::Antigravity)
                .then_some(env.antigravity_root_conversation_id)
                .flatten()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        });

    let canonical_event = canonical_hook_event(event);
    let agent_id = first_non_empty_str(
        stdin,
        &[
            "agent_id",
            "subagent_id",
            "agentId",
            "subagentId",
            "workerName",
            "worker_name",
            "rosterName",
            "roster_name",
        ],
    )
    .or_else(|| {
        env.subagent_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    });
    let agent_type = first_non_empty_str(
        stdin,
        &[
            "agent_type",
            "subagent_type",
            "agentType",
            "role",
            "workerName",
            "worker_name",
            "rosterName",
            "roster_name",
        ],
    );
    let explicit_parent_sid = first_non_empty_str(
        stdin,
        &[
            "parent_session_id",
            "parentSessionId",
            "parent_conversation_id",
            "parentConversationId",
        ],
    )
    .or_else(|| {
        root_conversation_id
            .as_ref()
            .filter(|root| *root != &base_session_id && base_session_id != "default")
            .cloned()
    });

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
        if let Some(ref root_cid) = root_conversation_id
            && root_cid != &parent_sid
        {
            metadata.insert("root_session_id".to_string(), root_cid.clone());
        }
        format!("{parent_sid}::subagent::{aid}")
    } else if let Some(ref parent_sid) = explicit_parent_sid {
        metadata.insert("parent_session_id".to_string(), parent_sid.clone());
        metadata.insert("agent_id".to_string(), base_session_id.clone());
        if let Some(ref at) = agent_type {
            metadata.insert("agent_type".to_string(), at.clone());
        }
        if let Some(ref root_cid) = root_conversation_id
            && root_cid != parent_sid
        {
            metadata.insert("root_session_id".to_string(), root_cid.clone());
        }
        base_session_id.clone()
    } else {
        base_session_id.clone()
    };

    let invocation_num = stdin
        .get("invocationNum")
        .or_else(|| stdin.get("invocation_num"))
        .and_then(Value::as_u64);
    if let Some(n) = invocation_num {
        metadata.insert("invocation_num".to_string(), n.to_string());
    }
    if let Some(reason) = first_non_empty_str(stdin, &["terminationReason", "termination_reason"]) {
        metadata.insert("termination_reason".to_string(), reason);
    }
    let initial_num_steps = stdin
        .get("initialNumSteps")
        .or_else(|| stdin.get("initial_num_steps"))
        .and_then(Value::as_u64);

    let subagent_pane_id_suffix = effective_agent_id.as_deref().or_else(|| {
        explicit_parent_sid
            .as_ref()
            .map(|_| base_session_id.as_str())
    });

    let explicit_base_pane_id =
        first_non_empty_str(stdin, &["pane_id", "orca_pane_key", "terminal_id"])
            .or_else(|| {
                env.orca_pane_key
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .or_else(|| {
                env.pane_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            });

    let pane_id = if let Some(base_pane_id) = explicit_base_pane_id {
        if let Some(suffix) = subagent_pane_id_suffix {
            format!("{base_pane_id}::subagent::{suffix}")
        } else {
            base_pane_id
        }
    } else if let Some(ref aid) = effective_agent_id {
        let pane_anchor = explicit_parent_sid.as_deref().unwrap_or(&base_session_id);
        format!("{}:{pane_anchor}::subagent::{aid}", harness.as_label())
    } else if let Some(ref parent_sid) = explicit_parent_sid {
        format!(
            "{}:{parent_sid}::subagent::{base_session_id}",
            harness.as_label()
        )
    } else {
        format!("{}:{base_session_id}", harness.as_label())
    };

    let tool_call_obj = stdin.get("toolCall").or_else(|| stdin.get("tool_call"));
    let tool_name = first_non_empty_str(stdin, &["tool_name", "tool", "toolName"])
        .or_else(|| {
            tool_call_obj.and_then(|tc| first_non_empty_str(tc, &["name", "toolName", "tool_name"]))
        })
        .unwrap_or_default();

    let tool_input = stdin
        .get("tool_input")
        .or_else(|| stdin.get("arguments"))
        .or_else(|| stdin.get("input"))
        .or_else(|| stdin.get("args"))
        .cloned()
        .or_else(|| {
            tool_call_obj.and_then(|tc| {
                tc.get("args")
                    .or_else(|| tc.get("arguments"))
                    .or_else(|| tc.get("input"))
                    .cloned()
                    .or_else(|| {
                        tc.get("argumentsJson")
                            .or_else(|| tc.get("arguments_json"))
                            .and_then(Value::as_str)
                            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    })
            })
        });
    let tool_output = stdin
        .get("tool_output")
        .or_else(|| stdin.get("tool_response"))
        .or_else(|| stdin.get("result"))
        .or_else(|| stdin.get("output"))
        .cloned();

    let mut prompt_text = first_non_empty_str(
        stdin,
        &[
            "prompt_text",
            "prompt",
            "user_prompt",
            "userMessage",
            "lastUserInput",
            "last_user_input",
            "message",
            "last_assistant_message",
            "summary",
        ],
    )
    .map(|s| truncate_chars(&s, 2_000))
    .unwrap_or_default();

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

    let command_line = first_non_empty_str(stdin, &["command_line", "command", "CommandLine"])
        .or_else(|| {
            tool_input.as_ref().and_then(|v| {
                first_non_empty_str(v, &["command", "cmd", "CommandLine", "command_line"])
            })
        })
        .map(|s| truncate_chars(&s, 500))
        .unwrap_or_default();

    let mut tool_output_summary = first_non_empty_str(
        stdin,
        &[
            "tool_output_summary",
            "last_assistant_message",
            "lastAssistantMessage",
            "error",
        ],
    )
    .map(|s| truncate_chars(&s, 1_200))
    .or_else(|| {
        tool_output.as_ref().map(|v| match v {
            Value::String(s) => truncate_chars(s.trim(), 400),
            other => truncate_chars(&other.to_string(), 400),
        })
    })
    .or_else(|| {
        tool_input
            .as_ref()
            .and_then(|v| extract_message_tool_summary(&tool_name, v))
    })
    .unwrap_or_default();

    let should_tail_transcript = matches!(
        canonical_event.as_str(),
        "SessionStart"
            | "PreInvocation"
            | "PostInvocation"
            | "Stop"
            | "SubagentStart"
            | "SubagentStop"
    ) && !(canonical_event == "PreInvocation"
        && invocation_num.is_some_and(|n| n > 0));

    if should_tail_transcript
        && let Some(transcript_path) =
            first_non_empty_str(stdin, &["transcriptPath", "transcript_path"])
        && let Some(tail) =
            read_transcript_tail(std::path::Path::new(&transcript_path), initial_num_steps)
    {
        if let Some(msg) = tail.latest_inbound_message {
            let trimmed_msg = truncate_chars(&msg, 2_000);
            let prefer_fresh_inbound = canonical_event == "PreInvocation"
                && invocation_num.is_none_or(|n| n == 0)
                && tail.fresh_inbound_after_last_model
                && trimmed_msg != prompt_text;
            if prompt_text.is_empty() || prefer_fresh_inbound {
                prompt_text = trimmed_msg;
            }
        }
        if matches!(
            canonical_event.as_str(),
            "PostInvocation" | "Stop" | "SubagentStop"
        ) && tool_output_summary.is_empty()
            && let Some(out) = tail.latest_model_output
        {
            tool_output_summary = truncate_chars(&out, 1_600);
        }
    }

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
            "Agentic Assistant MCP: more memories, tasks, and code-graph context available via `aa_discover` / `aa_exec` (or `aia` CLI). Use repo `forum` topics for intra-repo context, plans, tasks, and swarm updates (operator-monitored). Use `dm` strictly for unicast point-to-point messages (intra- or inter-repo). Only EA preferences and explicit DMs cross repo boundaries."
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

const MAX_TRANSCRIPT_TAIL_BYTES: u64 = 65_536;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct TranscriptTail {
    latest_inbound_message: Option<String>,
    fresh_inbound_after_last_model: bool,
    latest_model_output: Option<String>,
}

fn non_empty_ref(opt: &Option<String>) -> Option<&str> {
    opt.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn first_non_empty_array_str(obj: &Value, keys: &[&str]) -> Option<String> {
    let map = obj.as_object()?;
    for key in keys {
        if let Some(arr) = map.get(*key).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
    }
    None
}

fn is_message_or_swarm_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    matches!(
        lower.as_str(),
        "send_message" | "post_message" | "swarm" | "invoke_subagent"
    ) || lower.contains("message")
        || lower.contains("board")
        || lower.contains("swarm")
}

fn extract_arg_str(obj: &Value, keys: &[&str]) -> Option<String> {
    let map = obj.as_object()?;
    for key in keys {
        if let Some(raw) = map.get(*key).and_then(Value::as_str) {
            let unquoted = unwrap_json_string_literal(raw);
            let trimmed = unquoted.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn unwrap_json_string_literal(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && trimmed.starts_with('"')
        && trimmed.ends_with('"')
        && let Ok(parsed) = serde_json::from_str::<String>(trimmed)
    {
        return parsed;
    }
    raw.to_string()
}

fn extract_message_tool_summary(tool_name: &str, tool_input: &Value) -> Option<String> {
    if !is_message_or_swarm_tool(tool_name) {
        return None;
    }
    let body = extract_arg_str(
        tool_input,
        &[
            "Message", "message", "brief", "Brief", "Prompt", "prompt", "content", "Content",
            "text", "Text", "body", "Body", "summary", "Summary",
        ],
    )?;
    let lower = tool_name.trim().to_ascii_lowercase();
    let formatted = if lower == "swarm" || lower.contains("swarm") {
        let action = extract_arg_str(tool_input, &["action", "Action"]).unwrap_or_default();
        let name = extract_arg_str(tool_input, &["name", "Name"]).unwrap_or_default();
        let label = [action.as_str(), name.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if label.is_empty() {
            format!("[swarm] {body}")
        } else {
            format!("[swarm {label}] {body}")
        }
    } else if lower == "send_message" {
        if let Some(recipient) = extract_arg_str(tool_input, &["Recipient", "recipient"]) {
            format!("[to {recipient}] {body}")
        } else {
            body
        }
    } else if lower == "invoke_subagent" {
        if let Some(role) = extract_arg_str(
            tool_input,
            &["Role", "role", "TypeName", "type_name", "typeName"],
        ) {
            format!("[subagent {role}] {body}")
        } else {
            body
        }
    } else {
        body
    };
    Some(truncate_chars(&formatted, 1_200))
}

fn read_transcript_tail(
    path: &std::path::Path,
    initial_num_steps: Option<u64>,
) -> Option<TranscriptTail> {
    use std::io::{Seek, SeekFrom};

    let mut file = std::fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let skipped_head = file_len > MAX_TRANSCRIPT_TAIL_BYTES;
    if skipped_head {
        file.seek(SeekFrom::Start(file_len - MAX_TRANSCRIPT_TAIL_BYTES))
            .ok()?;
    }

    let mut buf = Vec::new();
    file.take(MAX_TRANSCRIPT_TAIL_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    let raw = String::from_utf8_lossy(&buf);
    let content = if skipped_head {
        raw.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        raw.as_ref()
    };

    let mut entries = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed)
            && val.is_object()
        {
            entries.push(val);
        }
    }
    if entries.is_empty() {
        return None;
    }

    let mut last_inbound_idx: Option<usize> = None;
    let mut latest_inbound_message: Option<String> = None;
    let mut last_model_idx: Option<usize> = None;
    let mut model_outputs: Vec<(usize, Option<u64>, String)> = Vec::new();

    for (idx, entry) in entries.iter().enumerate() {
        if let Some(msg) = extract_inbound_message(entry) {
            last_inbound_idx = Some(idx);
            latest_inbound_message = Some(msg);
        }
        if let Some(out) = extract_model_output(entry) {
            last_model_idx = Some(idx);
            let step_idx = entry
                .get("step_index")
                .or_else(|| entry.get("stepIndex"))
                .and_then(Value::as_u64);
            model_outputs.push((idx, step_idx, out));
        } else if entry
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("PLANNER_RESPONSE"))
        {
            last_model_idx = Some(idx);
        }
    }

    let fresh_inbound_after_last_model = match (last_inbound_idx, last_model_idx) {
        (Some(_), None) => true,
        (Some(in_idx), Some(mod_idx)) => in_idx > mod_idx,
        (None, _) => false,
    };

    let latest_model_output = if let Some(min_step) = initial_num_steps {
        model_outputs
            .iter()
            .rev()
            .find(|(_, step, _)| step.is_some_and(|s| s >= min_step))
            .map(|(_, _, text)| text.clone())
    } else if let Some(in_idx) = last_inbound_idx {
        model_outputs
            .iter()
            .rev()
            .find(|(idx, _, _)| *idx > in_idx)
            .or_else(|| model_outputs.last())
            .map(|(_, _, text)| text.clone())
    } else {
        model_outputs.last().map(|(_, _, text)| text.clone())
    };

    Some(TranscriptTail {
        latest_inbound_message,
        fresh_inbound_after_last_model,
        latest_model_output,
    })
}

fn is_hook_injected_system_message(obj: &Value, text: &str) -> bool {
    if obj
        .get("source")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("SYSTEM_SDK"))
    {
        return true;
    }
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("the following is a <system_message>")
        || lower.starts_with("the following system message was injected")
        || lower.contains("<assistant_context>")
}

fn extract_inbound_message(obj: &Value) -> Option<String> {
    let source_upper = obj
        .get("source")
        .and_then(Value::as_str)
        .map(str::to_ascii_uppercase)
        .unwrap_or_default();
    let type_upper = obj
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_ascii_uppercase)
        .unwrap_or_default();
    let role_lower = obj
        .get("role")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    if matches!(source_upper.as_str(), "MODEL" | "ASSISTANT" | "SYSTEM_SDK")
        || matches!(type_upper.as_str(), "PLANNER_RESPONSE" | "GENERIC")
        || matches!(role_lower.as_str(), "assistant" | "tool")
    {
        return None;
    }

    let raw_text = first_non_empty_str(obj, &["content", "message", "text"])?;
    if is_hook_injected_system_message(obj, &raw_text) {
        return None;
    }

    let is_known_inbound_type = matches!(
        type_upper.as_str(),
        "USER_INPUT"
            | "MESSAGE"
            | "AGENT_MESSAGE"
            | "SWARM_MESSAGE"
            | "BOARD_MESSAGE"
            | "INCOMING_MESSAGE"
            | "INTER_AGENT_MESSAGE"
            | "PEER_MESSAGE"
            | "SUBAGENT_MESSAGE"
            | "PROMPT"
    ) || (type_upper == "SYSTEM_MESSAGE"
        && matches!(
            source_upper.as_str(),
            "SWARM" | "AGENT" | "COORDINATOR" | "BOARD" | "PEER" | "SUBAGENT"
        ))
        || role_lower == "user"
        || !raw_text.trim().is_empty();

    if !is_known_inbound_type {
        return None;
    }

    let cleaned = clean_transcript_inbound_text(&raw_text);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn clean_transcript_inbound_text(raw: &str) -> String {
    let mut text = strip_xml_section(raw, "<additional_metadata", "</additional_metadata>");
    text = strip_xml_section(&text, "<user_settings_change", "</user_settings_change>");
    if let Some(inner) = extract_xml_section_inner(&text, "<user_request", "</user_request>") {
        text = inner;
    }
    text.trim().to_string()
}

fn strip_xml_section(input: &str, open_prefix: &str, close_tag: &str) -> String {
    let mut out = input.to_string();
    loop {
        let lower = out.to_ascii_lowercase();
        let Some(start) = lower.find(open_prefix) else {
            break;
        };
        if !out.is_char_boundary(start) {
            break;
        }
        let Some(gt_rel) = lower[start..].find('>') else {
            out.truncate(start);
            break;
        };
        let content_start = start + gt_rel + 1;
        if let Some(close_rel) = lower[content_start..].find(close_tag) {
            let block_end = content_start + close_rel + close_tag.len();
            if out.is_char_boundary(block_end) {
                out.replace_range(start..block_end, "");
                continue;
            }
        }
        out.truncate(start);
        break;
    }
    out
}

fn extract_xml_section_inner(input: &str, open_prefix: &str, close_tag: &str) -> Option<String> {
    let lower = input.to_ascii_lowercase();
    let start = lower.find(open_prefix)?;
    if !input.is_char_boundary(start) {
        return None;
    }
    let gt_rel = lower[start..].find('>')?;
    let content_start = start + gt_rel + 1;
    if !input.is_char_boundary(content_start) {
        return None;
    }
    if let Some(close_rel) = lower[content_start..].find(close_tag) {
        let end = content_start + close_rel;
        if input.is_char_boundary(end) {
            return Some(input[content_start..end].to_string());
        }
    }
    Some(input[content_start..].to_string())
}

fn extract_model_output(obj: &Value) -> Option<String> {
    let source_upper = obj
        .get("source")
        .and_then(Value::as_str)
        .map(str::to_ascii_uppercase)
        .unwrap_or_default();
    let type_upper = obj
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_ascii_uppercase)
        .unwrap_or_default();
    let role_lower = obj
        .get("role")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    let is_model_turn = type_upper == "PLANNER_RESPONSE"
        || (source_upper == "MODEL" && type_upper != "GENERIC")
        || role_lower == "assistant";
    if !is_model_turn {
        return None;
    }

    let mut parts = Vec::new();
    if let Some(text) = first_non_empty_str(obj, &["content", "text", "message"]) {
        parts.push(text);
    }

    if let Some(calls) = obj
        .get("tool_calls")
        .or_else(|| obj.get("toolCalls"))
        .and_then(Value::as_array)
    {
        for call in calls {
            let name =
                first_non_empty_str(call, &["name", "toolName", "tool_name"]).unwrap_or_default();
            let args = call
                .get("args")
                .or_else(|| call.get("arguments"))
                .or_else(|| call.get("input"))
                .cloned()
                .or_else(|| {
                    call.get("argumentsJson")
                        .or_else(|| call.get("arguments_json"))
                        .and_then(Value::as_str)
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                });
            if let Some(arg_val) = args
                && let Some(summary) = extract_message_tool_summary(&name, &arg_val)
            {
                parts.push(summary);
            }
        }
    }

    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn collect_paths_from_value(val: &Value, out: &mut Vec<String>) {
    let Some(obj) = val.as_object() else {
        return;
    };
    for key in [
        "filePath",
        "file_path",
        "path",
        "Path",
        "notebook_path",
        "target_file",
        "TargetFile",
        "AbsolutePath",
        "DirectoryPath",
        "SearchPath",
        "ScriptPath",
    ] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let unquoted = unwrap_json_string_literal(s);
            let trimmed = unquoted.trim();
            if !trimmed.is_empty() {
                push_unique(out, trimmed.to_string());
            }
        }
    }
    for key in ["paths", "Paths"] {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let unquoted = unwrap_json_string_literal(s);
                    let trimmed = unquoted.trim();
                    if !trimmed.is_empty() {
                        push_unique(out, trimmed.to_string());
                    }
                }
            }
        }
    }
    for key in ["edits", "Edits"] {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            for item in arr {
                collect_paths_from_value(item, out);
            }
        }
    }
}

fn push_unique(vec: &mut Vec<String>, item: String) {
    if !vec.iter().any(|existing| existing == &item) {
        vec.push(item);
    }
}
