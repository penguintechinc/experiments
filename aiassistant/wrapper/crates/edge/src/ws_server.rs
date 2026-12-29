//! Pure-Tokio TLS + RFC 6455 WebSocket (`wss://127.0.0.1:3848/v1/ws`) and
//! authenticated HTTPS/1.1 JSON server (`EdgeEngine`) with mandatory JWT verification,
//! CSWSH `Origin` rejection, per-route OIDC scope enforcement, and user/tenant scoping.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::config::{AuthMode, WrapperConfig};
use aa_protocol::enums::{DomainCode, HarnessKind, LessonKindCode, RecordStatus};
use aa_protocol::proto::{
    EvaluateDocumentResponse, HandoffRecord, MemoryRecord, PaneActivity, RunDistillationRequest,
};
use futures_util::{SinkExt, StreamExt};
use metrics::counter;
use serde::Serialize;
use time::OffsetDateTime;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::Utf8Bytes;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use uuid::Uuid;

use crate::auth::{
    EdgeIdentity, EdgeJwtAuthenticator, SCOPE_ASSISTANT_READ, SCOPE_ASSISTANT_WRITE,
    SCOPE_RULES_ADMIN,
};
use crate::cache::EdgeCache;
use crate::client::ServerGrpcClient;
use crate::digest::SessionDigestTracker;
use crate::dto::{
    CreateHandoffHttpRequest, CreateHandoffHttpResponse, DiagnosticJson, DocWatchHitJson,
    EdgeHealthResponse, EdgeWsRequest, EdgeWsResponse, EvaluateDocumentHttpRequest,
    EvaluateDocumentHttpResponse, HandoffJson, HookHttpRequest, HookHttpResponse,
    Mem0CompatHttpRequest, Mem0CompatHttpResponse, MemoryJson, MintEdgeTokenRequest,
    ModesUpdateRequest, ModesUpdateResponse, PeerActivityJson, RequestContextJson, RuleJson,
    SkillPackageJson, TaskJson, UniversalActionHttpRequest, UniversalActionHttpResponse,
    format_state_anchor, now_unix_ms, parse_domain_code, parse_scope_code, truncate_chars,
};
use crate::error::EdgeError;
use crate::matcher::{EvaluationContext, detect_file_collisions};
use crate::spool::{OfflineSpool, SpoolPayload};

