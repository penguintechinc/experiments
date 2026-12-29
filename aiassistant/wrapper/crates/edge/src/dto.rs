//! Serde JSON DTOs and protobuf conversions for the `aa-edge` HTTP-over-UDS
//! routes, write-behind spool entries, and wrapper client invocations.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::enums::{
    DomainCode, HarnessKind, LessonKindCode, NoteKindCode, PriorityCode, RecordStatus, ScopeCode,
    SeverityCode, TaskStatusCode,
};
use aa_protocol::proto::{
    CodeAction, CreateHandoffRequest, Diagnostic, DocWatch, DocWatchHit, EvaluateDocumentRequest,
    EvaluateDocumentResponse, HandleHookRequest, HandleHookResponse, HandoffRecord, HoverInfo,
    KeyValueEntry, Mem0CompatRequest, Mem0CompatResponse, MemoryRecord, NoteRecord, PaneActivity,
    RequestContext, RuleProposal, RuleRecord, SkillPackage, TaskRecord, TextEdit, TextPosition,
    TextRange, UniversalActionRequest, UniversalActionResponse,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Parses a harness label from CLI arguments, plugin payloads, or config into [`HarnessKind`].
pub fn parse_harness_label(raw: &str) -> Option<HarnessKind> {
    let norm = raw.trim().to_ascii_lowercase().replace('-', "_");
    if let Ok(kind) = HarnessKind::from_str(&norm) {
        return Some(kind);
    }
    match norm.as_str() {
        "claude" | "claudecode" => Some(HarnessKind::ClaudeCode),
        "antigravity" | "agy" | "gemini" | "geminicli" => Some(HarnessKind::GeminiCli),
        "openai_codex" | "codex_cli" => Some(HarnessKind::Codex),
        "open_code" => Some(HarnessKind::OpenCode),
        "vscode" => Some(HarnessKind::VsCode),
        "orca" | "generic" | "cli" | "mcp" => Some(HarnessKind::GenericMcp),
        _ => None,
    }
}

/// Parses a scope code or string label into a numeric proto `scope_code`,
/// falling back to `default_code` when neither argument is specified.
pub fn parse_scope_code_or(label: Option<&str>, numeric: Option<i32>, default_code: i32) -> i32 {
    if let Some(code) = numeric.filter(|c| *c > 0) {
        return code;
    }
    label
        .and_then(|raw| ScopeCode::from_str(raw).ok())
        .map(ScopeCode::as_i32)
        .unwrap_or(default_code)
}

/// Parses a scope code or string label into a numeric proto `scope_code`.
pub fn parse_scope_code(label: Option<&str>, numeric: Option<i32>) -> i32 {
    parse_scope_code_or(label, numeric, ScopeCode::Workspace.as_i32())
}

/// Parses a domain code or string label into a numeric proto `domain_code`,
/// falling back to `default_code` when neither argument is specified.
pub fn parse_domain_code_or(label: Option<&str>, numeric: Option<i32>, default_code: i32) -> i32 {
    if let Some(code) = numeric.filter(|c| *c > 0) {
        return code;
    }
    label
        .and_then(|raw| DomainCode::from_str(raw).ok())
        .map(DomainCode::as_i32)
        .unwrap_or(default_code)
}

/// Parses a domain code or string label into a numeric proto `domain_code`.
pub fn parse_domain_code(label: Option<&str>, numeric: Option<i32>) -> i32 {
    parse_domain_code_or(label, numeric, DomainCode::General.as_i32())
}

/// Parses a priority code or string label into a numeric proto `priority_code`.
pub fn parse_priority_code(label: Option<&str>, numeric: Option<i32>) -> i32 {
    if let Some(code) = numeric.filter(|c| *c > 0) {
        return code;
    }
    label
        .and_then(|raw| PriorityCode::from_str(raw).ok())
        .map(PriorityCode::as_i32)
        .unwrap_or_else(|| PriorityCode::Medium.as_i32())
}

/// Parses a status code or string label into a numeric code based on the target resource.
pub fn parse_status_code(resource: &str, label: Option<&str>, numeric: Option<i32>) -> i32 {
    if let Some(code) = numeric.filter(|c| *c > 0) {
        return code;
    }
    let Some(raw) = label else {
        return 0;
    };
    match resource.trim().to_ascii_lowercase().as_str() {
        "task" | "tasks" | "board" => TaskStatusCode::from_str(raw)
            .map(TaskStatusCode::as_i32)
            .unwrap_or(0),
        _ => RecordStatus::from_str(raw)
            .map(RecordStatus::as_i32)
            .unwrap_or(0),
    }
}

/// Parses a lesson or note kind string into a numeric code.
pub fn parse_kind_code(resource: &str, label: Option<&str>, numeric: Option<i32>) -> i32 {
    if let Some(code) = numeric.filter(|c| *c > 0) {
        return code;
    }
    let Some(raw) = label else {
        return 0;
    };
    let norm = raw.trim().to_ascii_lowercase().replace('-', "_");
    match resource.trim().to_ascii_lowercase().as_str() {
        "note" | "notes" => NoteKindCode::from_str(&norm)
            .map(NoteKindCode::as_i32)
            .unwrap_or(0),
        _ => match norm.as_str() {
            "worked" | "workaround" => LessonKindCode::Workflow.as_i32(),
            "broke" | "gotcha" => LessonKindCode::AntiPattern.as_i32(),
            _ => LessonKindCode::from_str(&norm)
                .map(LessonKindCode::as_i32)
                .unwrap_or(0),
        },
    }
}

/// Health response emitted by `GET /v1/health` on the edge UDS listener.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EdgeHealthResponse {
    /// Static liveness label (`"ok"`).
    pub status: String,
    /// True when the background gRPC link to `aa-server` is currently healthy.
    pub server_connected: bool,
    /// Monotonic L1 cache snapshot generation counter.
    pub generation: u64,
    /// Current Executive Assistant mode state.
    pub ea_enabled: bool,
    /// Current Technical Program Manager mode state.
    pub tpm_enabled: bool,
    /// Number of queued write-behind entries waiting in `spool.jsonl`.
    pub spool_pending: usize,
}

/// Independent EA/TPM mode toggle update payload for `POST /v1/modes`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModesUpdateRequest {
    /// Optional new state for Executive Assistant mode.
    #[serde(default)]
    pub ea_enabled: Option<bool>,
    /// Optional new state for Technical Program Manager mode.
    #[serde(default)]
    pub tpm_enabled: Option<bool>,
}

/// Mode toggle response returned by `GET/POST /v1/modes`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModesUpdateResponse {
    /// Operation success flag.
    pub ok: bool,
    /// Active Executive Assistant mode state.
    pub ea_enabled: bool,
    /// Active Technical Program Manager mode state.
    pub tpm_enabled: bool,
    /// True when the update was queued for offline sync.
    #[serde(default)]
    pub queued_offline: bool,
}

/// WebSocket RPC request frame sent over `wss://.../v1/ws`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EdgeWsRequest {
    /// Caller-supplied request correlation identifier echoed in [`EdgeWsResponse`].
    pub id: String,
    /// Authenticated route name (`health`, `modes.get`, `modes.update`, `hook`, `action`, `handoffs`, `evaluate`, `mem0`, `auth.mint`).
    pub route: String,
    /// JSON route payload.
    #[serde(default)]
    pub payload: serde_json::Value,
}

/// WebSocket RPC response frame emitted by `aia edge`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EdgeWsResponse {
    /// Echoed request correlation identifier.
    pub id: String,
    /// HTTP-equivalent status code (`200`, `400`, `401`, `403`, `404`, `502`).
    pub status: u16,
    /// Successful JSON payload when `status` is `2xx`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    /// Error summary when `status >= 400`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request payload for `POST /v1/auth/mint` (WS route `"auth.mint"`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct MintEdgeTokenRequest {
    /// Target subject identity for the attenuated token (defaults to caller `sub`).
    pub subject: Option<String>,
    /// Requested scopes (each MUST already be granted to the caller).
    pub scopes: Vec<String>,
    /// Optional team restriction (defaults to caller's teams).
    pub teams: Vec<String>,
    /// Token lifetime in seconds (`60..=86400`, default `3600`).
    pub ttl_secs: Option<i64>,
}

