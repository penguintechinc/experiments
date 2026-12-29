//! Pure-Tokio `UnixListener` HTTP/1.1 JSON server and `EdgeEngine` request router
//! serving `/v1/health`, `/v1/hook`, `/v1/action`, `/v1/modes`, `/v1/handoffs`,
//! `/v1/evaluate`, and `/v1/mem0` on `$XDG_RUNTIME_DIR/agentic-assistant-edge.sock`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::config::WrapperConfig;
use aa_protocol::enums::{DomainCode, HarnessKind, LessonKindCode, RecordStatus};
use aa_protocol::proto::{
    EvaluateDocumentResponse, HandoffRecord, MemoryRecord, PaneActivity, RunDistillationRequest,
};
use metrics::counter;
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use uuid::Uuid;

use crate::cache::EdgeCache;
use crate::client::ServerGrpcClient;
use crate::digest::SessionDigestTracker;
use crate::dto::{
    CreateHandoffHttpRequest, CreateHandoffHttpResponse, DiagnosticJson, DocWatchHitJson,
    EdgeHealthResponse, EvaluateDocumentHttpRequest, EvaluateDocumentHttpResponse, HandoffJson,
    HookHttpRequest, HookHttpResponse, Mem0CompatHttpRequest, Mem0CompatHttpResponse, MemoryJson,
    ModesUpdateRequest, ModesUpdateResponse, PeerActivityJson, RuleJson, SkillPackageJson,
    TaskJson, UniversalActionHttpRequest, UniversalActionHttpResponse, format_state_anchor,
    now_unix_ms, parse_domain_code, parse_scope_code, truncate_chars,
};
use crate::error::EdgeError;
use crate::matcher::{EvaluationContext, detect_file_collisions};
use crate::paths::{enforce_private_file, ensure_private_dir};
use crate::spool::{OfflineSpool, SpoolPayload};

const MAX_UDS_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Core request processor backing the `aa edge` UDS HTTP/1.1 listener.
#[derive(Debug)]
pub struct EdgeEngine {
    cache: Arc<EdgeCache>,
    digests: Arc<SessionDigestTracker>,
    spool: Arc<OfflineSpool>,
    grpc: ServerGrpcClient,
    default_harness: HarnessKind,
    sync_timeout: Duration,
}

impl EdgeEngine {
    /// Constructs a new [`EdgeEngine`] combining the L1 cache, session digest tracker,
    /// offline write-behind spool, and `aa-server` gRPC client.
    pub fn new(
        cache: Arc<EdgeCache>,
        digests: Arc<SessionDigestTracker>,
        spool: Arc<OfflineSpool>,
        wrapper_config: &WrapperConfig,
        bearer_token: Option<String>,
        sync_timeout_ms: u64,
    ) -> Self {
        Self {
            cache,
            digests,
            spool,
            grpc: ServerGrpcClient::new(wrapper_config.clone(), bearer_token),
            default_harness: wrapper_config.default_harness,
            sync_timeout: Duration::from_millis(sync_timeout_ms.max(250)),
        }
    }

    /// Returns a reference to the shared L1 [`EdgeCache`].
    pub fn cache(&self) -> &Arc<EdgeCache> {
        &self.cache
    }

    /// Returns a reference to the shared [`OfflineSpool`].
    pub fn spool(&self) -> &Arc<OfflineSpool> {
        &self.spool
    }

    /// Returns a reference to the configured [`ServerGrpcClient`].
    pub fn grpc_client(&self) -> &ServerGrpcClient {
        &self.grpc
    }

    /// Handles `GET /v1/health`.
    pub fn health(&self) -> EdgeHealthResponse {
        let (ea_enabled, tpm_enabled) = self.cache.modes();
        EdgeHealthResponse {
            status: "ok".to_string(),
            server_connected: self.cache.is_server_connected(),
            generation: self.cache.generation(),
            ea_enabled,
            tpm_enabled,
            spool_pending: self.spool.pending_count(),
        }
    }

    /// Handles `GET /v1/modes` and `POST /v1/modes`.
    pub async fn update_modes(&self, req: ModesUpdateRequest) -> ModesUpdateResponse {
        let (ea_enabled, tpm_enabled) = self.cache.set_modes(req.ea_enabled, req.tpm_enabled).await;
        if req.ea_enabled.is_none() && req.tpm_enabled.is_none() {
            return ModesUpdateResponse {
                ok: true,
                ea_enabled,
                tpm_enabled,
                queued_offline: false,
            };
        }

        let mut action = UniversalActionHttpRequest {
            resource: "status".to_string(),
            verb: "update".to_string(),
            ..Default::default()
        };
        action
            .attributes
            .insert("ea_enabled".to_string(), ea_enabled.to_string());
        action
            .attributes
            .insert("tpm_enabled".to_string(), tpm_enabled.to_string());

        let mut queued_offline = false;
        match self
            .grpc
            .universal_action(
                action.into_proto(self.default_harness),
                Some(self.sync_timeout),
            )
            .await
        {
            Ok(_) => self.cache.set_server_connected(true),
            Err(err) if err.is_unavailable() => {
                self.cache.set_server_connected(false);
                if let Err(spool_err) = self
                    .spool
                    .enqueue(SpoolPayload::ModesUpdate(ModesUpdateRequest {
                        ea_enabled: Some(ea_enabled),
                        tpm_enabled: Some(tpm_enabled),
                    }))
                    .await
                {
                    tracing::warn!(error = %spool_err, "failed to spool offline mode toggle");
                } else {
                    queued_offline = true;
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "server status mode update returned non-fatal rejection");
            }
        }

        ModesUpdateResponse {
            ok: true,
            ea_enabled,
            tpm_enabled,
            queued_offline,
        }
    }