const MAX_EDGE_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_HTTP_HEAD_BYTES: usize = 8 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Core request processor backing the authenticated `aia edge` TLS/WSS listener.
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

    fn grpc_for_caller(
        &self,
        identity: &EdgeIdentity,
        caller_token: Option<&str>,
    ) -> ServerGrpcClient {
        if identity.auth_mode == AuthMode::Oidc
            && let Some(token) = caller_token.map(str::trim).filter(|s| !s.is_empty())
        {
            return self.grpc.with_bearer_token(Some(token.to_string()));
        }
        self.grpc.clone()
    }

    /// Handles `GET /v1/health` (WS route `"health"`).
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

    /// Handles `GET /v1/modes` and `POST /v1/modes` (WS routes `"modes.get"` / `"modes.update"`).
    pub async fn update_modes(
        &self,
        req: ModesUpdateRequest,
        identity: &EdgeIdentity,
        caller_token: Option<&str>,
    ) -> Result<ModesUpdateResponse, EdgeError> {
        let (ea_enabled, tpm_enabled) = self.cache.set_modes(req.ea_enabled, req.tpm_enabled).await;
        if req.ea_enabled.is_none() && req.tpm_enabled.is_none() {
            return Ok(ModesUpdateResponse {
                ok: true,
                ea_enabled,
                tpm_enabled,
                queued_offline: false,
            });
        }

        let mut action = UniversalActionHttpRequest {
            resource: "status".to_string(),
            verb: "update".to_string(),
            ..Default::default()
        };
        enforce_context_identity(&mut action.context, identity)?;
        action
            .attributes
            .insert("ea_enabled".to_string(), ea_enabled.to_string());
        action
            .attributes
            .insert("tpm_enabled".to_string(), tpm_enabled.to_string());

        let grpc = self.grpc_for_caller(identity, caller_token);
        let mut queued_offline = false;
        match grpc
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

        Ok(ModesUpdateResponse {
            ok: true,
            ea_enabled,
            tpm_enabled,
            queued_offline,
        })
    }

    /// Handles `POST /v1/hook` (WS route `"hook"`): enforces caller tenant/user identity,
    /// clears compaction digests when needed, forwards to `aa-server` or serves L1 cache +
    /// spools mutating hooks offline, and applies `SessionDigestTracker` delta filtering.
    pub async fn handle_hook(
        &self,
        mut req: HookHttpRequest,
        identity: &EdgeIdentity,
        caller_token: Option<&str>,
    ) -> Result<HookHttpResponse, EdgeError> {
        identity.verify_tenant_match(req.tenant_id.as_deref())?;
        req.tenant_id = Some(identity.tenant_public_id.to_string());
        req.user_id = Some(identity.subject.clone());
        enforce_context_identity(&mut req.context, identity)?;
        counter!("aa_edge_hooks_total").increment(1);
        let harness = req.resolved_harness_label();
        let proto_req = req.clone().into_proto(self.default_harness);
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
                tenant_id: identity.tenant_public_id.to_string(),
                team_id: String::new(),
                workspace_id: proto_req
                    .context
                    .as_ref()
                    .map(|c| {
                        if !c.workspace_id.trim().is_empty() {
                            c.workspace_id.clone()
                        } else {
                            c.workspace_root.trim().to_string()
                        }
                    })
                    .unwrap_or_default(),
                session_id: session_id.clone(),
                pane_id: if pane_id.is_empty() {
                    format!("{harness}:{session_id}")
                } else {
                    pane_id.clone()
                },
                user_id: identity.subject.clone(),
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

        let grpc = self.grpc_for_caller(identity, caller_token);
        let mut response = match grpc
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
                    && let Err(spool_err) = self.spool.enqueue(SpoolPayload::Hook(req)).await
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

        Ok(response)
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

    /// Handles `POST /v1/action` (WS route `"action"`), enforcing tenant/user context
    /// and dispatching to `aa-server` or serving L1 cache / spooling write actions offline.
    pub async fn handle_action(
        &self,
        mut req: UniversalActionHttpRequest,
        identity: &EdgeIdentity,
        caller_token: Option<&str>,
    ) -> Result<UniversalActionHttpResponse, EdgeError> {
        enforce_context_identity(&mut req.context, identity)?;
        counter!("aa_edge_actions_total").increment(1);
        let resource = req.resource.trim().to_ascii_lowercase();
        let verb = req.verb.trim().to_ascii_lowercase();
        let grpc = self.grpc_for_caller(identity, caller_token);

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
            return Ok(
                match grpc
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
                },
            );
        }

        let proto_req = req.clone().into_proto(self.default_harness);
        match grpc
            .universal_action(
                proto_req,
                Some(self.sync_timeout.max(Duration::from_secs(5))),
            )
            .await
        {
            Ok(resp) => {
                self.cache.set_server_connected(true);
                Ok(resp.into())
            }
            Err(err) if err.is_unavailable() => {
                self.cache.set_server_connected(false);
                Ok(self
                    .handle_action_offline(&resource, &verb, req, identity)
                    .await)
            }
            Err(err) => Ok(UniversalActionHttpResponse {
                ok: false,
                summary: err.to_string(),
                degraded: false,
                ..Default::default()
            }),
        }
    }

    async fn handle_action_offline(
        &self,
        resource: &str,
        verb: &str,
        req: UniversalActionHttpRequest,
        identity: &EdgeIdentity,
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
                tenant_id: identity.tenant_public_id.to_string(),
                team_id: String::new(),
                workspace_id: String::new(),
                user_id: identity.subject.clone(),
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

    /// Handles `POST /v1/handoffs` (WS route `"handoffs"`).
    pub async fn create_handoff(
        &self,
        mut req: CreateHandoffHttpRequest,
        identity: &EdgeIdentity,
        caller_token: Option<&str>,
    ) -> Result<CreateHandoffHttpResponse, EdgeError> {
        enforce_context_identity(&mut req.context, identity)?;
        let proto_req = req.clone().into_proto(self.default_harness);
        let grpc = self.grpc_for_caller(identity, caller_token);
        match grpc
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

    /// Handles `POST /v1/evaluate` (WS route `"evaluate"`) via the sub-3ms L1
    /// `LocalRuleMatcher` + contextual hover enrichment.
    pub async fn evaluate_document(
        &self,
        mut req: EvaluateDocumentHttpRequest,
        identity: &EdgeIdentity,
        caller_token: Option<&str>,
    ) -> Result<EvaluateDocumentHttpResponse, EdgeError> {
        enforce_context_identity(&mut req.context, identity)?;
        let snap = self.cache.snapshot().await;
        let current_pane = req.context.as_ref().map(|c| c.pane_id.as_str());
        let current_session = req.context.as_ref().map(|c| c.session_id.as_str());
        let (_, tpm_enabled) = self.cache.modes();

        if !tpm_enabled {
            return Ok(EvaluateDocumentHttpResponse {
                file_path: req.file_path,
                ..Default::default()
            });
        }

        let grpc = self.grpc_for_caller(identity, caller_token);
        if snap.matcher.rule_count() == 0
            && snap.matcher.doc_watch_count() == 0
            && self.cache.is_server_connected()
            && let Ok(resp) = grpc
                .evaluate_document(
                    req.clone().into_proto(self.default_harness),
                    Some(self.sync_timeout),
                )
                .await
        {
            return Ok(resp.into());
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

        Ok(EvaluateDocumentResponse {
            file_path: outcome.file_path,
            diagnostics: outcome.diagnostics,
            hover: outcome.hover,
            code_actions: outcome.code_actions,
            matched_rules: outcome.matched_rules,
            doc_watch_hits: outcome.doc_watch_hits,
            has_blocking_diagnostics: outcome.has_blocking_diagnostics,
            evaluation_ms: outcome.evaluation_ms,
        }
        .into())
    }

    /// Handles `POST /v1/mem0` (WS route `"mem0"`), overwriting `user_id` and `context`
    /// from the verified JWT so callers cannot spoof another user or tenant.
    pub async fn handle_mem0(
        &self,
        mut req: Mem0CompatHttpRequest,
        identity: &EdgeIdentity,
        caller_token: Option<&str>,
    ) -> Result<Mem0CompatHttpResponse, EdgeError> {
        enforce_context_identity(&mut req.context, identity)?;
        // Never trust caller-supplied user_id; bind strictly to verified JWT `sub`.
        req.user_id = Some(identity.subject.clone());

        let op = req.operation.trim().to_ascii_lowercase();
        let proto_req = req.clone().into_proto(self.default_harness);
        let grpc = self.grpc_for_caller(identity, caller_token);
        match grpc
            .mem0_compat(
                proto_req,
                Some(self.sync_timeout.max(Duration::from_secs(5))),
            )
            .await
        {
            Ok(resp) => {
                self.cache.set_server_connected(true);
                Ok(resp.into())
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
                    return Ok(Mem0CompatHttpResponse {
                        ok: true,
                        message: format!(
                            "Returned {} cached memory record(s) (offline L1 cache)",
                            memories.len()
                        ),
                        memory: None,
                        memories,
                        degraded: true,
                    });
                }

                if op == "add"
                    && let Some(ref content) = req.content
                {
                    let mem = MemoryRecord {
                        id: Uuid::new_v4().to_string(),
                        tenant_id: identity.tenant_public_id.to_string(),
                        team_id: String::new(),
                        workspace_id: String::new(),
                        user_id: identity.subject.clone(),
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
                            return Ok(Mem0CompatHttpResponse {
                                ok: true,
                                message: "Queued offline in aa-edge spool".to_string(),
                                memory: Some(MemoryJson::from(&mem)),
                                memories: Vec::new(),
                                degraded: true,
                            });
                        }
                        Err(spool_err) => {
                            return Ok(Mem0CompatHttpResponse {
                                ok: false,
                                message: format!("Offline spool error: {spool_err}"),
                                memory: None,
                                memories: Vec::new(),
                                degraded: true,
                            });
                        }
                    }
                }

                match self.spool.enqueue(SpoolPayload::Mem0Compat(req)).await {
                    Ok(_) => Ok(Mem0CompatHttpResponse {
                        ok: true,
                        message: format!("Queued mem0 `{op}` offline in aa-edge spool"),
                        memory: None,
                        memories: Vec::new(),
                        degraded: true,
                    }),
                    Err(spool_err) => Ok(Mem0CompatHttpResponse {
                        ok: false,
                        message: format!("Offline spool error: {spool_err}"),
                        memory: None,
                        memories: Vec::new(),
                        degraded: true,
                    }),
                }
            }
            Err(err) => Ok(Mem0CompatHttpResponse {
                ok: false,
                message: err.to_string(),
                memory: None,
                memories: Vec::new(),
                degraded: false,
            }),
        }
    }
}