/// Response payload for `POST /v1/auth/mint` (WS route `"auth.mint"`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MintEdgeTokenResponse {
    /// Operation success flag.
    pub ok: bool,
    /// Signed attenuated JWT bearer token.
    pub token: String,
    /// Bound `sub` claim.
    pub subject: String,
    /// Bound tenant UUID (`tenant` claim).
    pub tenant_id: String,
    /// Granted scopes embedded in the minted token.
    pub scopes: Vec<String>,
    /// Expiration timestamp in Unix seconds.
    pub expires_at_unix: i64,
}

/// Common request context JSON representation carried on WSS/HTTPS envelopes.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RequestContextJson {
    /// Tenant public UUID (resolved to default tenant when empty in local mode).
    pub tenant_id: String,
    /// Team public UUID.
    pub team_id: String,
    /// Workspace public UUID.
    pub workspace_id: String,
    /// User public UUID.
    pub user_id: String,
    /// Active harness session identifier.
    pub session_id: String,
    /// Active terminal/IDE pane identifier (e.g. `ORCA_PANE_KEY`).
    pub pane_id: String,
    /// Optional numeric [`HarnessKind`] code.
    pub harness_kind: Option<i32>,
    /// Optional string harness name (e.g. `"opencode"`, `"orca"`).
    pub harness: Option<String>,
    /// Canonical workspace filesystem root.
    pub workspace_root: String,
    /// Per-request trace/correlation identifier.
    pub request_id: String,
}

impl RequestContextJson {
    /// Converts this JSON context into the canonical protobuf [`RequestContext`].
    pub fn into_proto(self, default_harness: HarnessKind) -> RequestContext {
        let harness_kind = self
            .harness_kind
            .filter(|c| *c > 0)
            .or_else(|| {
                self.harness
                    .as_deref()
                    .and_then(parse_harness_label)
                    .map(HarnessKind::as_i32)
            })
            .unwrap_or_else(|| default_harness.as_i32());

        let request_id = if self.request_id.trim().is_empty() {
            Uuid::new_v4().to_string()
        } else {
            self.request_id
        };

        RequestContext {
            tenant_id: self.tenant_id,
            team_id: self.team_id,
            workspace_id: self.workspace_id,
            user_id: self.user_id,
            session_id: self.session_id,
            pane_id: self.pane_id,
            harness_kind,
            workspace_root: self.workspace_root,
            request_id,
        }
    }

    /// Converts from a protobuf [`RequestContext`].
    pub fn from_proto(ctx: &RequestContext) -> Self {
        let harness = HarnessKind::try_from(ctx.harness_kind)
            .ok()
            .map(|h| h.as_str().to_string());
        Self {
            tenant_id: ctx.tenant_id.clone(),
            team_id: ctx.team_id.clone(),
            workspace_id: ctx.workspace_id.clone(),
            user_id: ctx.user_id.clone(),
            session_id: ctx.session_id.clone(),
            pane_id: ctx.pane_id.clone(),
            harness_kind: (ctx.harness_kind > 0).then_some(ctx.harness_kind),
            harness,
            workspace_root: ctx.workspace_root.clone(),
            request_id: ctx.request_id.clone(),
        }
    }
}

/// Flexible HTTP JSON hook payload accepted by `POST /v1/hook`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HookHttpRequest {
    /// Contract version (`"v1"`).
    pub api_version: String,
    /// Optional structured request context.
    pub context: Option<RequestContextJson>,
    /// Canonical lifecycle hook event (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, etc.).
    pub hook_event: String,
    /// Top-level harness name override (`"opencode"`, `"orca"`, `"claude"`, `"codex"`, `"antigravity"`).
    pub harness: Option<String>,
    /// Numeric harness kind override.
    pub harness_kind: Option<i32>,
    /// Session identifier when sent flat at top level.
    pub session_id: Option<String>,
    /// Pane identifier when sent flat at top level.
    pub pane_id: Option<String>,
    /// Orca pane key alias sent by `orca-plugin`.
    pub orca_pane_key: Option<String>,
    /// Terminal ID fallback sent by `orca-plugin`.
    pub terminal_id: Option<String>,
    /// Workspace root path when sent flat at top level.
    pub workspace_root: Option<String>,
    /// Workspace UUID when sent flat at top level.
    pub workspace_id: Option<String>,
    /// Tenant UUID when sent flat at top level.
    pub tenant_id: Option<String>,
    /// Team UUID when sent flat at top level.
    pub team_id: Option<String>,
    /// User UUID when sent flat at top level.
    pub user_id: Option<String>,
    /// Active tool name for `PreToolUse` / `PostToolUse`.
    pub tool_name: String,
    /// User prompt text for `UserPromptSubmit`.
    pub prompt_text: String,
    /// Primary active file path.
    pub active_file_path: String,
    /// Candidate or mutated workspace file paths.
    pub changed_paths: Vec<String>,
    /// Shell command line for Bash/Exec tool checks.
    pub command_line: String,
    /// Summarized tool output for `PostToolUse`.
    pub tool_output_summary: String,
    /// Maximum recall token budget override.
    pub token_budget: u32,
    /// Active git branch name.
    pub git_branch: String,
    /// Client event timestamp in Unix milliseconds.
    pub timestamp_unix_ms: i64,
    /// Raw tool input JSON forwarded by plugins such as Orca.
    pub tool_input: Option<serde_json::Value>,
    /// Raw tool output JSON forwarded by plugins such as Orca.
    pub tool_output: Option<serde_json::Value>,
    /// Additional string key/value metadata.
    pub metadata: BTreeMap<String, String>,
}