    /// Handles `POST /v1/hook`: clears compaction digests when needed, forwards to
    /// `aa-server` or serves L1 cache + spools mutating hooks offline, and applies
    /// `SessionDigestTracker` delta filtering and mode gates.
    pub async fn handle_hook(&self, req: HookHttpRequest) -> HookHttpResponse {
        counter!("aa_edge_hooks_total").increment(1);
        let harness = req.resolved_harness_label();
        let proto_req = req.into_proto(self.default_harness);
        let session_id = proto_req
            .context
            .as_ref()
            .map(|c| c.session_id.clone())
            .unwrap_or_else(|| "default".to_string());
        let pane_id = proto_req
            .context
            .as_ref()
            .map(|c| c.pane_id.clone())
            .unwrap_or_default();
        let workspace_root = proto_req
            .context
            .as_ref()
            .map(|c| c.workspace_root.clone())
            .unwrap_or_default();
        let event_name = proto_req.hook_event.trim().to_string();

        if event_name.eq_ignore_ascii_case("PreCompact")
            || event_name.eq_ignore_ascii_case("PostCompact")
        {
            self.digests
                .clear_session_digests(&harness, &session_id)
                .await;
        }

        if !proto_req.changed_paths.is_empty() {
            self.digests
                .record_touched_files(&harness, &session_id, &proto_req.changed_paths)
                .await;
        }

        // Keep local cross-pane radar immediately up to date on PreToolUse/PostToolUse
        // and non-empty PreInvocation/PostInvocation turns (Antigravity swarm workers).
        let is_tool_event = event_name.eq_ignore_ascii_case("PreToolUse")
            || event_name.eq_ignore_ascii_case("PostToolUse");
        let is_invocation_with_content = (event_name.eq_ignore_ascii_case("PreInvocation")
            || event_name.eq_ignore_ascii_case("PostInvocation"))
            && (!proto_req.prompt_text.trim().is_empty()
                || !proto_req.tool_output_summary.trim().is_empty());
        if is_tool_event || is_invocation_with_content {
            let activity_kind = if event_name.eq_ignore_ascii_case("PostToolUse") {
                "tool_complete".to_string()
            } else if event_name.eq_ignore_ascii_case("PreToolUse") {
                "tool_start".to_string()
            } else {
                event_name.to_ascii_lowercase()
            };
            let summary = if is_tool_event {
                format!(
                    "{} {}",
                    proto_req.tool_name,
                    truncate_chars(&proto_req.active_file_path, 80)
                )
                .trim()
                .to_string()
            } else if event_name.eq_ignore_ascii_case("PostInvocation")
                && !proto_req.tool_output_summary.trim().is_empty()
            {
                truncate_chars(proto_req.tool_output_summary.trim(), 120)
            } else {
                truncate_chars(proto_req.prompt_text.trim(), 120)
            };
            let activity = PaneActivity {
                id: format!("local:{pane_id}"),
                tenant_id: String::new(),
                team_id: String::new(),
                workspace_id: proto_req
                    .context
                    .as_ref()
                    .map(|c| c.workspace_id.clone())
                    .unwrap_or_default(),
                session_id: session_id.clone(),
                pane_id: if pane_id.is_empty() {
                    format!("{harness}:{session_id}")
                } else {
                    pane_id.clone()
                },
                user_id: String::new(),
                harness_kind: proto_req
                    .context
                    .as_ref()
                    .map(|c| c.harness_kind)
                    .unwrap_or_else(|| self.default_harness.as_i32()),
                domain_code: DomainCode::General.as_i32(),
                activity_kind,
                summary,
                active_file_path: proto_req.active_file_path.clone(),
                tool_name: proto_req.tool_name.clone(),
                git_branch: proto_req.git_branch.clone(),
                touched_paths: proto_req.changed_paths.clone(),
                status_code: RecordStatus::Active.as_i32(),
                occurred_at_unix_ms: now_unix_ms(),
            };
            self.cache.record_local_activity(activity).await;
        }

        let mut response = match self
            .grpc
            .handle_hook(proto_req.clone(), Some(self.sync_timeout))
            .await
        {
            Ok(resp) => {
                self.cache.set_server_connected(true);
                HookHttpResponse::from_proto(resp, false)
            }
            Err(err) if err.is_unavailable() => {
                self.cache.set_server_connected(false);
                if should_spool_hook(&event_name)
                    && let Err(spool_err) =
                        self.spool.enqueue(SpoolPayload::Hook(req.clone())).await
                {
                    tracing::warn!(error = %spool_err, "failed to spool offline hook event");
                }
                self.evaluate_hook_offline(
                    &proto_req,
                    &session_id,
                    &pane_id,
                    &event_name,
                    &err.to_string(),
                )
                .await
            }
            Err(err) => {
                tracing::warn!(error = %err, hook_event = %event_name, "server HandleHook returned error; serving degraded local evaluation");
                self.evaluate_hook_offline(
                    &proto_req,
                    &session_id,
                    &pane_id,
                    &event_name,
                    &err.to_string(),
                )
                .await
            }
        };

        // Apply independent EA / TPM mode filtering.
        let (ea_enabled, tpm_enabled) = self.cache.modes();
        if !ea_enabled {
            response.recalled_memories.clear();
            response.suggested_tasks.clear();
            response.active_handoffs.clear();
        }
        if !tpm_enabled {
            response.allow = true;
            response.block_reason = None;
            response.diagnostics.clear();
            response.doc_watch_hits.clear();
            response.peer_activities.clear();
        }

        // Antigravity PreToolUse queues warnings into session state and surfaces them on PostInvocation.
        if harness == "antigravity" || harness == "agy" {
            if event_name.eq_ignore_ascii_case("PreToolUse") {
                let mut to_queue = response.warnings.clone();
                if !response.allow
                    && let Some(ref reason) = response.block_reason
                {
                    to_queue.push(format!("Policy alert: {reason}"));
                }
                for d in &response.diagnostics {
                    to_queue.push(format!("Rule {}: {}", d.rule_code, d.message));
                }
                for peer in &response.peer_activities {
                    if !peer.active_file_path.trim().is_empty() {
                        to_queue.push(format!(
                            "Cross-pane activity on {}: {}",
                            peer.active_file_path, peer.pane_id
                        ));
                    }
                }
                if !to_queue.is_empty() {
                    self.digests
                        .queue_warnings(&harness, &session_id, to_queue)
                        .await;
                }
            } else if event_name.eq_ignore_ascii_case("PostInvocation") {
                let drained = self.digests.drain_warnings(&harness, &session_id).await;
                for w in drained {
                    if !response.warnings.iter().any(|existing| existing == &w) {
                        response.warnings.push(w);
                    }
                }
            }
        }

        // Apply SessionDigestTracker delta filtering so unchanged preferences/facts
        // are not re-injected redundantly on consecutive turns in the same session.
        if event_name.eq_ignore_ascii_case("PreCompact") {
            let snap = self.cache.snapshot().await;
            let touched = self.digests.touched_files(&harness, &session_id).await;
            let tasks: Vec<_> = snap.open_tasks.into_iter().take(6).collect();
            let handoffs = snap.active_handoffs;
            let diags = snap.active_diagnostics;
            response.state_anchor = Some(format_state_anchor(
                &session_id,
                &workspace_root,
                response.injected_context.as_deref(),
                &tasks,
                &handoffs,
                &diags,
                &touched,
            ));
        } else {
            let had_memories = !response.recalled_memories.is_empty();
            response.recalled_memories = self
                .digests
                .filter_delta_memory_json(&harness, &session_id, response.recalled_memories)
                .await;
            if let Some(ref ctx_text) = response.injected_context {
                let changed = self
                    .digests
                    .should_inject_context(&harness, &session_id, ctx_text)
                    .await;
                let has_other_new = !response.recalled_memories.is_empty()
                    || !response.warnings.is_empty()
                    || !response.active_handoffs.is_empty()
                    || !response.diagnostics.is_empty();
                if !changed && (!had_memories || !has_other_new) {
                    response.injected_context = None;
                }
            }
        }

        response
    }