/// Validates that any request-supplied `tenant_id` matches the verified JWT tenant
/// and overwrites `tenant_id` and `user_id` with the verified JWT claims.
pub fn enforce_context_identity(
    ctx: &mut Option<RequestContextJson>,
    identity: &EdgeIdentity,
) -> Result<(), EdgeError> {
    if let Some(existing) = ctx.as_ref() {
        identity.verify_tenant_match(Some(&existing.tenant_id))?;
    }
    let target = ctx.get_or_insert_with(RequestContextJson::default);
    target.tenant_id = identity.tenant_public_id.to_string();
    target.user_id = identity.subject.clone();
    Ok(())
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

fn is_read_only_hook_event(event_name: &str) -> bool {
    let lower = event_name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "sessionstart" | "userpromptsubmit" | "precompact" | "postcompact"
    )
}

/// Dispatches a single authenticated route from either WebSocket or HTTPS/1.1 fallback.
pub async fn dispatch_authenticated_route(
    engine: &EdgeEngine,
    authenticator: &EdgeJwtAuthenticator,
    identity: &EdgeIdentity,
    caller_token: Option<&str>,
    route: &str,
    payload: serde_json::Value,
) -> Result<serde_json::Value, (u16, String)> {
    let norm = route.trim();
    match norm {
        "health" => {
            identity
                .require_scope(SCOPE_ASSISTANT_READ)
                .map_err(edge_err_to_status)?;
            serde_json::to_value(engine.health()).map_err(internal_serde_err)
        }
        "modes.get" => {
            identity
                .require_scope(SCOPE_ASSISTANT_READ)
                .map_err(edge_err_to_status)?;
            let resp = engine
                .update_modes(
                    ModesUpdateRequest {
                        ea_enabled: None,
                        tpm_enabled: None,
                    },
                    identity,
                    caller_token,
                )
                .await
                .map_err(edge_err_to_status)?;
            serde_json::to_value(resp).map_err(internal_serde_err)
        }
        "modes.update" => {
            identity
                .require_scope(SCOPE_ASSISTANT_WRITE)
                .map_err(edge_err_to_status)?;
            let req: ModesUpdateRequest = parse_payload(payload)?;
            let resp = engine
                .update_modes(req, identity, caller_token)
                .await
                .map_err(edge_err_to_status)?;
            serde_json::to_value(resp).map_err(internal_serde_err)
        }
        "hook" => {
            let req: HookHttpRequest = parse_payload(payload)?;
            let required = if is_read_only_hook_event(&req.hook_event) {
                SCOPE_ASSISTANT_READ
            } else {
                SCOPE_ASSISTANT_WRITE
            };
            identity
                .require_scope(required)
                .map_err(edge_err_to_status)?;
            let resp = engine
                .handle_hook(req, identity, caller_token)
                .await
                .map_err(edge_err_to_status)?;
            serde_json::to_value(resp).map_err(internal_serde_err)
        }
        "action" => {
            let req: UniversalActionHttpRequest = parse_payload(payload)?;
            let resource = req.resource.trim().to_ascii_lowercase();
            let verb = req.verb.trim().to_ascii_lowercase();
            let is_dm_resource = matches!(
                resource.as_str(),
                "dm" | "dms" | "direct_message" | "direct_messages"
            );
            let is_read = matches!(
                verb.as_str(),
                "search" | "recall" | "list" | "get" | "status" | "topics" | "posts" | "inbox"
            ) || (verb == "read" && !is_dm_resource);
            let is_operator_forum_write = !is_read
                && matches!(resource.as_str(), "forum" | "forums")
                && (req
                    .attributes
                    .get("author_kind")
                    .is_some_and(|v| v.eq_ignore_ascii_case("operator"))
                    || req.attributes.get("post_kind").is_some_and(|v| {
                        v.eq_ignore_ascii_case("operator_directive")
                            || v.eq_ignore_ascii_case("directive")
                    }));
            let required = if is_read {
                SCOPE_ASSISTANT_READ
            } else if resource == "rule" || resource == "rules" || is_operator_forum_write {
                SCOPE_RULES_ADMIN
            } else {
                SCOPE_ASSISTANT_WRITE
            };
            identity
                .require_scope(required)
                .map_err(edge_err_to_status)?;
            let resp = engine
                .handle_action(req, identity, caller_token)
                .await
                .map_err(edge_err_to_status)?;
            serde_json::to_value(resp).map_err(internal_serde_err)
        }
        "handoffs" => {
            identity
                .require_scope(SCOPE_ASSISTANT_WRITE)
                .map_err(edge_err_to_status)?;
            let req: CreateHandoffHttpRequest = parse_payload(payload)?;
            let resp = engine
                .create_handoff(req, identity, caller_token)
                .await
                .map_err(edge_err_to_status)?;
            serde_json::to_value(resp).map_err(internal_serde_err)
        }
        "evaluate" => {
            identity
                .require_scope(SCOPE_ASSISTANT_READ)
                .map_err(edge_err_to_status)?;
            let req: EvaluateDocumentHttpRequest = parse_payload(payload)?;
            let resp = engine
                .evaluate_document(req, identity, caller_token)
                .await
                .map_err(edge_err_to_status)?;
            serde_json::to_value(resp).map_err(internal_serde_err)
        }
        "mem0" => {
            let req: Mem0CompatHttpRequest = parse_payload(payload)?;
            let op = req.operation.trim().to_ascii_lowercase();
            let required = if matches!(op.as_str(), "search" | "get_all") {
                SCOPE_ASSISTANT_READ
            } else {
                SCOPE_ASSISTANT_WRITE
            };
            identity
                .require_scope(required)
                .map_err(edge_err_to_status)?;
            let resp = engine
                .handle_mem0(req, identity, caller_token)
                .await
                .map_err(edge_err_to_status)?;
            serde_json::to_value(resp).map_err(internal_serde_err)
        }
        "auth.mint" => {
            identity
                .require_scope(SCOPE_RULES_ADMIN)
                .map_err(edge_err_to_status)?;
            let req: MintEdgeTokenRequest = parse_payload(payload)?;
            let resp = authenticator
                .mint_attenuated_token(identity, &req)
                .map_err(edge_err_to_status)?;
            serde_json::to_value(resp).map_err(internal_serde_err)
        }
        other => Err((404, format!("unknown edge route: {other}"))),
    }
}