impl HookHttpRequest {
    /// Resolves the canonical lowercase harness key used for session digest tracking.
    pub fn resolved_harness_label(&self) -> String {
        if let Some(h) = self
            .harness
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return h.to_ascii_lowercase();
        }
        if let Some(h) = self
            .context
            .as_ref()
            .and_then(|c| c.harness.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return h.to_ascii_lowercase();
        }
        let code = self
            .harness_kind
            .or_else(|| self.context.as_ref().and_then(|c| c.harness_kind))
            .unwrap_or_else(|| HarnessKind::GenericMcp.as_i32());
        HarnessKind::try_from(code)
            .map(|k| k.as_str().to_string())
            .unwrap_or_else(|_| "generic_mcp".to_string())
    }

    /// Converts this HTTP payload into a canonical protobuf [`HandleHookRequest`].
    pub fn into_proto(&self, default_harness: HarnessKind) -> HandleHookRequest {
        let mut ctx = self.context.clone().unwrap_or_default();
        if let Some(ref val) = self.tenant_id
            && !val.trim().is_empty()
        {
            ctx.tenant_id = val.trim().to_string();
        }
        if let Some(ref val) = self.team_id
            && !val.trim().is_empty()
        {
            ctx.team_id = val.trim().to_string();
        }
        if let Some(ref val) = self.workspace_id
            && !val.trim().is_empty()
        {
            ctx.workspace_id = val.trim().to_string();
        }
        if let Some(ref val) = self.user_id
            && !val.trim().is_empty()
        {
            ctx.user_id = val.trim().to_string();
        }
        if let Some(ref val) = self.session_id
            && !val.trim().is_empty()
        {
            ctx.session_id = val.trim().to_string();
        }
        if ctx.pane_id.trim().is_empty() {
            if let Some(ref val) = self.pane_id
                && !val.trim().is_empty()
            {
                ctx.pane_id = val.trim().to_string();
            } else if let Some(ref val) = self.orca_pane_key
                && !val.trim().is_empty()
            {
                ctx.pane_id = val.trim().to_string();
            } else if let Some(ref val) = self.terminal_id
                && !val.trim().is_empty()
            {
                ctx.pane_id = val.trim().to_string();
            }
        }
        if ctx.session_id.trim().is_empty() && !ctx.pane_id.trim().is_empty() {
            ctx.session_id = ctx.pane_id.clone();
        }
        if let Some(ref val) = self.workspace_root
            && !val.trim().is_empty()
        {
            ctx.workspace_root = val.trim().to_string();
        }
        if let Some(ref val) = self.harness
            && !val.trim().is_empty()
        {
            ctx.harness = Some(val.trim().to_string());
        }
        if let Some(code) = self.harness_kind.filter(|c| *c > 0) {
            ctx.harness_kind = Some(code);
        }

        let mut changed_paths = self.changed_paths.clone();
        let mut active_file_path = self.active_file_path.trim().to_string();
        let mut command_line = self.command_line.trim().to_string();

        if let Some(ref tool_input) = self.tool_input {
            let extracted_paths = extract_paths_from_json(tool_input);
            for p in extracted_paths {
                if !changed_paths.iter().any(|existing| existing == &p) {
                    changed_paths.push(p);
                }
            }
            if command_line.is_empty() {
                for cmd_key in ["command", "CommandLine", "cmd", "command_line"] {
                    if let Some(cmd) = tool_input.get(cmd_key).and_then(|v| v.as_str()) {
                        let trimmed = cmd.trim();
                        if !trimmed.is_empty() {
                            command_line = truncate_chars(trimmed, 500);
                            break;
                        }
                    }
                }
            }
        }

        if active_file_path.is_empty()
            && let Some(first) = changed_paths.first()
        {
            active_file_path = first.clone();
        } else if !active_file_path.is_empty()
            && !changed_paths.iter().any(|p| p == &active_file_path)
        {
            changed_paths.insert(0, active_file_path.clone());
        }

        let tool_output_summary = if !self.tool_output_summary.trim().is_empty() {
            self.tool_output_summary.trim().to_string()
        } else if let Some(ref out) = self.tool_output {
            match out {
                serde_json::Value::String(s) => truncate_chars(s.trim(), 400),
                other => truncate_chars(&other.to_string(), 400),
            }
        } else {
            String::new()
        };

        let mut metadata: Vec<KeyValueEntry> = self
            .metadata
            .iter()
            .map(|(k, v)| KeyValueEntry {
                key: k.clone(),
                value: v.clone(),
            })
            .collect();
        if let Some(ref h) = self.harness
            && !h.trim().is_empty()
        {
            metadata.push(KeyValueEntry {
                key: "harness_label".to_string(),
                value: h.trim().to_string(),
            });
        }

        let ts = if self.timestamp_unix_ms > 0 {
            self.timestamp_unix_ms
        } else {
            now_unix_ms()
        };

        HandleHookRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(ctx.into_proto(default_harness)),
            hook_event: self.hook_event.clone(),
            tool_name: self.tool_name.clone(),
            prompt_text: self.prompt_text.clone(),
            active_file_path,
            changed_paths,
            command_line,
            tool_output_summary,
            token_budget: self.token_budget,
            git_branch: self.git_branch.clone(),
            timestamp_unix_ms: ts,
            metadata,
        }
    }
}

/// JSON hook response returned by `POST /v1/hook` matching `opencode-plugin` and `orca-plugin`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HookHttpResponse {
    /// Whether the harness should allow the tool call or completion.
    pub allow: bool,
    /// Optional policy or blocking reason when `allow == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_reason: Option<String>,
    /// Optional recalled context markdown/text to inject.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injected_context: Option<String>,
    /// Structured compaction `<state_anchor>` text when `hook_event == "PreCompact"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_anchor: Option<String>,
    /// Estimated token footprint of injected context.
    #[serde(default)]
    pub estimated_tokens: u32,
    /// Governance, collision, or doc-watch warnings.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Delta-filtered recalled memories.
    #[serde(default)]
    pub recalled_memories: Vec<MemoryJson>,
    /// Active rule diagnostics.
    #[serde(default)]
    pub diagnostics: Vec<DiagnosticJson>,
    /// Triggered documentation watch alerts.
    #[serde(default)]
    pub doc_watch_hits: Vec<DocWatchHitJson>,
    /// Active inbound context handoffs.
    #[serde(default)]
    pub active_handoffs: Vec<HandoffJson>,
    /// Suggested open Kanban tasks.
    #[serde(default)]
    pub suggested_tasks: Vec<TaskJson>,
    /// Overlapping peer pane activities.
    #[serde(default)]
    pub peer_activities: Vec<PeerActivityJson>,
    /// True when served from L1 offline cache because `aa-server` was unreachable.
    #[serde(default)]
    pub degraded: bool,
    /// Optional non-fatal degradation notice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl HookHttpResponse {
    /// Converts a protobuf [`HandleHookResponse`] into the wrapper HTTP JSON shape.
    pub fn from_proto(res: HandleHookResponse, degraded: bool) -> Self {
        Self {
            allow: res.allow,
            block_reason: non_empty_opt(res.block_reason),
            injected_context: non_empty_opt(res.injected_context),
            state_anchor: None,
            estimated_tokens: res.estimated_tokens,
            warnings: res.warnings,
            recalled_memories: res.recalled_memories.iter().map(MemoryJson::from).collect(),
            diagnostics: res.diagnostics.iter().map(DiagnosticJson::from).collect(),
            doc_watch_hits: res
                .doc_watch_hits
                .iter()
                .map(DocWatchHitJson::from)
                .collect(),
            active_handoffs: res.active_handoffs.iter().map(HandoffJson::from).collect(),
            suggested_tasks: res.suggested_tasks.iter().map(TaskJson::from).collect(),
            peer_activities: res
                .peer_activities
                .iter()
                .map(PeerActivityJson::from)
                .collect(),
            degraded,
            error: None,
        }
    }
}

/// JSON universal action request accepted by `POST /v1/action`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UniversalActionHttpRequest {
    /// Contract version (`"v1"`).
    pub api_version: String,
    /// Optional structured context.
    pub context: Option<RequestContextJson>,
    /// Target resource (`memory`, `task`, `note`, `rule`, `proposal`, `package`, `doc_watch`, `handoff`, `activity`, `status`).
    pub resource: String,
    /// Action verb (`search`, `list`, `get`, `create`, `update`, `delete`, `claim`, `complete`, `handoff`, `distill`).
    pub verb: String,
    /// Optional target record UUID.
    pub target_id: Option<String>,
    /// Optional search query.
    pub query: Option<String>,
    /// Optional string scope (`workspace`, `team`, `tenant`, `user`, `session`, `global`).
    pub scope: Option<String>,
    /// Optional numeric scope code.
    pub scope_code: Option<i32>,
    /// Optional string domain (`general`, `ea`, `tpm`, etc.).
    pub domain: Option<String>,
    /// Optional numeric domain code.
    pub domain_code: Option<i32>,
    /// Optional string status label.
    pub status: Option<String>,
    /// Optional numeric status code.
    pub status_code: Option<i32>,
    /// Optional string priority label (`low`, `medium`, `high`, `critical`).
    pub priority: Option<String>,
    /// Optional numeric priority code.
    pub priority_code: Option<i32>,
    /// Optional string kind (`worked`, `broke`, `decision`, etc.).
    pub kind: Option<String>,
    /// Optional numeric kind code.
    pub kind_code: Option<i32>,
    /// Optional title/name.
    pub title: Option<String>,
    /// Optional body/content text.
    pub body: Option<String>,
    /// Optional tag list.
    pub tags: Vec<String>,
    /// Optional linked file paths.
    pub file_refs: Vec<String>,
    /// Maximum returned records.
    pub limit: Option<u32>,
    /// Pagination offset.
    pub offset: Option<u32>,
    /// Additional string key/value attributes.
    pub attributes: BTreeMap<String, String>,
}