    async fn evaluate_hook_offline(
        &self,
        proto_req: &aa_protocol::proto::HandleHookRequest,
        session_id: &str,
        pane_id: &str,
        event_name: &str,
        reason: &str,
    ) -> HookHttpResponse {
        let snap = self.cache.snapshot().await;
        let (ea_enabled, tpm_enabled) = self.cache.modes();
        let mut warnings = Vec::new();
        let mut diagnostics = Vec::new();
        let mut doc_watch_hits = Vec::new();
        let mut allow = true;
        let mut block_reason = None;

        // Evaluate local rules and doc watches against changed paths when TPM mode is active.
        if tpm_enabled && !proto_req.changed_paths.is_empty() {
            let matched = snap
                .matcher
                .matching_rules_for_paths(&proto_req.changed_paths);
            for rule in matched {
                if rule.blocking && event_name.eq_ignore_ascii_case("PreToolUse") {
                    warnings.push(format!(
                        "Rule `{}` applies to edited file ({})",
                        rule.code, rule.title
                    ));
                }
            }
            let hits = snap.matcher.check_doc_watches(&proto_req.changed_paths);
            for hit in &hits {
                doc_watch_hits.push(DocWatchHitJson::from(hit));
                if hit.is_stale {
                    warnings.push(hit.reason.clone());
                }
            }
        }

        // Cross-pane & open-task collision radar (TPM-gated, strictly intra-repo).
        let ws_root = proto_req
            .context
            .as_ref()
            .map(|c| c.workspace_root.trim())
            .unwrap_or("");
        let scoped_activities: Vec<PaneActivity> = snap
            .recent_activities
            .iter()
            .filter(|a| ws_root.is_empty() || a.workspace_id == ws_root)
            .cloned()
            .collect();
        let scoped_tasks: Vec<_> = snap
            .open_tasks
            .iter()
            .filter(|t| ws_root.is_empty() || t.workspace_id == ws_root)
            .cloned()
            .collect();
        if tpm_enabled {
            let collisions = detect_file_collisions(
                &proto_req.changed_paths,
                (!pane_id.is_empty()).then_some(pane_id),
                (!session_id.is_empty()).then_some(session_id),
                &scoped_activities,
                &scoped_tasks,
            );
            for col in &collisions {
                warnings.push(col.summary.clone());
            }
        }

        // On Stop hook: surface cached blocking diagnostics or stale doc watches.
        if tpm_enabled && event_name.eq_ignore_ascii_case("Stop") {
            for diag in &snap.active_diagnostics {
                diagnostics.push(DiagnosticJson::from(diag));
            }
            if !doc_watch_hits.is_empty() {
                allow = false;
                block_reason = Some(format!(
                    "Stale documentation watch(es): {}",
                    doc_watch_hits
                        .iter()
                        .map(|h| h.doc_path.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }

        // On SessionStart or UserPromptSubmit: recall matching pinned memories (only User+Ea crosses repos).
        let mut recalled_memories = Vec::new();
        if ea_enabled
            && (event_name.eq_ignore_ascii_case("SessionStart")
                || event_name.eq_ignore_ascii_case("UserPromptSubmit")
                || event_name.eq_ignore_ascii_case("PreInvocation"))
        {
            let query_lower = proto_req.prompt_text.to_ascii_lowercase();
            let user_scope = aa_protocol::enums::ScopeCode::User.as_i32();
            let ea_domain = DomainCode::Ea.as_i32();
            for mem in &snap.pinned_memories {
                let allowed_cross_repo = ws_root.is_empty()
                    || mem.workspace_id == ws_root
                    || (mem.scope_code == user_scope && mem.domain_code == ea_domain);
                if !allowed_cross_repo {
                    continue;
                }
                if query_lower.is_empty()
                    || mem.title.to_ascii_lowercase().contains(&query_lower)
                    || mem.content.to_ascii_lowercase().contains(&query_lower)
                    || query_lower
                        .split_whitespace()
                        .any(|w| w.len() >= 4 && mem.content.to_ascii_lowercase().contains(w))
                {
                    recalled_memories.push(MemoryJson::from(mem));
                }
                if recalled_memories.len() >= 8 {
                    break;
                }
            }
        }

        let active_handoffs: Vec<HandoffJson> = if ea_enabled {
            snap.active_handoffs
                .iter()
                .filter(|h| {
                    let addressed_to_caller = (!session_id.is_empty()
                        && h.to_session_id == session_id)
                        || (!pane_id.is_empty() && h.to_pane_id == pane_id);
                    let unaddressed_same_repo = h.to_session_id.is_empty()
                        && h.to_pane_id.is_empty()
                        && (ws_root.is_empty() || h.workspace_id == ws_root);
                    addressed_to_caller || unaddressed_same_repo
                })
                .take(5)
                .map(HandoffJson::from)
                .collect()
        } else {
            Vec::new()
        };
        let suggested_tasks: Vec<TaskJson> =
            scoped_tasks.iter().take(6).map(TaskJson::from).collect();
        let peer_activities: Vec<PeerActivityJson> = if tpm_enabled {
            scoped_activities
                .iter()
                .filter(|a| {
                    (pane_id.is_empty() || a.pane_id != pane_id)
                        && (session_id.is_empty() || a.session_id != session_id)
                })
                .take(6)
                .map(PeerActivityJson::from)
                .collect()
        } else {
            Vec::new()
        };

        HookHttpResponse {
            allow,
            block_reason,
            injected_context: None,
            state_anchor: None,
            estimated_tokens: 0,
            warnings,
            recalled_memories,
            diagnostics,
            doc_watch_hits,
            active_handoffs,
            suggested_tasks,
            peer_activities,
            degraded: true,
            error: Some(reason.to_string()),
        }
    }

    /// Handles `POST /v1/action`, dispatching to `aa-server` or serving L1 cache /
    /// spooling write actions offline.
    pub async fn handle_action(
        &self,
        req: UniversalActionHttpRequest,
    ) -> UniversalActionHttpResponse {
        counter!("aa_edge_actions_total").increment(1);
        let resource = req.resource.trim().to_ascii_lowercase();
        let verb = req.verb.trim().to_ascii_lowercase();

        if verb == "distill" {
            let distill_req = RunDistillationRequest {
                api_version: SUPPORTED_API_VERSION.to_string(),
                context: Some(
                    req.context
                        .clone()
                        .unwrap_or_default()
                        .into_proto(self.default_harness),
                ),
                domain_code: parse_domain_code(req.domain.as_deref(), req.domain_code),
                scope_code: parse_scope_code(req.scope.as_deref(), req.scope_code),
                lookback_hours: 24,
                min_signal_count: 3,
                dry_run: req.attributes.get("dry_run").is_some_and(|v| v == "true"),
                auto_propose_rules: true,
            };
            return match self
                .grpc
                .run_distillation(distill_req, Some(Duration::from_secs(15)))
                .await
            {
                Ok(res) => {
                    self.cache.set_server_connected(true);
                    let total = u32::try_from(
                        res.distilled_memories.len()
                            + res.candidate_packages.len()
                            + res.rule_proposals.len(),
                    )
                    .unwrap_or(u32::MAX);
                    UniversalActionHttpResponse {
                        ok: true,
                        summary: format!(
                            "Distillation run {} examined {} events",
                            res.run_id, res.examined_events
                        ),
                        total_count: total,
                        memories: res
                            .distilled_memories
                            .iter()
                            .map(MemoryJson::from)
                            .collect(),
                        packages: res
                            .candidate_packages
                            .iter()
                            .map(SkillPackageJson::from)
                            .collect(),
                        proposals: res.rule_proposals.iter().map(Into::into).collect(),
                        ..Default::default()
                    }
                }
                Err(err) => {
                    if err.is_unavailable() {
                        self.cache.set_server_connected(false);
                    }
                    UniversalActionHttpResponse {
                        ok: false,
                        summary: format!("Distillation requires live aa-server: {err}"),
                        degraded: true,
                        ..Default::default()
                    }
                }
            };
        }

        let proto_req = req.into_proto(self.default_harness);
        match self
            .grpc
            .universal_action(
                proto_req,
                Some(self.sync_timeout.max(Duration::from_secs(5))),
            )
            .await
        {
            Ok(resp) => {
                self.cache.set_server_connected(true);
                resp.into()
            }
            Err(err) if err.is_unavailable() => {
                self.cache.set_server_connected(false);
                self.handle_action_offline(&resource, &verb, req).await
            }
            Err(err) => UniversalActionHttpResponse {
                ok: false,
                summary: err.to_string(),
                degraded: false,
                ..Default::default()
            },
        }
    }

    async fn handle_action_offline(
        &self,
        resource: &str,
        verb: &str,
        req: UniversalActionHttpRequest,
    ) -> UniversalActionHttpResponse {
        let snap = self.cache.snapshot().await;
        let limit = usize::try_from(req.limit.unwrap_or(20)).unwrap_or(20);
        let q_lower = req.query.as_deref().unwrap_or("").to_ascii_lowercase();

        if matches!(verb, "search" | "list" | "get") {
            let mut out = UniversalActionHttpResponse {
                ok: true,
                degraded: true,
                ..Default::default()
            };
            match resource {
                "memory" | "memories" => {
                    out.memories = snap
                        .pinned_memories
                        .iter()
                        .filter(|m| {
                            q_lower.is_empty()
                                || m.title.to_ascii_lowercase().contains(&q_lower)
                                || m.content.to_ascii_lowercase().contains(&q_lower)
                        })
                        .take(limit)
                        .map(MemoryJson::from)
                        .collect();
                    out.total_count = u32::try_from(out.memories.len()).unwrap_or(u32::MAX);
                    out.summary = format!(
                        "Returned {} cached memory record(s) (offline L1 cache)",
                        out.memories.len()
                    );
                }
                "task" | "tasks" | "board" => {
                    out.tasks = snap
                        .open_tasks
                        .iter()
                        .filter(|t| {
                            q_lower.is_empty()
                                || t.title.to_ascii_lowercase().contains(&q_lower)
                                || t.description.to_ascii_lowercase().contains(&q_lower)
                        })
                        .take(limit)
                        .map(TaskJson::from)
                        .collect();
                    out.total_count = u32::try_from(out.tasks.len()).unwrap_or(u32::MAX);
                    out.summary = format!(
                        "Returned {} cached task(s) (offline L1 cache)",
                        out.tasks.len()
                    );
                }
                "rule" | "rules" => {
                    out.rules = snap
                        .rules
                        .iter()
                        .filter(|r| {
                            q_lower.is_empty()
                                || r.code.to_ascii_lowercase().contains(&q_lower)
                                || r.title.to_ascii_lowercase().contains(&q_lower)
                        })
                        .take(limit)
                        .map(RuleJson::from)
                        .collect();
                    out.total_count = u32::try_from(out.rules.len()).unwrap_or(u32::MAX);
                    out.summary = format!(
                        "Returned {} cached rule(s) (offline L1 cache)",
                        out.rules.len()
                    );
                }
                "package" | "packages" | "skill" | "skills" => {
                    out.packages = snap
                        .active_packages
                        .iter()
                        .take(limit)
                        .map(SkillPackageJson::from)
                        .collect();
                    out.total_count = u32::try_from(out.packages.len()).unwrap_or(u32::MAX);
                    out.summary = format!(
                        "Returned {} cached skill package(s) (offline L1 cache)",
                        out.packages.len()
                    );
                }
                "doc_watch" | "doc_watches" => {
                    out.doc_watches = snap
                        .doc_watches
                        .iter()
                        .take(limit)
                        .map(Into::into)
                        .collect();
                    out.total_count = u32::try_from(out.doc_watches.len()).unwrap_or(u32::MAX);
                    out.summary = format!(
                        "Returned {} cached doc watch(es) (offline L1 cache)",
                        out.doc_watches.len()
                    );
                }
                "handoff" | "handoffs" => {
                    out.handoffs = snap
                        .active_handoffs
                        .iter()
                        .take(limit)
                        .map(HandoffJson::from)
                        .collect();
                    out.total_count = u32::try_from(out.handoffs.len()).unwrap_or(u32::MAX);
                    out.summary = format!(
                        "Returned {} cached handoff(s) (offline L1 cache)",
                        out.handoffs.len()
                    );
                }
                "activity" | "activities" => {
                    out.activities = snap
                        .recent_activities
                        .iter()
                        .take(limit)
                        .map(PeerActivityJson::from)
                        .collect();
                    out.total_count = u32::try_from(out.activities.len()).unwrap_or(u32::MAX);
                    out.summary = format!(
                        "Returned {} cached pane activity item(s) (offline L1 cache)",
                        out.activities.len()
                    );
                }
                "status" => {
                    let (ea, tpm) = self.cache.modes();
                    out.summary = format!(
                        "Edge offline L1 mode (generation={}, EA={}, TPM={}, spool_pending={})",
                        snap.generation,
                        ea,
                        tpm,
                        self.spool.pending_count()
                    );
                }
                other => {
                    out.ok = false;
                    out.summary = format!("Offline cache does not support `{other}` queries");
                }
            }
            return out;
        }

        // Write mutation: update L1 optimistically for memories/handoffs and spool to disk.
        if (resource == "memory" || resource == "memories") && verb == "create" {
            let mem = MemoryRecord {
                id: Uuid::new_v4().to_string(),
                tenant_id: String::new(),
                team_id: String::new(),
                workspace_id: String::new(),
                user_id: String::new(),
                scope_code: parse_scope_code(req.scope.as_deref(), req.scope_code),
                domain_code: parse_domain_code(req.domain.as_deref(), req.domain_code),
                status_code: RecordStatus::Active.as_i32(),
                lesson_kind: LessonKindCode::Convention.as_i32(),
                title: req.title.clone().unwrap_or_default(),
                content: req.body.clone().unwrap_or_default(),
                tags: req.tags.clone(),
                file_refs: req.file_refs.clone(),
                relevance_score: 1.0,
                recall_count: 0,
                created_at_unix_ms: now_unix_ms(),
                updated_at_unix_ms: now_unix_ms(),
                sanitized: false,
            };
            self.cache.record_local_memory(mem).await;
        }

        match self.spool.enqueue(SpoolPayload::UniversalAction(req)).await {
            Ok(entry) => UniversalActionHttpResponse {
                ok: true,
                summary: format!(
                    "Server offline; queued {resource}.{verb} in spool ({})",
                    entry.id
                ),
                degraded: true,
                ..Default::default()
            },
            Err(err) => UniversalActionHttpResponse {
                ok: false,
                summary: format!("Failed to spool offline action: {err}"),
                degraded: true,
                ..Default::default()
            },
        }
    }

    /// Handles `POST /v1/handoffs`.
    pub async fn create_handoff(
        &self,
        req: CreateHandoffHttpRequest,
    ) -> Result<CreateHandoffHttpResponse, EdgeError> {
        let proto_req = req.into_proto(self.default_harness);
        match self
            .grpc
            .create_handoff(
                proto_req.clone(),
                Some(self.sync_timeout.max(Duration::from_secs(5))),
            )
            .await
        {
            Ok(res) => {
                self.cache.set_server_connected(true);
                let handoff = res.handoff.ok_or_else(|| {
                    EdgeError::InvalidRequest(
                        "server returned empty CreateHandoffResponse".to_string(),
                    )
                })?;
                self.cache.record_local_handoff(handoff.clone()).await;
                Ok(CreateHandoffHttpResponse {
                    ok: true,
                    handoff: HandoffJson::from(&handoff),
                    queued_offline: false,
                })
            }
            Err(err) if err.is_unavailable() => {
                self.cache.set_server_connected(false);
                let now = now_unix_ms();
                let ctx = proto_req.context.unwrap_or_default();
                let local_handoff = HandoffRecord {
                    id: Uuid::new_v4().to_string(),
                    tenant_id: ctx.tenant_id,
                    team_id: ctx.team_id,
                    workspace_id: ctx.workspace_id,
                    from_session_id: ctx.session_id,
                    to_session_id: proto_req.to_session_id,
                    from_pane_id: ctx.pane_id,
                    to_pane_id: proto_req.to_pane_id,
                    from_harness: ctx.harness_kind,
                    to_harness: proto_req.to_harness,
                    status_code: RecordStatus::Active.as_i32(),
                    title: proto_req.title,
                    summary: proto_req.summary,
                    open_files: proto_req.open_files,
                    next_steps: proto_req.next_steps,
                    blocker_notes: proto_req.blocker_notes,
                    task_ids: proto_req.task_ids,
                    memory_ids: proto_req.memory_ids,
                    created_at_unix_ms: now,
                    expires_at_unix_ms: if proto_req.ttl_seconds > 0 {
                        now + proto_req.ttl_seconds * 1_000
                    } else {
                        0
                    },
                };
                self.cache.record_local_handoff(local_handoff.clone()).await;
                self.spool.enqueue(SpoolPayload::CreateHandoff(req)).await?;
                Ok(CreateHandoffHttpResponse {
                    ok: true,
                    handoff: HandoffJson::from(&local_handoff),
                    queued_offline: true,
                })
            }
            Err(err) => Err(err),
        }
    }

    /// Handles `POST /v1/evaluate` via the sub-3ms L1 `LocalRuleMatcher` + contextual
    /// hover enrichment, falling back to server `EvaluateDocument` if the L1 cache
    /// has not yet received any rules or doc watches.
    pub async fn evaluate_document(
        &self,
        req: EvaluateDocumentHttpRequest,
    ) -> EvaluateDocumentHttpResponse {
        let snap = self.cache.snapshot().await;
        let current_pane = req.context.as_ref().map(|c| c.pane_id.as_str());
        let current_session = req.context.as_ref().map(|c| c.session_id.as_str());
        let (_, tpm_enabled) = self.cache.modes();

        if !tpm_enabled {
            return EvaluateDocumentHttpResponse {
                file_path: req.file_path,
                ..Default::default()
            };
        }

        if snap.matcher.rule_count() == 0
            && snap.matcher.doc_watch_count() == 0
            && self.cache.is_server_connected()
            && let Ok(resp) = self
                .grpc
                .evaluate_document(
                    req.into_proto(self.default_harness),
                    Some(self.sync_timeout),
                )
                .await
        {
            return resp.into();
        }

        let eval_ctx = EvaluationContext {
            recent_activities: &snap.recent_activities,
            open_tasks: &snap.open_tasks,
            pinned_memories: &snap.pinned_memories,
            current_pane_id: current_pane,
            current_session_id: current_session,
            cursor: req.cursor.map(Into::into),
            include_hover: req.include_hover,
            include_code_actions: req.include_code_actions,
            check_doc_watches: req.check_doc_watches,
        };
        let outcome = snap
            .matcher
            .evaluate_document(&req.file_path, &req.content, &eval_ctx);

        EvaluateDocumentResponse {
            file_path: outcome.file_path,
            diagnostics: outcome.diagnostics,
            hover: outcome.hover,
            code_actions: outcome.code_actions,
            matched_rules: outcome.matched_rules,
            doc_watch_hits: outcome.doc_watch_hits,
            has_blocking_diagnostics: outcome.has_blocking_diagnostics,
            evaluation_ms: outcome.evaluation_ms,
        }
        .into()
    }

    /// Handles `POST /v1/mem0` for `aa-mcp` Mem0 compatibility tools.
    pub async fn handle_mem0(&self, req: Mem0CompatHttpRequest) -> Mem0CompatHttpResponse {
        let op = req.operation.trim().to_ascii_lowercase();
        let proto_req = req.into_proto(self.default_harness);
        match self
            .grpc
            .mem0_compat(
                proto_req,
                Some(self.sync_timeout.max(Duration::from_secs(5))),
            )
            .await
        {
            Ok(resp) => {
                self.cache.set_server_connected(true);
                resp.into()
            }
            Err(err) if err.is_unavailable() => {
                self.cache.set_server_connected(false);
                if op == "search" || op == "get_all" {
                    let snap = self.cache.snapshot().await;
                    let q_lower = req.query.as_deref().unwrap_or("").to_ascii_lowercase();
                    let limit = usize::try_from(req.limit.unwrap_or(10)).unwrap_or(10);
                    let memories: Vec<MemoryJson> = snap
                        .pinned_memories
                        .iter()
                        .filter(|m| {
                            q_lower.is_empty()
                                || m.content.to_ascii_lowercase().contains(&q_lower)
                                || m.title.to_ascii_lowercase().contains(&q_lower)
                        })
                        .take(limit)
                        .map(MemoryJson::from)
                        .collect();
                    return Mem0CompatHttpResponse {
                        ok: true,
                        message: format!(
                            "Returned {} cached memory record(s) (offline L1 cache)",
                            memories.len()
                        ),
                        memory: None,
                        memories,
                        degraded: true,
                    };
                }

                if op == "add"
                    && let Some(ref content) = req.content
                {
                    let mem = MemoryRecord {
                        id: Uuid::new_v4().to_string(),
                        tenant_id: String::new(),
                        team_id: String::new(),
                        workspace_id: String::new(),
                        user_id: req.user_id.clone().unwrap_or_default(),
                        scope_code: parse_scope_code(req.scope.as_deref(), req.scope_code),
                        domain_code: req.domain_code.unwrap_or(DomainCode::General.as_i32()),
                        status_code: RecordStatus::Active.as_i32(),
                        lesson_kind: LessonKindCode::Convention.as_i32(),
                        title: String::new(),
                        content: content.clone(),
                        tags: req.tags.clone(),
                        file_refs: Vec::new(),
                        relevance_score: 1.0,
                        recall_count: 0,
                        created_at_unix_ms: now_unix_ms(),
                        updated_at_unix_ms: now_unix_ms(),
                        sanitized: false,
                    };
                    self.cache.record_local_memory(mem.clone()).await;
                    match self.spool.enqueue(SpoolPayload::Mem0Compat(req)).await {
                        Ok(_) => {
                            return Mem0CompatHttpResponse {
                                ok: true,
                                message: "Queued offline in aa-edge spool".to_string(),
                                memory: Some(MemoryJson::from(&mem)),
                                memories: Vec::new(),
                                degraded: true,
                            };
                        }
                        Err(spool_err) => {
                            return Mem0CompatHttpResponse {
                                ok: false,
                                message: format!("Offline spool error: {spool_err}"),
                                memory: None,
                                memories: Vec::new(),
                                degraded: true,
                            };
                        }
                    }
                }

                match self.spool.enqueue(SpoolPayload::Mem0Compat(req)).await {
                    Ok(_) => Mem0CompatHttpResponse {
                        ok: true,
                        message: format!("Queued mem0 `{op}` offline in aa-edge spool"),
                        memory: None,
                        memories: Vec::new(),
                        degraded: true,
                    },
                    Err(spool_err) => Mem0CompatHttpResponse {
                        ok: false,
                        message: format!("Offline spool error: {spool_err}"),
                        memory: None,
                        memories: Vec::new(),
                        degraded: true,
                    },
                }
            }
            Err(err) => Mem0CompatHttpResponse {
                ok: false,
                message: err.to_string(),
                memory: None,
                memories: Vec::new(),
                degraded: false,
            },
        }
    }
}

fn should_spool_hook(event_name: &str) -> bool {
    let lower = event_name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "posttooluse"
            | "stop"
            | "sessionstart"
            | "userpromptsubmit"
            | "preinvocation"
            | "postinvocation"
            | "subagentstart"
            | "subagentstop"
    )
}

/// Binds the `0600` Unix Domain Socket at `socket_path` and serves HTTP/1.1 JSON
/// requests until `shutdown_rx` signals `true`.
pub async fn serve_unix_http(
    socket_path: &Path,
    engine: Arc<EdgeEngine>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), EdgeError> {
    if let Some(parent) = socket_path.parent() {
        ensure_private_dir(parent)?;
    }

    if socket_path.exists() {
        if UnixStream::connect(socket_path).await.is_ok() {
            return Err(EdgeError::SocketInUse(socket_path.to_path_buf()));
        }
        std::fs::remove_file(socket_path)?;
    }

    let listener = UnixListener::bind(socket_path)?;
    enforce_private_file(socket_path)?;
    tracing::info!(socket = %socket_path.display(), "aa-edge HTTP/1.1 UDS listener ready");

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _addr)) => {
                        let eng = Arc::clone(&engine);
                        tokio::spawn(async move {
                            if let Err(err) = handle_http_connection(stream, eng).await {
                                tracing::debug!(error = %err, "edge UDS HTTP connection ended");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "edge UDS accept error");
                    }
                }
            }
        }
    }

    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }
    Ok(())
}