fn parse_payload<T: serde::de::DeserializeOwned>(
    value: serde_json::Value,
) -> Result<T, (u16, String)> {
    let normalized = if value.is_null() {
        serde_json::json!({})
    } else {
        value
    };
    serde_json::from_value(normalized).map_err(|err| (400, err.to_string()))
}

fn edge_err_to_status(err: EdgeError) -> (u16, String) {
    let status = match &err {
        EdgeError::Unauthorized(_) => 401,
        EdgeError::Forbidden(_) => 403,
        EdgeError::InvalidRequest(_) | EdgeError::Json(_) | EdgeError::HttpProtocol(_) => 400,
        EdgeError::ServerUnavailable(_) | EdgeError::Grpc { .. } => 502,
        _ => 500,
    };
    (status, err.to_string())
}

fn internal_serde_err(err: serde_json::Error) -> (u16, String) {
    (500, err.to_string())
}

/// Binds `bind_addr`, starts the TLS + WebSocket + authenticated HTTPS accept loop in a
/// background task, and returns the resolved [`SocketAddr`] and task handle.
pub async fn spawn_edge_wss(
    bind_addr: SocketAddr,
    tls_acceptor: TlsAcceptor,
    authenticator: Arc<EdgeJwtAuthenticator>,
    engine: Arc<EdgeEngine>,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<(SocketAddr, tokio::task::JoinHandle<Result<(), EdgeError>>), EdgeError> {
    let listener = bind_edge_listener(bind_addr).await?;
    let local_addr = listener.local_addr()?;
    tracing::info!(addr = %local_addr, "aa-edge HTTPS WebSocket listener ready");
    let handle = tokio::spawn(async move {
        run_accept_loop(listener, tls_acceptor, authenticator, engine, shutdown_rx).await
    });
    Ok((local_addr, handle))
}

/// Binds `bind_addr` and serves the TLS + WebSocket (`wss://.../v1/ws`) and authenticated
/// HTTPS/1.1 JSON listener until `shutdown_rx` signals `true`.
pub async fn serve_edge_wss(
    bind_addr: SocketAddr,
    tls_acceptor: TlsAcceptor,
    authenticator: Arc<EdgeJwtAuthenticator>,
    engine: Arc<EdgeEngine>,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<(), EdgeError> {
    let listener = bind_edge_listener(bind_addr).await?;
    serve_edge_wss_on_listener(listener, tls_acceptor, authenticator, engine, shutdown_rx).await
}

/// Serves an already-bound TLS + WebSocket listener until `shutdown_rx` signals `true`.
pub async fn serve_edge_wss_on_listener(
    listener: TcpListener,
    tls_acceptor: TlsAcceptor,
    authenticator: Arc<EdgeJwtAuthenticator>,
    engine: Arc<EdgeEngine>,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<(), EdgeError> {
    let local_addr = listener.local_addr()?;
    tracing::info!(addr = %local_addr, "aa-edge HTTPS WebSocket listener ready");
    run_accept_loop(listener, tls_acceptor, authenticator, engine, shutdown_rx).await
}

/// Binds a TCP listener for `aia edge`, mapping `AddrInUse` to [`EdgeError::BindInUse`].
pub async fn bind_edge_listener(bind_addr: SocketAddr) -> Result<TcpListener, EdgeError> {
    match TcpListener::bind(bind_addr).await {
        Ok(listener) => Ok(listener),
        Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
            Err(EdgeError::BindInUse(bind_addr.to_string()))
        }
        Err(err) => Err(err.into()),
    }
}

async fn run_accept_loop(
    listener: TcpListener,
    tls_acceptor: TlsAcceptor,
    authenticator: Arc<EdgeJwtAuthenticator>,
    engine: Arc<EdgeEngine>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), EdgeError> {
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((tcp_stream, remote_addr)) => {
                        let acceptor = tls_acceptor.clone();
                        let auth = Arc::clone(&authenticator);
                        let eng = Arc::clone(&engine);
                        tokio::spawn(async move {
                            if let Err(err) = handle_tls_connection(tcp_stream, acceptor, auth, eng).await {
                                tracing::debug!(remote = %remote_addr, error = %err, "edge WSS/HTTPS connection ended");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "edge TCP accept error");
                    }
                }
            }
        }
    }
    Ok(())
}