impl UniversalActionHttpRequest {
    /// Converts this HTTP payload into a protobuf [`UniversalActionRequest`].
    pub fn into_proto(&self, default_harness: HarnessKind) -> UniversalActionRequest {
        let ctx = self
            .context
            .clone()
            .unwrap_or_default()
            .into_proto(default_harness);
        let verb = self.verb.trim().to_ascii_lowercase();
        let is_query = matches!(
            verb.as_str(),
            "search" | "recall" | "list" | "get" | "status"
        );
        let default_scope = if is_query {
            0
        } else {
            ScopeCode::Workspace.as_i32()
        };
        let default_domain = if is_query {
            0
        } else {
            DomainCode::General.as_i32()
        };
        UniversalActionRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(ctx),
            resource: self.resource.trim().to_ascii_lowercase(),
            verb,
            target_id: self.target_id.clone().unwrap_or_default(),
            query: self.query.clone().unwrap_or_default(),
            scope_code: parse_scope_code_or(self.scope.as_deref(), self.scope_code, default_scope),
            domain_code: parse_domain_code_or(
                self.domain.as_deref(),
                self.domain_code,
                default_domain,
            ),
            status_code: parse_status_code(
                &self.resource,
                self.status.as_deref(),
                self.status_code,
            ),
            priority_code: parse_priority_code(self.priority.as_deref(), self.priority_code),
            kind_code: parse_kind_code(&self.resource, self.kind.as_deref(), self.kind_code),
            title: self.title.clone().unwrap_or_default(),
            body: self.body.clone().unwrap_or_default(),
            tags: self.tags.clone(),
            file_refs: self.file_refs.clone(),
            limit: self.limit.unwrap_or(20),
            offset: self.offset.unwrap_or(0),
            attributes: self
                .attributes
                .iter()
                .map(|(k, v)| KeyValueEntry {
                    key: k.clone(),
                    value: v.clone(),
                })
                .collect(),
        }
    }
}

/// JSON universal action response returned by `POST /v1/action`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UniversalActionHttpResponse {
    /// Whether the requested action succeeded or was queued cleanly.
    pub ok: bool,
    /// Human-readable operation summary.
    pub summary: String,
    /// Total matching count when paginated.
    pub total_count: u32,
    /// Returned memory records.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memories: Vec<MemoryJson>,
    /// Returned Kanban tasks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<TaskJson>,
    /// Returned workspace notes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<NoteJson>,
    /// Returned governance rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<RuleJson>,
    /// Returned candidate rule proposals.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proposals: Vec<RuleProposalJson>,
    /// Returned skill packages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<SkillPackageJson>,
    /// Returned doc watches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub doc_watches: Vec<DocWatchJson>,
    /// Returned handoff records.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<HandoffJson>,
    /// Returned cross-pane activities.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub activities: Vec<PeerActivityJson>,
    /// True when served from offline L1 cache or queued in offline spool.
    #[serde(default)]
    pub degraded: bool,
}

impl From<UniversalActionResponse> for UniversalActionHttpResponse {
    fn from(res: UniversalActionResponse) -> Self {
        Self {
            ok: res.ok,
            summary: res.summary,
            total_count: res.total_count,
            memories: res.memories.iter().map(MemoryJson::from).collect(),
            tasks: res.tasks.iter().map(TaskJson::from).collect(),
            notes: res.notes.iter().map(NoteJson::from).collect(),
            rules: res.rules.iter().map(RuleJson::from).collect(),
            proposals: res.proposals.iter().map(RuleProposalJson::from).collect(),
            packages: res.packages.iter().map(SkillPackageJson::from).collect(),
            doc_watches: res.doc_watches.iter().map(DocWatchJson::from).collect(),
            handoffs: res.handoffs.iter().map(HandoffJson::from).collect(),
            activities: res.activities.iter().map(PeerActivityJson::from).collect(),
            degraded: false,
        }
    }
}

/// JSON Mem0-compatibility request accepted by `POST /v1/mem0`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Mem0CompatHttpRequest {
    /// Contract version (`"v1"`).
    pub api_version: String,
    /// Optional request context.
    pub context: Option<RequestContextJson>,
    /// Mem0 operation (`add`, `search`, `get_all`, `update`, `delete`).
    pub operation: String,
    /// Target memory UUID (`update`, `delete`).
    pub memory_id: Option<String>,
    /// Memory text content (`add`, `update`).
    pub content: Option<String>,
    /// Search query (`search`).
    pub query: Option<String>,
    /// Optional user ID override.
    pub user_id: Option<String>,
    /// Optional scope label.
    pub scope: Option<String>,
    /// Optional scope code.
    pub scope_code: Option<i32>,
    /// Optional domain code.
    pub domain_code: Option<i32>,
    /// Optional tag list.
    pub tags: Vec<String>,
    /// Maximum search results.
    pub limit: Option<u32>,
    /// Free-form metadata map.
    pub metadata: BTreeMap<String, serde_json::Value>,
}

impl Mem0CompatHttpRequest {
    /// Converts this HTTP payload into a canonical protobuf [`Mem0CompatRequest`].
    pub fn into_proto(&self, default_harness: HarnessKind) -> Mem0CompatRequest {
        let mut ctx = self.context.clone().unwrap_or_default();
        if let Some(ref uid) = self.user_id
            && !uid.trim().is_empty()
        {
            ctx.user_id = uid.trim().to_string();
        }
        let mut tags = self.tags.clone();
        if let Some(serde_json::Value::Array(arr)) = self.metadata.get("tags") {
            for item in arr {
                if let Some(s) = item.as_str()
                    && !tags.iter().any(|t| t == s)
                {
                    tags.push(s.to_string());
                }
            }
        }
        let scope_label = self
            .scope
            .as_deref()
            .or_else(|| self.metadata.get("scope").and_then(|v| v.as_str()));
        let domain_label = self.metadata.get("domain").and_then(|v| v.as_str());
        let metadata = self
            .metadata
            .iter()
            .map(|(k, v)| KeyValueEntry {
                key: k.clone(),
                value: match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                },
            })
            .collect();

        let operation = self.operation.trim().to_ascii_lowercase();
        let is_query = matches!(operation.as_str(), "search" | "get_all");
        let default_scope = if is_query {
            0
        } else {
            ScopeCode::User.as_i32()
        };
        let default_domain = if is_query { 0 } else { DomainCode::Ea.as_i32() };

        Mem0CompatRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(ctx.into_proto(default_harness)),
            operation,
            memory_id: self.memory_id.clone().unwrap_or_default(),
            content: self.content.clone().unwrap_or_default(),
            query: self.query.clone().unwrap_or_default(),
            scope_code: parse_scope_code_or(scope_label, self.scope_code, default_scope),
            domain_code: parse_domain_code_or(domain_label, self.domain_code, default_domain),
            tags,
            limit: self.limit.unwrap_or(10),
            metadata,
        }
    }
}

/// JSON Mem0-compatibility response returned by `POST /v1/mem0`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Mem0CompatHttpResponse {
    /// Operation success flag.
    pub ok: bool,
    /// Human-readable status message.
    pub message: String,
    /// Single created or updated memory record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryJson>,
    /// Matching or listed memory records.
    #[serde(default)]
    pub memories: Vec<MemoryJson>,
    /// True when served offline via L1 cache / spool.
    #[serde(default)]
    pub degraded: bool,
}

impl From<Mem0CompatResponse> for Mem0CompatHttpResponse {
    fn from(res: Mem0CompatResponse) -> Self {
        Self {
            ok: res.ok,
            message: res.message,
            memory: res.memory.as_ref().map(MemoryJson::from),
            memories: res.memories.iter().map(MemoryJson::from).collect(),
            degraded: false,
        }
    }
}