async fn handle_http_connection(
    stream: UnixStream,
    engine: Arc<EdgeEngine>,
) -> Result<(), EdgeError> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let mut request_line = String::new();
    let n = reader.read_line(&mut request_line).await?;
    if n == 0 {
        return Ok(());
    }

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("");
    let path = raw_target.split('?').next().unwrap_or(raw_target);

    if method.is_empty() || path.is_empty() {
        write_json_response(
            &mut write_half,
            400,
            "Bad Request",
            &serde_json::json!({"error": "malformed HTTP request line"}),
        )
        .await?;
        return Ok(());
    }

    let mut content_length: usize = 0;
    let mut is_chunked = false;
    let mut expect_continue = false;

    loop {
        let mut header_line = String::new();
        let bytes = reader.read_line(&mut header_line).await?;
        if bytes == 0 || header_line == "\r\n" || header_line == "\n" {
            break;
        }
        if let Some((k, v)) = header_line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "content-length" {
                content_length = val.parse::<usize>().map_err(|_| {
                    EdgeError::HttpProtocol(format!("invalid Content-Length: {val:?}"))
                })?;
            } else if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            } else if key == "expect" && val.eq_ignore_ascii_case("100-continue") {
                expect_continue = true;
            }
        }
    }

    if expect_continue {
        write_half
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .await?;
        write_half.flush().await?;
    }

    let body = if is_chunked {
        read_chunked_request_body(&mut reader).await?
    } else if content_length > MAX_UDS_HTTP_BODY_BYTES {
        write_json_response(
            &mut write_half,
            413,
            "Payload Too Large",
            &serde_json::json!({"error": "request body exceeds 8 MiB limit"}),
        )
        .await?;
        return Ok(());
    } else if content_length > 0 {
        let mut buf = vec![0_u8; content_length];
        reader.read_exact(&mut buf).await?;
        buf
    } else {
        Vec::new()
    };

    match (method, path) {
        ("GET", "/v1/health") => {
            let resp = engine.health();
            write_json_response(&mut write_half, 200, "OK", &resp).await?;
        }
        ("GET", "/v1/modes") => {
            let resp = engine
                .update_modes(ModesUpdateRequest {
                    ea_enabled: None,
                    tpm_enabled: None,
                })
                .await;
            write_json_response(&mut write_half, 200, "OK", &resp).await?;
        }
        ("POST", "/v1/modes") => match parse_json_body::<ModesUpdateRequest>(&body) {
            Ok(req) => {
                let resp = engine.update_modes(req).await;
                write_json_response(&mut write_half, 200, "OK", &resp).await?;
            }
            Err(err) => {
                write_json_response(
                    &mut write_half,
                    400,
                    "Bad Request",
                    &serde_json::json!({"error": err.to_string()}),
                )
                .await?;
            }
        },
        ("POST", "/v1/hook") => match parse_json_body::<HookHttpRequest>(&body) {
            Ok(req) => {
                let resp = engine.handle_hook(req).await;
                write_json_response(&mut write_half, 200, "OK", &resp).await?;
            }
            Err(err) => {
                write_json_response(
                    &mut write_half,
                    400,
                    "Bad Request",
                    &serde_json::json!({"error": err.to_string()}),
                )
                .await?;
            }
        },
        ("POST", "/v1/action") => match parse_json_body::<UniversalActionHttpRequest>(&body) {
            Ok(req) => {
                let resp = engine.handle_action(req).await;
                write_json_response(&mut write_half, 200, "OK", &resp).await?;
            }
            Err(err) => {
                write_json_response(
                    &mut write_half,
                    400,
                    "Bad Request",
                    &serde_json::json!({"error": err.to_string()}),
                )
                .await?;
            }
        },
        ("POST", "/v1/handoffs") => match parse_json_body::<CreateHandoffHttpRequest>(&body) {
            Ok(req) => match engine.create_handoff(req).await {
                Ok(resp) => {
                    write_json_response(&mut write_half, 200, "OK", &resp).await?;
                }
                Err(err) => {
                    write_json_response(
                        &mut write_half,
                        502,
                        "Bad Gateway",
                        &serde_json::json!({"ok": false, "error": err.to_string()}),
                    )
                    .await?;
                }
            },
            Err(err) => {
                write_json_response(
                    &mut write_half,
                    400,
                    "Bad Request",
                    &serde_json::json!({"error": err.to_string()}),
                )
                .await?;
            }
        },
        ("POST", "/v1/evaluate") => match parse_json_body::<EvaluateDocumentHttpRequest>(&body) {
            Ok(req) => {
                let resp = engine.evaluate_document(req).await;
                write_json_response(&mut write_half, 200, "OK", &resp).await?;
            }
            Err(err) => {
                write_json_response(
                    &mut write_half,
                    400,
                    "Bad Request",
                    &serde_json::json!({"error": err.to_string()}),
                )
                .await?;
            }
        },
        ("POST", "/v1/mem0") => match parse_json_body::<Mem0CompatHttpRequest>(&body) {
            Ok(req) => {
                let resp = engine.handle_mem0(req).await;
                write_json_response(&mut write_half, 200, "OK", &resp).await?;
            }
            Err(err) => {
                write_json_response(
                    &mut write_half,
                    400,
                    "Bad Request",
                    &serde_json::json!({"error": err.to_string()}),
                )
                .await?;
            }
        },
        _ => {
            write_json_response(
                &mut write_half,
                404,
                "Not Found",
                &serde_json::json!({"error": format!("unknown route: {method} {path}")}),
            )
            .await?;
        }
    }

    Ok(())
}