struct ParsedHttpHead {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
}

impl ParsedHttpHead {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

async fn read_http_head<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<Option<ParsedHttpHead>, EdgeError> {
    let mut raw = Vec::with_capacity(512);
    let mut byte = [0_u8; 1];
    loop {
        let n = tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.read(&mut byte))
            .await
            .map_err(|_| {
                EdgeError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out reading edge HTTP request headers",
                ))
            })??;
        if n == 0 {
            if raw.is_empty() {
                return Ok(None);
            }
            return Err(EdgeError::HttpProtocol(
                "unexpected EOF reading HTTP request headers".to_string(),
            ));
        }
        raw.push(byte[0]);
        if raw.len() > MAX_HTTP_HEAD_BYTES {
            return Err(EdgeError::HttpProtocol(
                "HTTP request headers exceed 8 KiB limit".to_string(),
            ));
        }
        if raw.ends_with(b"\r\n\r\n") || raw.ends_with(b"\n\n") {
            break;
        }
    }

    let head_str = std::str::from_utf8(&raw)
        .map_err(|_| EdgeError::HttpProtocol("HTTP headers contain non-UTF-8 bytes".to_string()))?;
    let mut lines = head_str.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let raw_target = parts.next().unwrap_or("");
    let path = raw_target
        .split('?')
        .next()
        .unwrap_or(raw_target)
        .to_string();

    let mut headers = Vec::new();
    for line in lines {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }

    Ok(Some(ParsedHttpHead {
        method,
        path,
        headers,
    }))
}