/// JSON handoff creation request accepted by `POST /v1/handoffs`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CreateHandoffHttpRequest {
    /// Contract version (`"v1"`).
    pub api_version: String,
    /// Optional structured request context.
    pub context: Option<RequestContextJson>,
    /// Source pane ID when sent flat (e.g. from `orca-plugin`).
    pub from_pane_id: Option<String>,
    /// Destination session ID.
    pub to_session_id: String,
    /// Destination pane ID or agent name.
    pub to_pane_id: String,
    /// Optional destination harness label or code.
    pub to_harness: Option<i32>,
    /// Optional destination harness name.
    pub to_harness_label: Option<String>,
    /// Handoff title.
    pub title: String,
    /// Handoff summary text.
    pub summary: String,
    /// Open files passed to the receiving session.
    pub open_files: Vec<String>,
    /// Suggested next steps.
    pub next_steps: Vec<String>,
    /// Known blocker notes.
    pub blocker_notes: Vec<String>,
    /// Related task UUIDs.
    pub task_ids: Vec<String>,
    /// Related memory UUIDs.
    pub memory_ids: Vec<String>,
    /// Handoff TTL in seconds (0 = server default).
    pub ttl_seconds: i64,
    /// Active git branch context.
    pub git_branch: Option<String>,
}

impl CreateHandoffHttpRequest {
    /// Converts this HTTP payload into a protobuf [`CreateHandoffRequest`].
    pub fn into_proto(&self, default_harness: HarnessKind) -> CreateHandoffRequest {
        let mut ctx = self.context.clone().unwrap_or_default();
        if ctx.pane_id.trim().is_empty()
            && let Some(ref from) = self.from_pane_id
        {
            ctx.pane_id = from.clone();
        }
        let to_harness = self
            .to_harness
            .filter(|c| *c > 0)
            .or_else(|| {
                self.to_harness_label
                    .as_deref()
                    .and_then(parse_harness_label)
                    .map(HarnessKind::as_i32)
            })
            .unwrap_or(0);

        CreateHandoffRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(ctx.into_proto(default_harness)),
            to_session_id: self.to_session_id.clone(),
            to_pane_id: self.to_pane_id.clone(),
            to_harness,
            title: self.title.clone(),
            summary: self.summary.clone(),
            open_files: self.open_files.clone(),
            next_steps: self.next_steps.clone(),
            blocker_notes: self.blocker_notes.clone(),
            task_ids: self.task_ids.clone(),
            memory_ids: self.memory_ids.clone(),
            ttl_seconds: self.ttl_seconds,
        }
    }
}

/// JSON handoff creation response returned by `POST /v1/handoffs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateHandoffHttpResponse {
    /// Operation success flag.
    pub ok: bool,
    /// Created handoff payload.
    pub handoff: HandoffJson,
    /// True when persisted locally and spooled for `aa-server` reconnect flush.
    #[serde(default)]
    pub queued_offline: bool,
}

/// JSON document evaluation request accepted by `POST /v1/evaluate`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EvaluateDocumentHttpRequest {
    /// Contract version (`"v1"`).
    pub api_version: String,
    /// Optional structured request context.
    pub context: Option<RequestContextJson>,
    /// Evaluated file path (relative or absolute).
    pub file_path: String,
    /// Editor language ID (e.g. `"rust"`, `"python"`, `"typescript"`).
    pub language_id: String,
    /// Current document text contents.
    pub content: String,
    /// Optional content SHA-256 hex digest.
    pub content_sha256: String,
    /// Requests contextual hover information at `cursor`.
    pub include_hover: bool,
    /// Optional cursor position in zero-based LSP coordinates.
    pub cursor: Option<TextPositionJson>,
    /// Requests quick-fix and doc-watch code actions.
    pub include_code_actions: bool,
    /// Requests documentation-watch staleness evaluation.
    pub check_doc_watches: bool,
}

impl EvaluateDocumentHttpRequest {
    /// Converts this HTTP payload into a protobuf [`EvaluateDocumentRequest`].
    pub fn into_proto(&self, default_harness: HarnessKind) -> EvaluateDocumentRequest {
        EvaluateDocumentRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(
                self.context
                    .clone()
                    .unwrap_or_default()
                    .into_proto(default_harness),
            ),
            file_path: self.file_path.clone(),
            language_id: self.language_id.clone(),
            content: self.content.clone(),
            content_sha256: self.content_sha256.clone(),
            include_hover: self.include_hover,
            cursor: self.cursor.map(Into::into),
            include_code_actions: self.include_code_actions,
            check_doc_watches: self.check_doc_watches,
        }
    }
}

/// JSON document evaluation response returned by `POST /v1/evaluate`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EvaluateDocumentHttpResponse {
    /// Normalized evaluated file path.
    pub file_path: String,
    /// Emitted diagnostics.
    #[serde(default)]
    pub diagnostics: Vec<DiagnosticJson>,
    /// Optional contextual hover card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover: Option<HoverInfoJson>,
    /// Suggested quick-fix or source code actions.
    #[serde(default)]
    pub code_actions: Vec<CodeActionJson>,
    /// Matched rule records.
    #[serde(default)]
    pub matched_rules: Vec<RuleJson>,
    /// Triggered doc-watch alerts.
    #[serde(default)]
    pub doc_watch_hits: Vec<DocWatchHitJson>,
    /// True when at least one blocking rule matched.
    pub has_blocking_diagnostics: bool,
    /// Evaluation wall-clock duration in milliseconds.
    pub evaluation_ms: u64,
}

impl From<EvaluateDocumentResponse> for EvaluateDocumentHttpResponse {
    fn from(res: EvaluateDocumentResponse) -> Self {
        Self {
            file_path: res.file_path,
            diagnostics: res.diagnostics.iter().map(DiagnosticJson::from).collect(),
            hover: res.hover.as_ref().map(HoverInfoJson::from),
            code_actions: res.code_actions.iter().map(CodeActionJson::from).collect(),
            matched_rules: res.matched_rules.iter().map(RuleJson::from).collect(),
            doc_watch_hits: res
                .doc_watch_hits
                .iter()
                .map(DocWatchHitJson::from)
                .collect(),
            has_blocking_diagnostics: res.has_blocking_diagnostics,
            evaluation_ms: res.evaluation_ms,
        }
    }
}

/// Zero-based line and UTF-16 character position.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TextPositionJson {
    /// Zero-based line index.
    pub line: u32,
    /// Zero-based UTF-16 code-unit offset on `line`.
    pub character: u32,
}

impl From<TextPosition> for TextPositionJson {
    fn from(pos: TextPosition) -> Self {
        Self {
            line: pos.line,
            character: pos.character,
        }
    }
}

impl From<TextPositionJson> for TextPosition {
    fn from(pos: TextPositionJson) -> Self {
        Self {
            line: pos.line,
            character: pos.character,
        }
    }
}

/// Source span defined by inclusive start and exclusive end positions.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TextRangeJson {
    /// Inclusive start position.
    pub start: TextPositionJson,
    /// Exclusive end position.
    pub end: TextPositionJson,
}

impl From<&TextRange> for TextRangeJson {
    fn from(range: &TextRange) -> Self {
        Self {
            start: range.start.map(Into::into).unwrap_or_default(),
            end: range.end.map(Into::into).unwrap_or_default(),
        }
    }
}

/// Single document text replacement emitted by a quick-fix code action.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TextEditJson {
    /// Target file path.
    pub file_path: String,
    /// Target replacement span.
    pub range: TextRangeJson,
    /// Replacement text.
    pub new_text: String,
}

impl From<&TextEdit> for TextEditJson {
    fn from(edit: &TextEdit) -> Self {
        Self {
            file_path: edit.file_path.clone(),
            range: edit.range.as_ref().map(Into::into).unwrap_or_default(),
            new_text: edit.new_text.clone(),
        }
    }
}