fn parse_json_body<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, EdgeError> {
    if bytes.is_empty() {
        Ok(serde_json::from_slice(b"{}")?)
    } else {
        Ok(serde_json::from_slice(bytes)?)
    }
}

async fn write_json_response<W: tokio::io::AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    status: u16,
    reason: &str,
    payload: &T,
) -> Result<(), EdgeError> {
    let body = serde_json::to_vec(payload)?;
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    writer.write_all(header.as_bytes()).await?;
    writer.write_all(&body).await?;
    writer.flush().await?;
    Ok(())
}

async fn read_chunked_request_body<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
) -> Result<Vec<u8>, EdgeError> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader.read_line(&mut size_line).await?;
        if n == 0 {
            break;
        }
        let size_hex = size_line.trim().split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| EdgeError::HttpProtocol(format!("invalid chunk size {size_hex:?}")))?;
        if chunk_size == 0 {
            break;
        }
        if out.len().saturating_add(chunk_size) > MAX_UDS_HTTP_BODY_BYTES {
            return Err(EdgeError::HttpProtocol(
                "chunked request body exceeds 8 MiB limit".to_string(),
            ));
        }
        let mut buf = vec![0_u8; chunk_size];
        reader.read_exact(&mut buf).await?;
        out.extend_from_slice(&buf);
        let mut crlf = [0_u8; 2];
        reader.read_exact(&mut crlf).await?;
    }
    Ok(out)
}