async fn handle_tls_connection(
    tcp_stream: TcpStream,
    tls_acceptor: TlsAcceptor,
    authenticator: Arc<EdgeJwtAuthenticator>,
    engine: Arc<EdgeEngine>,
) -> Result<(), EdgeError> {
    let mut tls_stream: TlsStream<TcpStream> =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, tls_acceptor.accept(tcp_stream))
            .await
            .map_err(|_| EdgeError::Tls("TLS handshake timed out".to_string()))?
            .map_err(|err| EdgeError::Tls(format!("TLS handshake failed: {err}")))?;

    let Some(head) = read_http_head(&mut tls_stream).await? else {
        return Ok(());
    };

    if head.method.is_empty() || head.path.is_empty() {
        write_json_response(
            &mut tls_stream,
            400,
            "Bad Request",
            &serde_json::json!({"error": "malformed HTTP request line"}),
        )
        .await?;
        return Ok(());
    }

    // Reject browser-based Cross-Site WebSocket Hijacking (CSWSH) and CORS preflight attempts.
    if head.header("origin").is_some() {
        write_json_response(
            &mut tls_stream,
            403,
            "Forbidden",
            &serde_json::json!({"error": "cross-origin requests are forbidden"}),
        )
        .await?;
        return Ok(());
    }

    // Mandatory Bearer JWT authentication before WebSocket upgrade or any HTTPS route.
    let Some(auth_header) = head.header("authorization") else {
        write_json_response(
            &mut tls_stream,
            401,
            "Unauthorized",
            &serde_json::json!({"error": "missing Authorization Bearer token"}),
        )
        .await?;
        return Ok(());
    };
    let Some(token) = auth_header
        .strip_prefix("Bearer ")
        .or_else(|| auth_header.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        write_json_response(
            &mut tls_stream,
            401,
            "Unauthorized",
            &serde_json::json!({"error": "Authorization header must use Bearer <jwt>"}),
        )
        .await?;
        return Ok(());
    };

    let identity = match authenticator.authenticate_token(token).await {
        Ok(id) => id,
        Err(err) => {
            let (status, msg) = edge_err_to_status(err);
            let reason = if status == 403 {
                "Forbidden"
            } else {
                "Unauthorized"
            };
            write_json_response(
                &mut tls_stream,
                status,
                reason,
                &serde_json::json!({"error": msg}),
            )
            .await?;
            return Ok(());
        }
    };

    let is_ws_upgrade = head.method == "GET"
        && head.path == "/v1/ws"
        && head
            .header("upgrade")
            .is_some_and(|v| v.to_ascii_lowercase().contains("websocket"));

    if is_ws_upgrade {
        if let Err(err) = identity.require_scope(SCOPE_ASSISTANT_READ) {
            let (status, msg) = edge_err_to_status(err);
            write_json_response(
                &mut tls_stream,
                status,
                "Forbidden",
                &serde_json::json!({"error": msg}),
            )
            .await?;
            return Ok(());
        }
        let Some(ws_key) = head.header("sec-websocket-key").filter(|k| !k.is_empty()) else {
            write_json_response(
                &mut tls_stream,
                400,
                "Bad Request",
                &serde_json::json!({"error": "missing Sec-WebSocket-Key header"}),
            )
            .await?;
            return Ok(());
        };

        let accept_key = derive_accept_key(ws_key.as_bytes());
        let upgrade_resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept_key}\r\n\r\n"
        );
        tls_stream.write_all(upgrade_resp.as_bytes()).await?;
        tls_stream.flush().await?;

        let ws_cfg = WebSocketConfig::default()
            .max_message_size(Some(MAX_EDGE_HTTP_BODY_BYTES))
            .max_frame_size(Some(MAX_EDGE_HTTP_BODY_BYTES));
        let mut ws_stream =
            WebSocketStream::from_raw_socket(tls_stream, Role::Server, Some(ws_cfg)).await;
        serve_ws_frames(&mut ws_stream, &engine, &authenticator, &identity, token).await;
        return Ok(());
    }

    // Authenticated HTTPS/1.1 fallback routes (same JWT + scope + tenant validation).
    let content_length: usize = match head.header("content-length") {
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| EdgeError::HttpProtocol(format!("invalid Content-Length: {raw:?}")))?,
        None => 0,
    };
    let is_chunked = head
        .header("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let expect_continue = head
        .header("expect")
        .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"));

    if expect_continue {
        tls_stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .await?;
        tls_stream.flush().await?;
    }

    if !is_chunked && content_length > MAX_EDGE_HTTP_BODY_BYTES {
        write_json_response(
            &mut tls_stream,
            413,
            "Payload Too Large",
            &serde_json::json!({"error": "request body exceeds 8 MiB limit"}),
        )
        .await?;
        return Ok(());
    }

    let body = if is_chunked {
        let mut reader = BufReader::new(&mut tls_stream);
        read_chunked_request_body(&mut reader).await?
    } else if content_length > 0 {
        let mut buf = vec![0_u8; content_length];
        tls_stream.read_exact(&mut buf).await?;
        buf
    } else {
        Vec::new()
    };

    let route = match (head.method.as_str(), head.path.as_str()) {
        ("GET", "/v1/health") => Some("health"),
        ("GET", "/v1/modes") => Some("modes.get"),
        ("POST", "/v1/modes") => Some("modes.update"),
        ("POST", "/v1/hook") => Some("hook"),
        ("POST", "/v1/action") => Some("action"),
        ("POST", "/v1/handoffs") => Some("handoffs"),
        ("POST", "/v1/evaluate") => Some("evaluate"),
        ("POST", "/v1/mem0") => Some("mem0"),
        ("POST", "/v1/auth/mint") => Some("auth.mint"),
        _ => None,
    };

    let Some(route_name) = route else {
        write_json_response(
            &mut tls_stream,
            404,
            "Not Found",
            &serde_json::json!({"error": format!("unknown route: {} {}", head.method, head.path)}),
        )
        .await?;
        return Ok(());
    };

    let payload = match parse_json_value(&body) {
        Ok(val) => val,
        Err(err) => {
            write_json_response(
                &mut tls_stream,
                400,
                "Bad Request",
                &serde_json::json!({"error": err.to_string()}),
            )
            .await?;
            return Ok(());
        }
    };

    match dispatch_authenticated_route(
        &engine,
        &authenticator,
        &identity,
        Some(token),
        route_name,
        payload,
    )
    .await
    {
        Ok(data) => {
            write_json_response(&mut tls_stream, 200, "OK", &data).await?;
        }
        Err((status, msg)) => {
            write_json_response(
                &mut tls_stream,
                status,
                http_reason(status),
                &serde_json::json!({"error": msg}),
            )
            .await?;
        }
    }

    Ok(())
}