/// Suggested LSP code action JSON model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeActionJson {
    /// Code action identifier.
    pub id: String,
    /// Human-readable title rendered in the editor lightbulb menu.
    pub title: String,
    /// LSP code action kind (`"quickfix"`, `"source"`, etc.).
    pub kind: String,
    /// True when this is the preferred auto-fix.
    pub is_preferred: bool,
    /// Associated diagnostic identifiers.
    #[serde(default)]
    pub diagnostic_ids: Vec<String>,
    /// Inline workspace text edits.
    #[serde(default)]
    pub edits: Vec<TextEditJson>,
    /// Optional editor command name.
    #[serde(default)]
    pub command_name: String,
    /// Optional editor command arguments.
    #[serde(default)]
    pub command_args: Vec<String>,
    /// Rationale explaining the remediation.
    #[serde(default)]
    pub rationale: String,
}

impl From<&CodeAction> for CodeActionJson {
    fn from(act: &CodeAction) -> Self {
        Self {
            id: act.id.clone(),
            title: act.title.clone(),
            kind: act.kind.clone(),
            is_preferred: act.is_preferred,
            diagnostic_ids: act.diagnostic_ids.clone(),
            edits: act.edits.iter().map(TextEditJson::from).collect(),
            command_name: act.command_name.clone(),
            command_args: act.command_args.clone(),
            rationale: act.rationale.clone(),
        }
    }
}

/// Rule diagnostic JSON model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticJson {
    /// Diagnostic identifier.
    pub id: String,
    /// Matched rule UUID.
    pub rule_id: String,
    /// Matched rule short code (e.g. `PT-RUST-NO-UNWRAP`).
    pub rule_code: String,
    /// Normalized file path.
    pub file_path: String,
    /// Optional source span.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<TextRangeJson>,
    /// Human-readable severity (`hint`, `info`, `warning`, `error`, `critical`).
    pub severity: String,
    /// Numeric [`SeverityCode`] discriminant.
    pub severity_code: i32,
    /// Numeric [`DomainCode`] discriminant.
    pub domain_code: i32,
    /// Diagnostic producer label (`"aa-guardrails"` or `"aa-edge"`).
    pub source: String,
    /// Short diagnostic message.
    pub message: String,
    /// Detailed rule rationale.
    #[serde(default)]
    pub rationale: String,
    /// Associated rule tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Attached quick-fix actions.
    #[serde(default)]
    pub quick_fixes: Vec<CodeActionJson>,
}

impl From<&Diagnostic> for DiagnosticJson {
    fn from(d: &Diagnostic) -> Self {
        let severity = SeverityCode::try_from(d.severity_code)
            .map(|s| s.as_str().to_string())
            .unwrap_or_else(|_| "warning".to_string());
        Self {
            id: d.id.clone(),
            rule_id: d.rule_id.clone(),
            rule_code: d.rule_code.clone(),
            file_path: d.file_path.clone(),
            range: d.range.as_ref().map(TextRangeJson::from),
            severity,
            severity_code: d.severity_code,
            domain_code: d.domain_code,
            source: d.source.clone(),
            message: d.message.clone(),
            rationale: d.rationale.clone(),
            tags: d.tags.clone(),
            quick_fixes: d.quick_fixes.iter().map(CodeActionJson::from).collect(),
        }
    }
}

/// Hover card JSON model surfaced to LSP clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoverInfoJson {
    /// Hover card heading.
    pub title: String,
    /// Full Markdown body rendered in editor hover popover.
    pub markdown_body: String,
    /// Optional highlighted source range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<TextRangeJson>,
    /// Rule UUID when triggered by a rule diagnostic.
    #[serde(default)]
    pub rule_id: String,
    /// Rule code when triggered by a rule diagnostic.
    #[serde(default)]
    pub rule_code: String,
    /// Severity code.
    #[serde(default)]
    pub severity_code: i32,
    /// Related team lesson/memory UUIDs.
    #[serde(default)]
    pub related_memory_ids: Vec<String>,
    /// Related doc-watch UUIDs.
    #[serde(default)]
    pub doc_watch_ids: Vec<String>,
}

impl From<&HoverInfo> for HoverInfoJson {
    fn from(h: &HoverInfo) -> Self {
        Self {
            title: h.title.clone(),
            markdown_body: h.markdown_body.clone(),
            range: h.range.as_ref().map(TextRangeJson::from),
            rule_id: h.rule_id.clone(),
            rule_code: h.rule_code.clone(),
            severity_code: h.severity_code,
            related_memory_ids: h.related_memory_ids.clone(),
            doc_watch_ids: h.doc_watch_ids.clone(),
        }
    }
}

/// Memory record JSON model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryJson {
    /// Memory public UUID.
    pub id: String,
    /// Memory title.
    #[serde(default)]
    pub title: String,
    /// Memory text content.
    pub content: String,
    /// Scope label (`workspace`, `team`, etc.).
    pub scope: String,
    /// Numeric [`ScopeCode`].
    pub scope_code: i32,
    /// Domain label.
    pub domain: String,
    /// Numeric [`DomainCode`].
    pub domain_code: i32,
    /// Lesson kind label.
    pub lesson_kind: String,
    /// Numeric [`LessonKindCode`].
    pub lesson_kind_code: i32,
    /// Associated tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Referenced file paths.
    #[serde(default)]
    pub file_refs: Vec<String>,
    /// Relevance score from semantic/text search.
    #[serde(default)]
    pub relevance_score: f64,
    /// Creation timestamp in Unix milliseconds.
    #[serde(default)]
    pub created_at_unix_ms: i64,
    /// Last update timestamp in Unix milliseconds.
    #[serde(default)]
    pub updated_at_unix_ms: i64,
}

impl From<&MemoryRecord> for MemoryJson {
    fn from(m: &MemoryRecord) -> Self {
        Self {
            id: m.id.clone(),
            title: m.title.clone(),
            content: m.content.clone(),
            scope: enum_label_or(ScopeCode::try_from(m.scope_code), "workspace"),
            scope_code: m.scope_code,
            domain: enum_label_or(DomainCode::try_from(m.domain_code), "general"),
            domain_code: m.domain_code,
            lesson_kind: enum_label_or(LessonKindCode::try_from(m.lesson_kind), "convention"),
            lesson_kind_code: m.lesson_kind,
            tags: m.tags.clone(),
            file_refs: m.file_refs.clone(),
            relevance_score: m.relevance_score,
            created_at_unix_ms: m.created_at_unix_ms,
            updated_at_unix_ms: m.updated_at_unix_ms,
        }
    }
}

/// Kanban task JSON model preserving `assigned_to` for IDE/OpenCode plugins.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskJson {
    /// Task public UUID.
    pub id: String,
    /// Task title.
    pub title: String,
    /// Task description.
    #[serde(default)]
    pub description: String,
    /// Human-readable status (`backlog`, `todo`, `in_progress`, etc.).
    pub status: String,
    /// Numeric [`TaskStatusCode`].
    pub task_status: i32,
    /// Human-readable priority (`low`, `medium`, `high`, `critical`).
    pub priority: String,
    /// Numeric [`PriorityCode`].
    pub priority_code: i32,
    /// Human-readable domain.
    pub domain: String,
    /// Numeric [`DomainCode`].
    pub domain_code: i32,
    /// Assigned user/pane identifier expected by OpenCode and Claude panel integrations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_to: Option<String>,
    /// Underlying assignee UUID or identifier.
    #[serde(default)]
    pub assignee_user_id: String,
    /// Task tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Linked workspace files.
    #[serde(default)]
    pub linked_files: Vec<String>,
    /// Creation timestamp in Unix milliseconds.
    #[serde(default)]
    pub created_at_unix_ms: i64,
    /// Update timestamp in Unix milliseconds.
    #[serde(default)]
    pub updated_at_unix_ms: i64,
}

impl From<&TaskRecord> for TaskJson {
    fn from(t: &TaskRecord) -> Self {
        Self {
            id: t.id.clone(),
            title: t.title.clone(),
            description: t.description.clone(),
            status: enum_label_or(TaskStatusCode::try_from(t.task_status), "todo"),
            task_status: t.task_status,
            priority: enum_label_or(PriorityCode::try_from(t.priority_code), "medium"),
            priority_code: t.priority_code,
            domain: enum_label_or(DomainCode::try_from(t.domain_code), "general"),
            domain_code: t.domain_code,
            assigned_to: non_empty_opt(t.assignee_user_id.clone()),
            assignee_user_id: t.assignee_user_id.clone(),
            tags: t.tags.clone(),
            linked_files: t.linked_files.clone(),
            created_at_unix_ms: t.created_at_unix_ms,
            updated_at_unix_ms: t.updated_at_unix_ms,
        }
    }
}

/// Workspace note JSON model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteJson {
    /// Note public UUID.
    pub id: String,
    /// Note title.
    pub title: String,
    /// Note Markdown/text body.
    pub body: String,
    /// Note kind label.
    pub kind: String,
    /// Scope label.
    pub scope: String,
    /// Domain label.
    pub domain: String,
    /// Note tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Update timestamp in Unix milliseconds.
    #[serde(default)]
    pub updated_at_unix_ms: i64,
}

impl From<&NoteRecord> for NoteJson {
    fn from(n: &NoteRecord) -> Self {
        Self {
            id: n.id.clone(),
            title: n.title.clone(),
            body: n.body.clone(),
            kind: enum_label_or(NoteKindCode::try_from(n.note_kind), "context"),
            scope: enum_label_or(ScopeCode::try_from(n.scope_code), "workspace"),
            domain: enum_label_or(DomainCode::try_from(n.domain_code), "general"),
            tags: n.tags.clone(),
            updated_at_unix_ms: n.updated_at_unix_ms,
        }
    }
}

/// Governance rule JSON model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleJson {
    /// Rule public UUID.
    pub id: String,
    /// Rule short code.
    pub code: String,
    /// Rule title.
    pub title: String,
    /// Detailed rule description.
    pub description: String,
    /// Glob pattern matching target file paths.
    pub pattern_glob: String,
    /// Regex pattern matching prohibited/flagged source constructs.
    pub match_expression: String,
    /// Scope label.
    pub scope: String,
    /// Domain label.
    pub domain: String,
    /// Severity label.
    pub severity: String,
    /// Status label.
    pub status: String,
    /// True when matches block tool/stop gates.
    pub blocking: bool,
    /// Rule tags.
    #[serde(default)]
    pub tags: Vec<String>,
}

impl From<&RuleRecord> for RuleJson {
    fn from(r: &RuleRecord) -> Self {
        Self {
            id: r.id.clone(),
            code: r.code.clone(),
            title: r.title.clone(),
            description: r.description.clone(),
            pattern_glob: r.pattern_glob.clone(),
            match_expression: r.match_expression.clone(),
            scope: enum_label_or(ScopeCode::try_from(r.scope_code), "workspace"),
            domain: enum_label_or(DomainCode::try_from(r.domain_code), "architecture"),
            severity: enum_label_or(SeverityCode::try_from(r.severity_code), "warning"),
            status: enum_label_or(RecordStatus::try_from(r.status_code), "active"),
            blocking: r.blocking,
            tags: r.tags.clone(),
        }
    }
}

/// Distilled rule proposal JSON model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleProposalJson {
    /// Proposal UUID.
    pub id: String,
    /// Proposal title.
    pub title: String,
    /// Rationale explaining why the rule was proposed.
    pub rationale: String,
    /// Proposed rule code.
    pub proposed_rule_code: String,
    /// Proposed file glob.
    pub proposed_pattern_glob: String,
    /// Proposed regex expression.
    pub proposed_match_expression: String,
    /// Confidence in `[0.0, 1.0]`.
    pub confidence: f64,
    /// Numeric proposal status.
    pub proposal_status: i32,
}

impl From<&RuleProposal> for RuleProposalJson {
    fn from(p: &RuleProposal) -> Self {
        Self {
            id: p.id.clone(),
            title: p.title.clone(),
            rationale: p.rationale.clone(),
            proposed_rule_code: p.proposed_rule_code.clone(),
            proposed_pattern_glob: p.proposed_pattern_glob.clone(),
            proposed_match_expression: p.proposed_match_expression.clone(),
            confidence: p.confidence,
            proposal_status: p.proposal_status,
        }
    }
}

/// Distilled skill package JSON model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillPackageJson {
    /// Package UUID.
    pub id: String,
    /// Package slug.
    pub slug: String,
    /// Package name.
    pub name: String,
    /// Package version string.
    pub version: String,
    /// Short summary.
    pub summary: String,
    /// Markdown instructions.
    pub instructions_markdown: String,
    /// Numeric [`aa_protocol::enums::PackageStatusCode`].
    pub package_status: i32,
    /// File trigger globs.
    #[serde(default)]
    pub trigger_globs: Vec<String>,
}

impl From<&SkillPackage> for SkillPackageJson {
    fn from(pkg: &SkillPackage) -> Self {
        Self {
            id: pkg.id.clone(),
            slug: pkg.slug.clone(),
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            summary: pkg.summary.clone(),
            instructions_markdown: pkg.instructions_markdown.clone(),
            package_status: pkg.package_status,
            trigger_globs: pkg.trigger_globs.clone(),
        }
    }
}

/// Documentation watch definition JSON model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocWatchJson {
    /// Watch UUID.
    pub id: String,
    /// Watch title.
    pub title: String,
    /// Target documentation path.
    pub doc_path: String,
    /// Code globs triggering staleness alerts.
    #[serde(default)]
    pub watched_code_globs: Vec<String>,
    /// Expected document section heading.
    #[serde(default)]
    pub expected_section: String,
    /// True when the doc watch is currently flagged stale.
    pub is_stale: bool,
}

impl From<&DocWatch> for DocWatchJson {
    fn from(w: &DocWatch) -> Self {
        Self {
            id: w.id.clone(),
            title: w.title.clone(),
            doc_path: w.doc_path.clone(),
            watched_code_globs: w.watched_code_globs.clone(),
            expected_section: w.expected_section.clone(),
            is_stale: w.is_stale,
        }
    }
}

/// Documentation watch hit JSON model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocWatchHitJson {
    /// Triggered watch UUID.
    pub watch_id: String,
    /// Watched documentation file path.
    pub doc_path: String,
    /// Triggering code file path.
    pub trigger_file_path: String,
    /// Severity code.
    pub severity_code: i32,
    /// Human-readable alert message.
    pub reason: String,
    /// True when documentation was not updated alongside the code change.
    pub is_stale: bool,
}

impl From<&DocWatchHit> for DocWatchHitJson {
    fn from(h: &DocWatchHit) -> Self {
        Self {
            watch_id: h.watch_id.clone(),
            doc_path: h.doc_path.clone(),
            trigger_file_path: h.trigger_file_path.clone(),
            severity_code: h.severity_code,
            reason: h.reason.clone(),
            is_stale: h.is_stale,
        }
    }
}

/// Context handoff JSON model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffJson {
    /// Handoff UUID.
    pub id: String,
    /// Handoff title.
    pub title: String,
    /// Handoff summary.
    pub summary: String,
    /// Originating pane identifier.
    #[serde(default)]
    pub from_pane_id: String,
    /// Destination pane identifier.
    #[serde(default)]
    pub to_pane_id: String,
    /// Originating session identifier.
    #[serde(default)]
    pub from_session_id: String,
    /// Destination session identifier.
    #[serde(default)]
    pub to_session_id: String,
    /// Open workspace files.
    #[serde(default)]
    pub open_files: Vec<String>,
    /// Suggested next steps.
    #[serde(default)]
    pub next_steps: Vec<String>,
    /// Blocker notes.
    #[serde(default)]
    pub blocker_notes: Vec<String>,
    /// Creation timestamp in Unix milliseconds.
    #[serde(default)]
    pub created_at_unix_ms: i64,
}