async fn serve_ws_frames(
    ws: &mut WebSocketStream<TlsStream<TcpStream>>,
    engine: &EdgeEngine,
    authenticator: &EdgeJwtAuthenticator,
    identity: &EdgeIdentity,
    caller_token: &str,
) {
    while let Some(frame_res) = ws.next().await {
        let now = OffsetDateTime::now_utc().unix_timestamp();
        if identity.is_expired(now) {
            let _ = ws
                .send(Message::Close(Some(CloseFrame {
                    code: CloseCode::Library(4401),
                    reason: Utf8Bytes::from_static("token expired"),
                })))
                .await;
            break;
        }

        let msg = match frame_res {
            Ok(m) => m,
            Err(err) => {
                tracing::debug!(error = %err, "edge WebSocket read failed");
                break;
            }
        };

        match msg {
            Message::Ping(payload) => {
                if ws.send(Message::Pong(payload)).await.is_err() {
                    break;
                }
            }
            Message::Pong(_) => {}
            Message::Close(_) => {
                let _ = ws.send(Message::Close(None)).await;
                break;
            }
            Message::Text(text) => {
                let resp = match serde_json::from_str::<EdgeWsRequest>(text.as_str()) {
                    Ok(req) => {
                        match dispatch_authenticated_route(
                            engine,
                            authenticator,
                            identity,
                            Some(caller_token),
                            &req.route,
                            req.payload,
                        )
                        .await
                        {
                            Ok(data) => EdgeWsResponse {
                                id: req.id,
                                status: 200,
                                data: Some(data),
                                error: None,
                            },
                            Err((status, msg)) => EdgeWsResponse {
                                id: req.id,
                                status,
                                data: None,
                                error: Some(msg),
                            },
                        }
                    }
                    Err(err) => EdgeWsResponse {
                        id: String::new(),
                        status: 400,
                        data: None,
                        error: Some(format!("malformed WebSocket request JSON: {err}")),
                    },
                };

                let Ok(serialized) = serde_json::to_string(&resp) else {
                    break;
                };
                if ws.send(Message::text(serialized)).await.is_err() {
                    break;
                }
            }
            Message::Binary(_) | Message::Frame(_) => {
                let err_resp = EdgeWsResponse {
                    id: String::new(),
                    status: 400,
                    data: None,
                    error: Some(
                        "binary WebSocket frames are not supported; send UTF-8 JSON".to_string(),
                    ),
                };
                if let Ok(serialized) = serde_json::to_string(&err_resp) {
                    let _ = ws.send(Message::text(serialized)).await;
                }
            }
        }
    }
}

fn parse_json_value(bytes: &[u8]) -> Result<serde_json::Value, EdgeError> {
    if bytes.is_empty() {
        Ok(serde_json::json!({}))
    } else {
        Ok(serde_json::from_slice(bytes)?)
    }
}

fn http_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        502 => "Bad Gateway",
        _ => "Internal Server Error",
    }
}

async fn write_json_response<W: AsyncWrite + Unpin, T: Serialize>(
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
        if out.len().saturating_add(chunk_size) > MAX_EDGE_HTTP_BODY_BYTES {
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