impl From<&HandoffRecord> for HandoffJson {
    fn from(h: &HandoffRecord) -> Self {
        Self {
            id: h.id.clone(),
            title: h.title.clone(),
            summary: h.summary.clone(),
            from_pane_id: h.from_pane_id.clone(),
            to_pane_id: h.to_pane_id.clone(),
            from_session_id: h.from_session_id.clone(),
            to_session_id: h.to_session_id.clone(),
            open_files: h.open_files.clone(),
            next_steps: h.next_steps.clone(),
            blocker_notes: h.blocker_notes.clone(),
            created_at_unix_ms: h.created_at_unix_ms,
        }
    }
}

/// Cross-pane activity JSON model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerActivityJson {
    /// Activity record UUID.
    pub id: String,
    /// Active pane identifier.
    pub pane_id: String,
    /// Active session identifier.
    #[serde(default)]
    pub session_id: String,
    /// Numeric [`HarnessKind`] code.
    pub harness_kind: i32,
    /// Activity category (`edit`, `tool`, `prompt`, etc.).
    pub activity_kind: String,
    /// Short activity description.
    pub summary: String,
    /// Active workspace file path.
    #[serde(default)]
    pub active_file_path: String,
    /// Active tool name.
    #[serde(default)]
    pub tool_name: String,
    /// Git branch in that pane.
    #[serde(default)]
    pub git_branch: String,
    /// Recently touched workspace paths.
    #[serde(default)]
    pub touched_paths: Vec<String>,
    /// Occurrence timestamp in Unix milliseconds.
    #[serde(default)]
    pub occurred_at_unix_ms: i64,
}

impl From<&PaneActivity> for PeerActivityJson {
    fn from(a: &PaneActivity) -> Self {
        Self {
            id: a.id.clone(),
            pane_id: a.pane_id.clone(),
            session_id: a.session_id.clone(),
            harness_kind: a.harness_kind,
            activity_kind: a.activity_kind.clone(),
            summary: a.summary.clone(),
            active_file_path: a.active_file_path.clone(),
            tool_name: a.tool_name.clone(),
            git_branch: a.git_branch.clone(),
            touched_paths: a.touched_paths.clone(),
            occurred_at_unix_ms: a.occurred_at_unix_ms,
        }
    }
}

/// Formats a compact `<state_anchor>` block across compaction boundaries using
/// active tasks, inbound handoffs, open diagnostics, and touched files.
pub fn format_state_anchor(
    session_id: &str,
    workspace_root: &str,
    server_context: Option<&str>,
    tasks: &[TaskRecord],
    handoffs: &[HandoffRecord],
    diagnostics: &[Diagnostic],
    touched_files: &BTreeSet<String>,
) -> String {
    let mut lines = vec![format!(
        "<state_anchor session_id=\"{session_id}\" workspace=\"{workspace_root}\">"
    )];
    if let Some(ctx) = server_context
        && !ctx.trim().is_empty()
    {
        lines.push(ctx.trim().to_string());
    }
    if !tasks.is_empty() {
        lines.push("Active Tasks:".to_string());
        for task in tasks.iter().take(6) {
            let status = enum_label_or(TaskStatusCode::try_from(task.task_status), "open");
            let owner = if task.assignee_user_id.trim().is_empty() {
                String::new()
            } else {
                format!(" [{}]", task.assignee_user_id)
            };
            lines.push(format!("- ({status}) {}{owner}", task.title));
        }
    }
    if !handoffs.is_empty() {
        lines.push("Inbound Handoffs:".to_string());
        for h in handoffs.iter().take(4) {
            lines.push(format!(
                "- {}: {}",
                h.title,
                truncate_chars(&h.summary, 140)
            ));
        }
    }
    if !diagnostics.is_empty() {
        lines.push("Open Diagnostics:".to_string());
        for d in diagnostics.iter().take(5) {
            lines.push(format!(
                "- [{}] {}",
                d.rule_code,
                truncate_chars(&d.message, 120)
            ));
        }
    }
    if !touched_files.is_empty() {
        let joined: Vec<&str> = touched_files
            .iter()
            .rev()
            .take(15)
            .map(String::as_str)
            .collect();
        lines.push(format!("Touched Files: {}", joined.join(", ")));
    }
    lines.push("</state_anchor>".to_string());
    lines.join("\n")
}

/// Returns current UTC timestamp in Unix milliseconds.
pub fn now_unix_ms() -> i64 {
    let nanos = time::OffsetDateTime::now_utc().unix_timestamp_nanos();
    i64::try_from(nanos / 1_000_000).unwrap_or(i64::MAX)
}

/// Truncates `input` cleanly at `max_chars` without splitting UTF-8 boundaries.
pub fn truncate_chars(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = input.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let trimmed: String = prefix.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{trimmed}…")
    } else {
        prefix
    }
}

fn non_empty_opt(s: String) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn enum_label_or<T: std::fmt::Display, E>(res: Result<T, E>, fallback: &str) -> String {
    res.map(|v| v.to_string())
        .unwrap_or_else(|_| fallback.to_string())
}

fn extract_paths_from_json(value: &serde_json::Value) -> Vec<String> {
    let mut found = Vec::new();
    collect_paths_from_json(value, &mut found);
    found
}

fn collect_paths_from_json(value: &serde_json::Value, found: &mut Vec<String>) {
    let Some(obj) = value.as_object() else {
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
        if let Some(raw) = obj.get(key).and_then(|v| v.as_str()) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !found.iter().any(|p| p == trimmed) {
                found.push(trimmed.to_string());
            }
        }
    }
    for key in ["paths", "Paths"] {
        if let Some(arr) = obj.get(key).and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(raw) = item.as_str() {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() && !found.iter().any(|p| p == trimmed) {
                        found.push(trimmed.to_string());
                    }
                }
            }
        }
    }
    for key in ["edits", "Edits"] {
        if let Some(arr) = obj.get(key).and_then(|v| v.as_array()) {
            for item in arr {
                collect_paths_from_json(item, found);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_vs_write_scope_and_domain_defaults() {
        let recall = UniversalActionHttpRequest {
            resource: "memory".to_string(),
            verb: "recall".to_string(),
            query: Some("rustls".to_string()),
            ..Default::default()
        }
        .into_proto(HarnessKind::GenericMcp);
        assert_eq!(recall.scope_code, 0);
        assert_eq!(recall.domain_code, 0);

        let recall_scoped = UniversalActionHttpRequest {
            resource: "memory".to_string(),
            verb: "search".to_string(),
            scope: Some("user".to_string()),
            domain: Some("security".to_string()),
            ..Default::default()
        }
        .into_proto(HarnessKind::GenericMcp);
        assert_eq!(recall_scoped.scope_code, ScopeCode::User.as_i32());
        assert_eq!(recall_scoped.domain_code, DomainCode::Security.as_i32());

        let create = UniversalActionHttpRequest {
            resource: "memory".to_string(),
            verb: "create".to_string(),
            title: Some("t".to_string()),
            ..Default::default()
        }
        .into_proto(HarnessKind::GenericMcp);
        assert_eq!(create.scope_code, ScopeCode::Workspace.as_i32());
        assert_eq!(create.domain_code, DomainCode::General.as_i32());

        let mem0_search = Mem0CompatHttpRequest {
            operation: "search".to_string(),
            query: Some("tier".to_string()),
            ..Default::default()
        }
        .into_proto(HarnessKind::GenericMcp);
        assert_eq!(mem0_search.scope_code, 0);
        assert_eq!(mem0_search.domain_code, 0);

        let mem0_add = Mem0CompatHttpRequest {
            operation: "add".to_string(),
            content: Some("remember me".to_string()),
            ..Default::default()
        }
        .into_proto(HarnessKind::GenericMcp);
        assert_eq!(mem0_add.scope_code, ScopeCode::User.as_i32());
        assert_eq!(mem0_add.domain_code, DomainCode::Ea.as_i32());
    }
}
