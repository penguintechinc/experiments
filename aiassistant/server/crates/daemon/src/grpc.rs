//! Tonic gRPC `AssistantService` implementation and multi-listener transport runners.

use std::collections::HashSet;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use aa_agent::{TurnReviewJob, parse_inline_directives};
use aa_auth::{AuthenticatedIdentity, extract_and_verify_context};
use aa_db::{
    CreateArchRuleInput, CreateBoardInput, CreateForumPostInput, CreateHandoffInput,
    CreateTaskInput, CreateTaskNoteInput, HybridRecallQuery, RecalledMemory,
    SendDirectMessageInput, TaskFilter, TaskRecord, UpdateTaskInput, UpsertPreferenceInput,
};
use aa_distiller::{
    DistillOptions, approve_and_write_skill, dismiss_candidate, promote_rule_proposal,
    run_distillation,
};
use aa_guardrails::validate_rule_pattern;
use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::enums::{
    AuthorKindCode, DomainCode, ForumPostKindCode, HarnessKind, NoteKindCode, PackageStatusCode,
    PriorityCode, ScopeCode, SeverityCode, TaskStatusCode,
};
use aa_protocol::proto::{
    self, AssistantEvent, CreateHandoffRequest, CreateHandoffResponse, EvaluateDocumentRequest,
    EvaluateDocumentResponse, GetEdgeSnapshotRequest, GetEdgeSnapshotResponse, HandleHookRequest,
    HandleHookResponse, ImportMemoriesRequest, ImportMemoriesResponse, Mem0CompatRequest,
    Mem0CompatResponse, RunDistillationRequest, RunDistillationResponse, SubscribeEventsRequest,
    UniversalActionRequest, UniversalActionResponse, assistant_event,
    assistant_service_server::AssistantService, assistant_service_server::AssistantServiceServer,
};
use aa_protocol::validate_api_version;
use metrics::{counter, histogram};
use serde_json::json;
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::mpsc;
use tokio_stream::Stream;
#[cfg(unix)]
use tokio_stream::wrappers::UnixListenerStream;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{Request, Response, Status};
use tonic_health::server::health_reporter;
use tower::ServiceBuilder;
use tracing::{debug, info};
use uuid::Uuid;

use crate::dto::{distillation_report_to_proto, note_to_proto, parse_priority, parse_task_status};
use crate::error::DaemonError;
use crate::events::EventOrigin;
use crate::panes::{
    RecordPaneActivityInput, RecordSubagentEventInput, SubagentStatus,
    format_subagent_reports_block,
};
use crate::state::{AppState, EvaluateDocParams};
use crate::tls::{build_tls_acceptor, spawn_tls_incoming};

const MAX_INJECTED_CHARS_PER_TOKEN: usize = 4;

/// Concrete implementation of `assistant.v1.AssistantService`.
#[derive(Clone)]
pub struct GrpcAssistantService {
    state: Arc<AppState>,
}

impl GrpcAssistantService {
    /// Creates a new gRPC service backed by shared [`AppState`].
    pub fn new(state: Arc<AppState>) -> Self {
        Self { state }
    }

    fn verify_request<T>(
        &self,
        request: &Request<T>,
        api_version: &str,
        ctx: Option<&proto::RequestContext>,
    ) -> Result<AuthenticatedIdentity, Status> {
        validate_api_version(api_version)?;
        let identity = extract_and_verify_context(request, ctx)?;
        Ok(identity.clone())
    }
}

fn require_read(identity: &AuthenticatedIdentity) -> Result<(), Status> {
    if identity.can_read() {
        Ok(())
    } else {
        Err(Status::permission_denied(
            "caller lacks required assistant:read scope",
        ))
    }
}

fn require_write(identity: &AuthenticatedIdentity) -> Result<(), Status> {
    if identity.can_write() {
        Ok(())
    } else {
        Err(Status::permission_denied(
            "caller lacks required assistant:write scope",
        ))
    }
}

fn require_rules_admin(identity: &AuthenticatedIdentity) -> Result<(), Status> {
    if identity.can_admin_rules() {
        Ok(())
    } else {
        Err(Status::permission_denied(
            "caller lacks required assistant:rules:admin scope",
        ))
    }
}

#[tonic::async_trait]
impl AssistantService for GrpcAssistantService {
    async fn handle_hook(
        &self,
        request: Request<HandleHookRequest>,
    ) -> Result<Response<HandleHookResponse>, Status> {
        let start = Instant::now();
        let identity = {
            let inner = request.get_ref();
            self.verify_request(&request, &inner.api_version, inner.context.as_ref())?
        };
        require_write(&identity)?;

        let req = request.into_inner();
        let ctx = req.context.clone().unwrap_or_default();
        let tenant_hint = (!ctx.tenant_id.trim().is_empty()).then_some(ctx.tenant_id.as_str());
        let team_hint = (!ctx.team_id.trim().is_empty()).then_some(ctx.team_id.as_str());
        let db = self
            .state
            .scoped_db(&identity, tenant_hint)
            .await
            .map_err(Status::from)?;

        let modes = self.state.modes();
        let harness = HarnessKind::try_from(ctx.harness_kind).unwrap_or(HarnessKind::GenericMcp);
        let hook_lower = req.hook_event.trim().to_ascii_lowercase();
        let turn_id = req
            .metadata
            .iter()
            .find(|kv| kv.key == "turn_id")
            .map(|kv| kv.value.as_str())
            .unwrap_or("");
        if hook_lower != "stop" {
            self.state.stop_nag_tracker().record_turn(
                &identity.tenant_public_id.to_string(),
                &ctx.session_id,
                turn_id,
            );
        }

        let (board, active_task, dirty_watches) = if modes.tpm {
            self.state
                .apply_auto_kanban_for_hook(
                    &db,
                    &identity.tenant_public_id.to_string(),
                    team_hint.unwrap_or("default"),
                    &ctx,
                    &req,
                )
                .await
                .map_err(Status::from)?
        } else {
            let ws_hint =
                (!ctx.workspace_root.trim().is_empty()).then_some(ctx.workspace_root.trim());
            let watches = db
                .list_doc_watches(ws_hint)
                .await
                .map_err(DaemonError::from)?;
            (None, None, watches)
        };

        let canonical_ws = if let Some(ref b) = board
            && !b.workspace_path.trim().is_empty()
        {
            b.workspace_path.clone()
        } else if !ctx.workspace_root.trim().is_empty() {
            let gi = crate::git::discover_git_info(&ctx.workspace_root).await;
            if !gi.workspace_root.trim().is_empty() {
                gi.workspace_root
            } else {
                ctx.workspace_root.trim().to_string()
            }
        } else {
            String::new()
        };
        let canonical_ws_opt = (!canonical_ws.is_empty()).then_some(canonical_ws.as_str());

        if modes.dev {
            self.state
                .maybe_scan_code_graph_for_hook(
                    &db,
                    &identity.tenant_public_id.to_string(),
                    if canonical_ws.is_empty() {
                        &ctx.workspace_root
                    } else {
                        &canonical_ws
                    },
                    &hook_lower,
                    &req.changed_paths,
                    &req.command_line,
                )
                .await;
        }

        let repo_board_id = if let Some(ref b) = board {
            Some(b.public_id)
        } else if let Some(ws) = canonical_ws_opt {
            db.list_boards()
                .await
                .map_err(DaemonError::from)?
                .into_iter()
                .find(|b| b.workspace_path == ws)
                .map(|b| b.public_id)
        } else {
            None
        };
        let open_tasks = if repo_board_id.is_some() || canonical_ws_opt.is_none() {
            db.list_tasks(TaskFilter {
                board_public_id: repo_board_id,
                status_code: Some(TaskStatusCode::InProgress),
                ..Default::default()
            })
            .await
            .map_err(DaemonError::from)?
        } else {
            Vec::new()
        };

        let mut pane_paths = req.changed_paths.clone();
        if !req.active_file_path.trim().is_empty() && !pane_paths.contains(&req.active_file_path) {
            pane_paths.push(req.active_file_path.clone());
        }
        let radar = self.state.pane_tracker().record_and_inspect(
            RecordPaneActivityInput {
                tenant_id: identity.tenant_public_id.to_string(),
                team_id: team_hint.unwrap_or("default").to_string(),
                workspace_id: canonical_ws.clone(),
                pane_id: ctx.pane_id.clone(),
                session_id: ctx.session_id.clone(),
                harness,
                activity_kind: hook_lower.clone(),
                summary: summarize_activity(&req),
                active_file_path: (!req.active_file_path.trim().is_empty())
                    .then(|| req.active_file_path.clone()),
                tool_name: (!req.tool_name.trim().is_empty()).then(|| req.tool_name.clone()),
                git_branch: (!req.git_branch.trim().is_empty()).then(|| req.git_branch.clone()),
                touched_paths: pane_paths.clone(),
            },
            &open_tasks,
        );

        let peer_proto: Vec<proto::PaneActivity> = if modes.tpm {
            radar
                .peer_activities
                .iter()
                .map(|p| p.to_proto(&canonical_ws))
                .collect()
        } else {
            Vec::new()
        };

        if !ctx.pane_id.trim().is_empty() {
            let own_snap = self
                .state
                .pane_tracker()
                .list_active(&identity.tenant_public_id.to_string(), team_hint)
                .into_iter()
                .find(|p| p.pane_id == ctx.pane_id);
            let proto_act = own_snap.map(|s| s.to_proto(&canonical_ws));
            self.state.event_bus().publish_with_proto(
                identity.tenant_public_id.to_string(),
                team_hint.unwrap_or("default"),
                EventOrigin {
                    workspace_id: canonical_ws.clone(),
                    session_id: ctx.session_id.clone(),
                    pane_id: ctx.pane_id.clone(),
                },
                "pane.activity",
                json!({
                    "pane_id": ctx.pane_id,
                    "session_id": ctx.session_id,
                    "hook_event": req.hook_event,
                    "touched_paths": pane_paths,
                }),
                proto_act.map(assistant_event::Payload::PaneActivity),
            );
        }

        let mut warnings: Vec<String> = if modes.tpm {
            radar
                .collisions
                .iter()
                .map(|c| {
                    format!(
                        "Collision on {}: {} ({})",
                        c.path,
                        c.summary,
                        c.peer_pane_id.as_deref().unwrap_or("task")
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut diagnostics = Vec::new();
        let mut doc_watch_hits = Vec::new();
        let mut allow = true;
        let mut block_reason = String::new();
        let mut recalled_memories = Vec::new();
        let mut active_handoffs = Vec::new();
        let mut suggested_tasks: Vec<proto::TaskRecord> = active_task
            .iter()
            .map(|t| t.to_proto(&ctx.workspace_root))
            .collect();
        let own_auto_task_id = self
            .state
            .auto_task_id_for_session(&identity.tenant_public_id.to_string(), &ctx.session_id);
        let mut injected_sections = Vec::new();

        // Subagent breadcrumb tracking & parent crash-recovery reporting
        let parent_session_id = req
            .metadata
            .iter()
            .find(|kv| kv.key == "parent_session_id")
            .map(|kv| kv.value.trim().to_string())
            .filter(|s| !s.is_empty());
        let root_session_id = req
            .metadata
            .iter()
            .find(|kv| kv.key == "root_session_id")
            .map(|kv| kv.value.trim().to_string())
            .filter(|s| !s.is_empty());
        let subagent_id = req
            .metadata
            .iter()
            .find(|kv| kv.key == "agent_id")
            .map(|kv| kv.value.trim().to_string())
            .filter(|s| !s.is_empty());
        let subagent_type = req
            .metadata
            .iter()
            .find(|kv| kv.key == "agent_type")
            .map(|kv| kv.value.trim().to_string())
            .unwrap_or_default();
        let invocation_num = req
            .metadata
            .iter()
            .find(|kv| kv.key == "invocation_num")
            .and_then(|kv| kv.value.trim().parse::<u64>().ok());
        let is_turn_start_invocation = invocation_num.is_none_or(|n| n == 0);
        let is_subagent = parent_session_id.is_some() && subagent_id.is_some();

        if let (Some(parent_sid), Some(aid)) =
            (parent_session_id.as_deref(), subagent_id.as_deref())
        {
            let clean_prompt = crate::state::clean_prompt_for_title(&req.prompt_text);
            let action_summary = if matches!(
                hook_lower.as_str(),
                "subagentstart"
                    | "subagent_start"
                    | "sessionstart"
                    | "session_start"
                    | "preinvocation"
                    | "pre_invocation"
            ) && !clean_prompt.is_empty()
            {
                clean_prompt.chars().take(240).collect()
            } else if matches!(
                hook_lower.as_str(),
                "subagentstop" | "subagent_stop" | "stop" | "postinvocation" | "post_invocation"
            ) {
                if !req.tool_output_summary.trim().is_empty() {
                    req.tool_output_summary.trim().chars().take(240).collect()
                } else if !clean_prompt.is_empty() {
                    clean_prompt.chars().take(240).collect()
                } else {
                    String::new()
                }
            } else {
                summarize_activity(&req)
            };
            let tracker_input = RecordSubagentEventInput {
                tenant_id: identity.tenant_public_id.to_string(),
                parent_session_id: parent_sid.to_string(),
                agent_id: aid.to_string(),
                agent_type: subagent_type.clone(),
                hook_lower: hook_lower.clone(),
                action_summary: action_summary.clone(),
                touched_paths: pane_paths.clone(),
                auto_task_id: own_auto_task_id,
                now_ms: req.timestamp_unix_ms,
            };
            if let Some(rep) = self.state.subagent_tracker().record_event(tracker_input)
                && rep.needs_handoff_persist
            {
                persist_subagent_handoff(
                    &db,
                    self.state.event_bus(),
                    team_hint.unwrap_or("default"),
                    &ctx,
                    &canonical_ws,
                    parent_sid,
                    harness,
                    &rep,
                )
                .await;
                mirror_subagent_forum_post(
                    &db,
                    self.state.event_bus(),
                    team_hint.unwrap_or("default"),
                    &canonical_ws,
                    aid,
                    harness,
                    ForumPostKindCode::Handoff,
                    if !rep.stop_summary.is_empty() {
                        &rep.stop_summary
                    } else {
                        &rep.task_summary
                    },
                    &rep.touched_files,
                    rep.auto_task_id,
                )
                .await;
            }
            if matches!(hook_lower.as_str(), "posttooluse" | "post_tool_use")
                && is_message_or_swarm_tool(&req.tool_name)
                && !canonical_ws.is_empty()
                && !req.tool_output_summary.trim().is_empty()
            {
                mirror_subagent_forum_post(
                    &db,
                    self.state.event_bus(),
                    team_hint.unwrap_or("default"),
                    &canonical_ws,
                    aid,
                    harness,
                    ForumPostKindCode::Update,
                    req.tool_output_summary.trim(),
                    &pane_paths,
                    own_auto_task_id,
                )
                .await;
            }
            if let Some(root_sid) = root_session_id.as_deref()
                && root_sid != parent_sid
            {
                let _ = self
                    .state
                    .subagent_tracker()
                    .record_event(RecordSubagentEventInput {
                        tenant_id: identity.tenant_public_id.to_string(),
                        parent_session_id: root_sid.to_string(),
                        agent_id: aid.to_string(),
                        agent_type: subagent_type.clone(),
                        hook_lower: hook_lower.clone(),
                        action_summary,
                        touched_paths: pane_paths.clone(),
                        auto_task_id: own_auto_task_id,
                        now_ms: req.timestamp_unix_ms,
                    });
            }
        }
        if matches!(
            hook_lower.as_str(),
            "sessionstart"
                | "session_start"
                | "userpromptsubmit"
                | "user_prompt_submit"
                | "preinvocation"
                | "pre_invocation"
                | "postinvocation"
                | "post_invocation"
                | "posttooluse"
                | "post_tool_use"
                | "precompact"
                | "pre_compact"
        ) {
            let subagent_reports = self.state.subagent_tracker().collect_parent_reports(
                &identity.tenant_public_id.to_string(),
                &ctx.session_id,
                None,
            );
            if !subagent_reports.is_empty() {
                for rep in &subagent_reports {
                    if rep.needs_handoff_persist {
                        persist_subagent_handoff(
                            &db,
                            self.state.event_bus(),
                            team_hint.unwrap_or("default"),
                            &ctx,
                            &canonical_ws,
                            &ctx.session_id,
                            harness,
                            rep,
                        )
                        .await;
                    }
                    if rep.status == SubagentStatus::CrashedOrStalled
                        && let Some(task_id) = rep.auto_task_id
                    {
                        let _ = db
                            .update_task(
                                task_id,
                                UpdateTaskInput {
                                    status_code: Some(TaskStatusCode::Blocked),
                                    ..Default::default()
                                },
                            )
                            .await;
                        let note = format_subagent_reports_block(std::slice::from_ref(rep));
                        let _ = db
                            .create_task_note(CreateTaskNoteInput {
                                task_public_id: task_id,
                                author: format!("subagent:{}", rep.agent_id),
                                kind_code: Some(NoteKindCode::Handoff),
                                content: note,
                            })
                            .await;
                    }
                }
                let block = format_subagent_reports_block(&subagent_reports);
                if !block.is_empty() {
                    injected_sections.push(block);
                }
            }
        }

        match hook_lower.as_str() {
            "sessionstart" | "session_start" | "subagentstart" | "subagent_start" => {
                let query = if !req.prompt_text.trim().is_empty() {
                    req.prompt_text.clone()
                } else if let Some(t) = &active_task {
                    t.title.clone()
                } else {
                    ctx.workspace_root.clone()
                };
                if modes.ea || modes.tpm || modes.dev {
                    let recall = self
                        .state
                        .hybrid_recall_and_track(
                            &db,
                            &identity.tenant_public_id.to_string(),
                            &ctx.session_id,
                            HybridRecallQuery {
                                query_text: query,
                                workspace_path: canonical_ws_opt.map(ToString::to_string),
                                session_id: (!ctx.session_id.trim().is_empty())
                                    .then(|| ctx.session_id.clone()),
                                pane_id: (!ctx.pane_id.trim().is_empty())
                                    .then(|| ctx.pane_id.clone()),
                                modes: modes.clone(),
                                limit: 8,
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(Status::from)?;
                    recalled_memories = recall
                        .memories
                        .iter()
                        .map(RecalledMemory::to_proto)
                        .collect();
                    active_handoffs = recall
                        .pending_handoffs
                        .iter()
                        .map(aa_db::HandoffRecord::to_proto)
                        .collect();
                    if !recall.open_tasks.is_empty() && suggested_tasks.is_empty() {
                        suggested_tasks = recall
                            .open_tasks
                            .iter()
                            .map(|t| t.to_proto(&ctx.workspace_root))
                            .collect();
                    }
                    let context_tasks = filter_context_tasks(
                        &suggested_tasks,
                        &recall.open_tasks,
                        own_auto_task_id,
                        &ctx.workspace_root,
                    );
                    let rendered = render_context_block(
                        &recalled_memories,
                        &active_handoffs,
                        &context_tasks,
                        &recall.graph_edges,
                        &warnings,
                        req.token_budget,
                    );
                    if !rendered.is_empty() {
                        injected_sections.push(rendered);
                    }
                }
            }
            "userpromptsubmit" | "user_prompt_submit" => {
                if modes.ea || modes.tpm || modes.dev {
                    let recall = self
                        .state
                        .hybrid_recall_and_track(
                            &db,
                            &identity.tenant_public_id.to_string(),
                            &ctx.session_id,
                            HybridRecallQuery {
                                query_text: req.prompt_text.clone(),
                                workspace_path: canonical_ws_opt.map(ToString::to_string),
                                session_id: (!ctx.session_id.trim().is_empty())
                                    .then(|| ctx.session_id.clone()),
                                pane_id: (!ctx.pane_id.trim().is_empty())
                                    .then(|| ctx.pane_id.clone()),
                                modes: modes.clone(),
                                limit: 10,
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(Status::from)?;
                    recalled_memories = recall
                        .memories
                        .iter()
                        .map(RecalledMemory::to_proto)
                        .collect();
                    active_handoffs = recall
                        .pending_handoffs
                        .iter()
                        .map(aa_db::HandoffRecord::to_proto)
                        .collect();
                    if !recall.open_tasks.is_empty() && suggested_tasks.is_empty() {
                        suggested_tasks = recall
                            .open_tasks
                            .iter()
                            .map(|t| t.to_proto(&ctx.workspace_root))
                            .collect();
                    }
                    let context_tasks = filter_context_tasks(
                        &suggested_tasks,
                        &recall.open_tasks,
                        own_auto_task_id,
                        &ctx.workspace_root,
                    );
                    let rendered = render_context_block(
                        &recalled_memories,
                        &active_handoffs,
                        &context_tasks,
                        &recall.graph_edges,
                        &warnings,
                        req.token_budget,
                    );
                    if !rendered.is_empty() {
                        injected_sections.push(rendered);
                    }
                }

                if !parse_inline_directives(&req.prompt_text).is_empty()
                    || !req.prompt_text.trim().is_empty()
                {
                    let _ = self.state.worker().try_enqueue(TurnReviewJob {
                        scope: db.scope().clone(),
                        modes: modes.clone(),
                        workspace_root: canonical_ws.clone(),
                        session_id: ctx.session_id.clone(),
                        pane_id: ctx.pane_id.clone(),
                        harness,
                        user_prompt: req.prompt_text.clone(),
                        assistant_or_tool_output: String::new(),
                        tool_name: None,
                        command_line: None,
                        changed_paths: req.changed_paths.clone(),
                        git_branch: (!req.git_branch.is_empty()).then(|| req.git_branch.clone()),
                        active_task_id: active_task.as_ref().map(|t| t.public_id),
                        board_public_id: active_task.as_ref().map(|t| t.board_public_id),
                        occurred_at_unix_ms: req.timestamp_unix_ms,
                    });
                }
            }
            "preinvocation" | "pre_invocation" => {
                if is_turn_start_invocation {
                    let query = if !req.prompt_text.trim().is_empty() {
                        req.prompt_text.clone()
                    } else if let Some(t) = &active_task {
                        t.title.clone()
                    } else {
                        canonical_ws.clone()
                    };
                    if modes.ea || modes.tpm || modes.dev {
                        let recall = self
                            .state
                            .hybrid_recall_and_track(
                                &db,
                                &identity.tenant_public_id.to_string(),
                                &ctx.session_id,
                                HybridRecallQuery {
                                    query_text: query,
                                    workspace_path: canonical_ws_opt.map(ToString::to_string),
                                    session_id: (!ctx.session_id.trim().is_empty())
                                        .then(|| ctx.session_id.clone()),
                                    pane_id: (!ctx.pane_id.trim().is_empty())
                                        .then(|| ctx.pane_id.clone()),
                                    modes: modes.clone(),
                                    limit: 10,
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(Status::from)?;
                        recalled_memories = recall
                            .memories
                            .iter()
                            .map(RecalledMemory::to_proto)
                            .collect();
                        active_handoffs = recall
                            .pending_handoffs
                            .iter()
                            .map(aa_db::HandoffRecord::to_proto)
                            .collect();
                        if !recall.open_tasks.is_empty() && suggested_tasks.is_empty() {
                            suggested_tasks = recall
                                .open_tasks
                                .iter()
                                .map(|t| t.to_proto(&ctx.workspace_root))
                                .collect();
                        }
                        let context_tasks = filter_context_tasks(
                            &suggested_tasks,
                            &recall.open_tasks,
                            own_auto_task_id,
                            &ctx.workspace_root,
                        );
                        let rendered = render_context_block(
                            &recalled_memories,
                            &active_handoffs,
                            &context_tasks,
                            &recall.graph_edges,
                            &warnings,
                            req.token_budget,
                        );
                        if !rendered.is_empty() {
                            injected_sections.push(rendered);
                        }
                    }

                    if !req.prompt_text.trim().is_empty() {
                        let _ = self.state.worker().try_enqueue(TurnReviewJob {
                            scope: db.scope().clone(),
                            modes: modes.clone(),
                            workspace_root: canonical_ws.clone(),
                            session_id: ctx.session_id.clone(),
                            pane_id: ctx.pane_id.clone(),
                            harness,
                            user_prompt: req.prompt_text.clone(),
                            assistant_or_tool_output: String::new(),
                            tool_name: None,
                            command_line: None,
                            changed_paths: req.changed_paths.clone(),
                            git_branch: (!req.git_branch.is_empty())
                                .then(|| req.git_branch.clone()),
                            active_task_id: active_task.as_ref().map(|t| t.public_id),
                            board_public_id: active_task.as_ref().map(|t| t.board_public_id),
                            occurred_at_unix_ms: req.timestamp_unix_ms,
                        });
                    }
                }
            }
            "postinvocation" | "post_invocation" => {
                if !req.tool_output_summary.trim().is_empty()
                    || !parse_inline_directives(&req.prompt_text).is_empty()
                {
                    let _ = self.state.worker().try_enqueue(TurnReviewJob {
                        scope: db.scope().clone(),
                        modes: modes.clone(),
                        workspace_root: canonical_ws.clone(),
                        session_id: ctx.session_id.clone(),
                        pane_id: ctx.pane_id.clone(),
                        harness,
                        user_prompt: req.prompt_text.clone(),
                        assistant_or_tool_output: req.tool_output_summary.clone(),
                        tool_name: (!req.tool_name.is_empty()).then(|| req.tool_name.clone()),
                        command_line: (!req.command_line.is_empty())
                            .then(|| req.command_line.clone()),
                        changed_paths: pane_paths.clone(),
                        git_branch: (!req.git_branch.is_empty()).then(|| req.git_branch.clone()),
                        active_task_id: active_task.as_ref().map(|t| t.public_id),
                        board_public_id: active_task.as_ref().map(|t| t.board_public_id),
                        occurred_at_unix_ms: req.timestamp_unix_ms,
                    });
                }
            }
            "pretooluse" | "pre_tool_use" => {
                if modes.tpm && !req.active_file_path.trim().is_empty() {
                    let candidate_content = if !req.tool_output_summary.is_empty() {
                        Some(req.tool_output_summary.clone())
                    } else {
                        read_file_capped(&ctx.workspace_root, &req.active_file_path).await
                    };
                    if let Some(content) = candidate_content {
                        let tenant_id = identity.tenant_public_id.to_string();
                        let eval = self
                            .state
                            .evaluate_document(EvaluateDocParams {
                                tenant_id: &tenant_id,
                                session_id: &ctx.session_id,
                                file_path: &req.active_file_path,
                                content: &content,
                                cursor: None,
                                include_hover: false,
                                include_code_actions: false,
                                check_doc_watches: true,
                            })
                            .await;
                        diagnostics = eval.diagnostics;
                        doc_watch_hits = eval.doc_watch_hits;
                        if eval.has_blocking_diagnostics {
                            allow = false;
                            let summary = diagnostics
                                .iter()
                                .filter(|d| d.severity_code >= SeverityCode::Error.as_i32())
                                .map(|d| format!("[{}] {}", d.rule_code, d.message))
                                .collect::<Vec<_>>()
                                .join("; ");
                            block_reason = format!("[TPM] Blocking rule violation: {summary}");
                        }
                    } else {
                        doc_watch_hits = self
                            .state
                            .check_doc_watches(std::slice::from_ref(&req.active_file_path))
                            .await;
                    }
                }
                if !warnings.is_empty() {
                    injected_sections.push(format!("[Peer Radar]\n{}", warnings.join("\n")));
                }
            }
            "posttooluse" | "post_tool_use" => {
                if modes.tpm && !req.active_file_path.trim().is_empty() {
                    let candidate_content = if !req.tool_output_summary.is_empty() {
                        Some(req.tool_output_summary.clone())
                    } else {
                        read_file_capped(&ctx.workspace_root, &req.active_file_path).await
                    };
                    if let Some(content) = candidate_content {
                        let tenant_id = identity.tenant_public_id.to_string();
                        let eval = self
                            .state
                            .evaluate_document(EvaluateDocParams {
                                tenant_id: &tenant_id,
                                session_id: &ctx.session_id,
                                file_path: &req.active_file_path,
                                content: &content,
                                cursor: None,
                                include_hover: false,
                                include_code_actions: false,
                                check_doc_watches: true,
                            })
                            .await;
                        for d in &eval.diagnostics {
                            warnings.push(format!("[{}] {}", d.rule_code, d.message));
                        }
                        diagnostics = eval.diagnostics;
                        doc_watch_hits = eval.doc_watch_hits;
                    }
                }

                let _ = self.state.worker().try_enqueue(TurnReviewJob {
                    scope: db.scope().clone(),
                    modes: modes.clone(),
                    workspace_root: canonical_ws.clone(),
                    session_id: ctx.session_id.clone(),
                    pane_id: ctx.pane_id.clone(),
                    harness,
                    user_prompt: req.prompt_text.clone(),
                    assistant_or_tool_output: req.tool_output_summary.clone(),
                    tool_name: (!req.tool_name.is_empty()).then(|| req.tool_name.clone()),
                    command_line: (!req.command_line.is_empty()).then(|| req.command_line.clone()),
                    changed_paths: pane_paths.clone(),
                    git_branch: (!req.git_branch.is_empty()).then(|| req.git_branch.clone()),
                    active_task_id: active_task.as_ref().map(|t| t.public_id),
                    board_public_id: active_task.as_ref().map(|t| t.board_public_id),
                    occurred_at_unix_ms: req.timestamp_unix_ms,
                });
            }
            "precompact" | "pre_compact" => {
                let anchor = self
                    .state
                    .build_state_anchor(
                        &db,
                        &identity.tenant_public_id.to_string(),
                        &ctx.session_id,
                        &canonical_ws,
                        &dirty_watches,
                    )
                    .await
                    .map_err(Status::from)?;
                injected_sections.push(anchor);
            }
            "stop" => {
                if !req.tool_output_summary.trim().is_empty() || !req.prompt_text.trim().is_empty()
                {
                    let _ = self.state.worker().try_enqueue(TurnReviewJob {
                        scope: db.scope().clone(),
                        modes: modes.clone(),
                        workspace_root: ctx.workspace_root.clone(),
                        session_id: ctx.session_id.clone(),
                        pane_id: ctx.pane_id.clone(),
                        harness,
                        user_prompt: req.prompt_text.clone(),
                        assistant_or_tool_output: req.tool_output_summary.clone(),
                        tool_name: (!req.tool_name.is_empty()).then(|| req.tool_name.clone()),
                        command_line: (!req.command_line.is_empty())
                            .then(|| req.command_line.clone()),
                        changed_paths: pane_paths.clone(),
                        git_branch: (!req.git_branch.is_empty()).then(|| req.git_branch.clone()),
                        active_task_id: active_task.as_ref().map(|t| t.public_id),
                        board_public_id: active_task.as_ref().map(|t| t.board_public_id),
                        occurred_at_unix_ms: req.timestamp_unix_ms,
                    });
                }

                if !is_subagent {
                    let mut open_stop_issues: Vec<String> = dirty_watches
                        .iter()
                        .filter(|w| w.dirty_touches > 0)
                        .map(|w| {
                            doc_watch_hits.push(proto::DocWatchHit {
                                watch_id: w.public_id.to_string(),
                                doc_path: w.doc_path.clone(),
                                trigger_file_path: String::new(),
                                severity_code: w.severity_code.as_i32(),
                                reason: format!(
                                    "Documentation `{}` has {} untouched code modification(s)",
                                    w.doc_path, w.dirty_touches
                                ),
                                is_stale: true,
                            });
                            format!(
                                "stale doc watch `{}` (dirty_touches={})",
                                w.doc_path, w.dirty_touches
                            )
                        })
                        .collect();

                    let diag_msgs = self.state.get_session_diagnostics(
                        &identity.tenant_public_id.to_string(),
                        &ctx.session_id,
                    );
                    open_stop_issues.extend(diag_msgs);

                    for issue in &open_stop_issues {
                        warnings.push(issue.clone());
                    }

                    if modes.tpm
                        && !open_stop_issues.is_empty()
                        && self.state.flag_client().stop_nag_enabled()
                    {
                        let is_first = self.state.stop_nag_tracker().claim_first_nag(
                            &identity.tenant_public_id.to_string(),
                            &ctx.session_id,
                            turn_id,
                        );
                        if is_first {
                            allow = false;
                            block_reason = format!(
                                "[TPM] Open checks require attention before stopping (run Stop again in this turn to override): {}",
                                open_stop_issues.join("; ")
                            );
                        }
                    }
                }

                if allow && modes.tpm {
                    self.state
                        .complete_auto_task_for_session_with_fallback(
                            &db,
                            &identity.tenant_public_id.to_string(),
                            team_hint.unwrap_or("default"),
                            &ctx,
                            (!ctx.workspace_root.trim().is_empty())
                                .then_some(ctx.workspace_root.as_str()),
                            !is_subagent,
                        )
                        .await
                        .map_err(Status::from)?;
                }
            }
            "subagentstop" | "subagent_stop" => {
                if !req.tool_output_summary.trim().is_empty() || !req.prompt_text.trim().is_empty()
                {
                    let _ = self.state.worker().try_enqueue(TurnReviewJob {
                        scope: db.scope().clone(),
                        modes: modes.clone(),
                        workspace_root: ctx.workspace_root.clone(),
                        session_id: ctx.session_id.clone(),
                        pane_id: ctx.pane_id.clone(),
                        harness,
                        user_prompt: req.prompt_text.clone(),
                        assistant_or_tool_output: req.tool_output_summary.clone(),
                        tool_name: (!req.tool_name.is_empty()).then(|| req.tool_name.clone()),
                        command_line: (!req.command_line.is_empty())
                            .then(|| req.command_line.clone()),
                        changed_paths: pane_paths.clone(),
                        git_branch: (!req.git_branch.is_empty()).then(|| req.git_branch.clone()),
                        active_task_id: active_task.as_ref().map(|t| t.public_id),
                        board_public_id: active_task.as_ref().map(|t| t.board_public_id),
                        occurred_at_unix_ms: req.timestamp_unix_ms,
                    });
                }
                if modes.tpm {
                    let _ = self
                        .state
                        .complete_auto_task_for_session_with_fallback(
                            &db,
                            &identity.tenant_public_id.to_string(),
                            team_hint.unwrap_or("default"),
                            &ctx,
                            (!ctx.workspace_root.trim().is_empty())
                                .then_some(ctx.workspace_root.as_str()),
                            false,
                        )
                        .await;
                }
            }
            "sessionend" | "session_end" => {
                if modes.tpm {
                    self.state
                        .complete_auto_task_for_session(
                            &db,
                            &identity.tenant_public_id.to_string(),
                            team_hint.unwrap_or("default"),
                            &ctx,
                            (!ctx.workspace_root.trim().is_empty())
                                .then_some(ctx.workspace_root.as_str()),
                        )
                        .await
                        .map_err(Status::from)?;
                }
            }
            other => {
                debug!(hook_event = other, "processed auxiliary hook event");
            }
        }

        if matches!(
            hook_lower.as_str(),
            "sessionstart"
                | "session_start"
                | "userpromptsubmit"
                | "user_prompt_submit"
                | "preinvocation"
                | "pre_invocation"
                | "postinvocation"
                | "post_invocation"
        ) {
            if let Some(ws) = canonical_ws_opt
                && let Ok(posts) = db.list_forum_posts(ws, None, None, 6).await
                && !posts.is_empty()
            {
                let mut lines = vec!["Intra-Repo Forum Updates:".to_string()];
                for p in posts {
                    let prefix = if p.pinned || p.author_kind == AuthorKindCode::Operator {
                        "[OPERATOR PINNED] "
                    } else {
                        ""
                    };
                    lines.push(format!(
                        "- {prefix}[#{}/{}] ({}): {}",
                        p.topic_slug,
                        p.post_kind.as_str(),
                        p.author_id,
                        first_line_truncated(&p.body, 220)
                    ));
                }
                injected_sections.push(lines.join("\n"));
            }
            let sid_opt = (!ctx.session_id.trim().is_empty()).then_some(ctx.session_id.as_str());
            let pid_opt = (!ctx.pane_id.trim().is_empty()).then_some(ctx.pane_id.as_str());
            if (sid_opt.is_some() || pid_opt.is_some())
                && let Ok(dms) = db.list_direct_messages(sid_opt, pid_opt, true, 5).await
                && !dms.is_empty()
            {
                let mut lines = vec!["Unread Direct Messages (Unicast):".to_string()];
                for dm in dms {
                    let mut tags = Vec::new();
                    if dm.author_kind == AuthorKindCode::Operator {
                        tags.push("[OPERATOR]");
                    }
                    if dm.cross_repo {
                        tags.push("[cross-repo]");
                    }
                    let tag_str = if tags.is_empty() {
                        String::new()
                    } else {
                        format!("{} ", tags.join(" "))
                    };
                    let subj = if dm.subject.trim().is_empty() {
                        String::new()
                    } else {
                        format!("{}: ", dm.subject.trim())
                    };
                    lines.push(format!(
                        "- {tag_str}from {} (id={}): {}{}",
                        dm.from_session_id,
                        dm.public_id,
                        subj,
                        first_line_truncated(&dm.body, 220)
                    ));
                }
                injected_sections.push(lines.join("\n"));
            }
        }

        let injected_context = truncate_to_budget(injected_sections.join("\n\n"), req.token_budget);
        let estimated_tokens = u32::try_from(
            injected_context
                .chars()
                .count()
                .div_ceil(MAX_INJECTED_CHARS_PER_TOKEN),
        )
        .unwrap_or(0);

        self.state.event_bus().publish(
            identity.tenant_public_id.to_string(),
            team_hint.unwrap_or("default"),
            "hook.processed",
            json!({
                "hook_event": req.hook_event,
                "session_id": ctx.session_id,
                "pane_id": ctx.pane_id,
                "allow": allow,
                "warnings_count": warnings.len(),
            }),
        );

        counter!("aa_daemon_grpc_requests_total", "rpc" => "HandleHook").increment(1);
        histogram!("aa_daemon_hook_duration_seconds", "hook" => hook_lower)
            .record(start.elapsed().as_secs_f64());

        Ok(Response::new(HandleHookResponse {
            allow,
            block_reason,
            injected_context,
            estimated_tokens,
            warnings,
            recalled_memories,
            diagnostics,
            doc_watch_hits,
            active_handoffs,
            suggested_tasks,
            peer_activities: peer_proto,
        }))
    }

    async fn universal_action(
        &self,
        request: Request<UniversalActionRequest>,
    ) -> Result<Response<UniversalActionResponse>, Status> {
        let identity = {
            let inner = request.get_ref();
            self.verify_request(&request, &inner.api_version, inner.context.as_ref())?
        };
        let req = request.into_inner();
        let resource = req.resource.trim().to_ascii_lowercase();
        let verb = req.verb.trim().to_ascii_lowercase();

        let is_dm_resource = matches!(
            resource.as_str(),
            "dm" | "dms" | "direct_message" | "direct_messages"
        );
        let is_read = matches!(
            verb.as_str(),
            "list" | "get" | "search" | "recall" | "status" | "topics" | "posts" | "inbox"
        ) || (verb == "read" && !is_dm_resource);
        if is_read {
            require_read(&identity)?;
        } else if resource == "rule" || resource == "rules" {
            require_rules_admin(&identity)?;
        } else {
            require_write(&identity)?;
        }

        let ctx = req.context.clone().unwrap_or_default();
        let tenant_hint = (!ctx.tenant_id.trim().is_empty()).then_some(ctx.tenant_id.as_str());
        let team_hint = (!ctx.team_id.trim().is_empty()).then_some(ctx.team_id.as_str());
        let team_str = team_hint.unwrap_or("default");
        let db = self
            .state
            .scoped_db(&identity, tenant_hint)
            .await
            .map_err(Status::from)?;
        let canonical_ws = if !ctx.workspace_root.trim().is_empty() {
            let gi = crate::git::discover_git_info(&ctx.workspace_root).await;
            if !gi.workspace_root.trim().is_empty() {
                gi.workspace_root
            } else {
                ctx.workspace_root.trim().to_string()
            }
        } else {
            String::new()
        };
        let canonical_ws_opt = (!canonical_ws.is_empty()).then_some(canonical_ws.as_str());

        let mut resp = UniversalActionResponse {
            ok: true,
            summary: String::new(),
            total_count: 0,
            memories: Vec::new(),
            tasks: Vec::new(),
            notes: Vec::new(),
            rules: Vec::new(),
            proposals: Vec::new(),
            packages: Vec::new(),
            doc_watches: Vec::new(),
            handoffs: Vec::new(),
            activities: Vec::new(),
        };

        let limit = if req.limit == 0 {
            20
        } else {
            usize::try_from(req.limit).unwrap_or(20)
        };

        match (resource.as_str(), verb.as_str()) {
            ("memory" | "memories", "recall" | "search" | "list") => {
                let query_text = if !req.query.trim().is_empty() {
                    req.query.clone()
                } else {
                    req.title.clone()
                };
                if query_text.trim().is_empty() {
                    let raw = self
                        .state
                        .list_memories_raw_scoped(
                            &db,
                            canonical_ws_opt,
                            None,
                            (req.scope_code > 0)
                                .then(|| ScopeCode::try_from(req.scope_code as i16).ok())
                                .flatten(),
                            i64::try_from(limit).unwrap_or(20),
                        )
                        .await
                        .map_err(Status::from)?;
                    resp.memories = raw
                        .iter()
                        .map(|m| proto::MemoryRecord {
                            id: m.id.to_string(),
                            tenant_id: identity.tenant_public_id.to_string(),
                            team_id: team_str.to_string(),
                            workspace_id: String::new(),
                            user_id: String::new(),
                            scope_code: i32::from(m.scope_code),
                            domain_code: i32::from(m.domain_code),
                            status_code: aa_protocol::enums::RecordStatus::Active.as_i32(),
                            lesson_kind: 0,
                            title: m.title.clone(),
                            content: m.content.clone(),
                            tags: m.tags.clone(),
                            file_refs: m.file_refs.clone(),
                            relevance_score: 0.0,
                            recall_count: m.recall_count.max(0) as u32,
                            created_at_unix_ms: 0,
                            updated_at_unix_ms: 0,
                            sanitized: m.sanitized,
                        })
                        .collect();
                } else {
                    let recall = self
                        .state
                        .hybrid_recall_and_track(
                            &db,
                            &identity.tenant_public_id.to_string(),
                            &ctx.session_id,
                            HybridRecallQuery {
                                query_text,
                                workspace_path: canonical_ws_opt.map(ToString::to_string),
                                session_id: (!ctx.session_id.trim().is_empty())
                                    .then(|| ctx.session_id.clone()),
                                pane_id: (!ctx.pane_id.trim().is_empty())
                                    .then(|| ctx.pane_id.clone()),
                                modes: self.state.modes(),
                                scope_filter: (req.scope_code > 0)
                                    .then(|| ScopeCode::try_from(req.scope_code as i16).ok())
                                    .flatten(),
                                domain_filter: (req.domain_code > 0)
                                    .then(|| DomainCode::try_from(req.domain_code as i16).ok())
                                    .flatten(),
                                limit,
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(Status::from)?;
                    resp.memories = recall
                        .memories
                        .iter()
                        .map(RecalledMemory::to_proto)
                        .collect();
                }
                resp.total_count = u32::try_from(resp.memories.len()).unwrap_or(u32::MAX);
                resp.summary = format!("Returned {} memory record(s)", resp.total_count);
            }
            ("memory" | "memories", "add" | "create" | "remember") => {
                let import_out = self
                    .state
                    .import_memory_entries(
                        &db,
                        &identity.tenant_public_id.to_string(),
                        team_str,
                        false,
                        true,
                        &[proto::MemoryImportItem {
                            external_id: req.target_id.clone(),
                            scope_code: req.scope_code,
                            domain_code: req.domain_code,
                            lesson_kind: req.kind_code,
                            title: req.title.clone(),
                            content: req.body.clone(),
                            tags: req.tags.clone(),
                            file_refs: req.file_refs.clone(),
                            created_at_unix_ms: 0,
                            embedding: Vec::new(),
                            metadata_json: canonical_ws_opt
                                .map(|ws| json!({ "workspace_path": ws }).to_string())
                                .unwrap_or_default(),
                        }],
                    )
                    .await
                    .map_err(Status::from)?;
                if let Some(first_err) = import_out.errors.first() {
                    return Err(Status::invalid_argument(first_err.clone()));
                }
                resp.memories = import_out.imported_memories;
                resp.total_count = import_out.imported_count;
                resp.summary = format!("Stored {} memory record(s)", import_out.imported_count);
            }
            ("memory" | "memories", "upsert_preference") => {
                let scope_code =
                    ScopeCode::try_from(req.scope_code as i16).unwrap_or(ScopeCode::User);
                let domain_code =
                    DomainCode::try_from(req.domain_code as i16).unwrap_or(DomainCode::Ea);
                let key = if !req.target_id.trim().is_empty() {
                    req.target_id.trim().to_string()
                } else {
                    req.title.trim().to_ascii_lowercase()
                };
                let emb = self
                    .state
                    .try_embed_non_fatal(&format!("{}\n{}", req.title, req.body))
                    .await;
                let out = db
                    .upsert_preference(UpsertPreferenceInput {
                        scope_code: Some(scope_code),
                        domain_code: Some(domain_code),
                        workspace_path: canonical_ws_opt.map(ToString::to_string),
                        key,
                        title: req.title.clone(),
                        content: req.body.clone(),
                        embedding: emb,
                        ..Default::default()
                    })
                    .await
                    .map_err(DaemonError::from)?;
                resp.total_count = 1;
                resp.summary = format!("Upserted preference {}", out.record.public_id);
            }
            ("task" | "tasks", "list") => {
                let status_filter = (req.status_code > 0)
                    .then(|| TaskStatusCode::try_from(req.status_code as i16).ok())
                    .flatten();
                let include_aged_done = req.query.contains("include_aged_done")
                    || req.attributes.iter().any(|kv| {
                        kv.key == "include_aged_done"
                            && matches!(
                                kv.value.trim().to_ascii_lowercase().as_str(),
                                "true" | "1" | "yes"
                            )
                    });
                let now = time::OffsetDateTime::now_utc();
                let done_retention_secs = self.state.config_snapshot().hooks.done_retention_secs;
                let board_public_id = if let Some(ws) = canonical_ws_opt {
                    db.list_boards()
                        .await
                        .map_err(DaemonError::from)?
                        .into_iter()
                        .find(|b| b.workspace_path == ws)
                        .map(|b| b.public_id)
                } else {
                    None
                };
                let tasks = if board_public_id.is_some() || canonical_ws_opt.is_none() {
                    db.list_tasks(TaskFilter {
                        board_public_id,
                        status_code: status_filter,
                        ..Default::default()
                    })
                    .await
                    .map_err(DaemonError::from)?
                } else {
                    Vec::new()
                };
                resp.tasks = tasks
                    .into_iter()
                    .filter(|t| {
                        include_aged_done
                            || crate::dto::is_task_visible_on_board(t, now, done_retention_secs)
                    })
                    .take(limit)
                    .map(|t| t.to_proto(&ctx.workspace_root))
                    .collect();
                resp.total_count = u32::try_from(resp.tasks.len()).unwrap_or(u32::MAX);
                resp.summary = format!("Listed {} task(s)", resp.total_count);
            }
            ("task" | "tasks", "create") => {
                let boards = db.list_boards().await.map_err(DaemonError::from)?;
                let board_id = if let Ok(id) = Uuid::parse_str(req.target_id.trim()) {
                    id
                } else if let Some(ws) = canonical_ws_opt {
                    if let Some(b) = boards.iter().find(|b| b.workspace_path == ws) {
                        b.public_id
                    } else {
                        let name = Path::new(ws)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Workspace")
                            .to_string();
                        let created_board = db
                            .create_board(CreateBoardInput {
                                name,
                                workspace_path: Some(ws.to_string()),
                                ..Default::default()
                            })
                            .await
                            .map_err(DaemonError::from)?;
                        created_board.public_id
                    }
                } else if let Some(b) = boards.first() {
                    b.public_id
                } else {
                    return Err(Status::failed_precondition(
                        "no board exists; create a board or specify target_id",
                    ));
                };
                let status = TaskStatusCode::try_from(req.status_code as i16)
                    .unwrap_or(TaskStatusCode::Todo);
                let priority = parse_priority(&req.query)
                    .or_else(|| PriorityCode::try_from(req.priority_code as i16).ok())
                    .unwrap_or(PriorityCode::Medium);
                let domain =
                    DomainCode::try_from(req.domain_code as i16).unwrap_or(DomainCode::Tpm);
                let created = db
                    .create_task(CreateTaskInput {
                        board_public_id: board_id,
                        title: req.title.clone(),
                        description: Some(req.body.clone()),
                        status_code: Some(status),
                        priority_code: Some(priority),
                        domain_code: Some(domain),
                        touched_paths: req.file_refs.clone(),
                        ..Default::default()
                    })
                    .await
                    .map_err(DaemonError::from)?;
                let proto_task = created.to_proto(&ctx.workspace_root);
                self.state.event_bus().publish_with_proto(
                    identity.tenant_public_id.to_string(),
                    team_str,
                    EventOrigin::default(),
                    "task.updated",
                    json!({ "id": created.public_id, "title": created.title }),
                    Some(assistant_event::Payload::TaskUpdated(proto_task.clone())),
                );
                resp.tasks.push(proto_task);
                resp.total_count = 1;
                resp.summary = format!("Created task {}", created.public_id);
            }
            ("task" | "tasks", "update" | "complete" | "done") => {
                let task_id = parse_uuid_arg(&req.target_id, "task_id")?;
                let next_status = if verb == "complete" || verb == "done" {
                    Some(TaskStatusCode::Done)
                } else if req.status_code > 0 {
                    TaskStatusCode::try_from(req.status_code as i16).ok()
                } else if !req.query.trim().is_empty() {
                    parse_task_status(&req.query)
                } else {
                    None
                };
                let updated = db
                    .update_task(
                        task_id,
                        UpdateTaskInput {
                            title: (!req.title.trim().is_empty()).then(|| req.title.clone()),
                            description: (!req.body.trim().is_empty()).then(|| req.body.clone()),
                            status_code: next_status,
                            priority_code: (req.priority_code > 0)
                                .then(|| PriorityCode::try_from(req.priority_code as i16).ok())
                                .flatten(),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(DaemonError::from)?;
                self.state
                    .note_task_status_change(&identity.tenant_public_id.to_string(), &updated);
                let proto_task = updated.to_proto(&ctx.workspace_root);
                self.state.event_bus().publish_with_proto(
                    identity.tenant_public_id.to_string(),
                    team_str,
                    EventOrigin::default(),
                    "task.updated",
                    json!({ "id": updated.public_id, "status_code": updated.status_code.as_i16() }),
                    Some(assistant_event::Payload::TaskUpdated(proto_task.clone())),
                );
                resp.tasks.push(proto_task);
                resp.total_count = 1;
                resp.summary = format!("Updated task {}", updated.public_id);
            }
            ("task" | "tasks", "delete") => {
                let task_id = parse_uuid_arg(&req.target_id, "task_id")?;
                db.delete_task(task_id).await.map_err(DaemonError::from)?;
                self.state.clear_done_expiry(task_id);
                self.state.event_bus().publish(
                    identity.tenant_public_id.to_string(),
                    team_str,
                    "task.deleted",
                    json!({ "id": task_id }),
                );
                resp.summary = format!("Deleted task {task_id}");
            }
            ("board" | "boards", "import_todo_plan" | "import") => {
                let ws_input = if !ctx.workspace_root.trim().is_empty() {
                    ctx.workspace_root.trim().to_string()
                } else {
                    attr_or(&req.attributes, "workspace", ".")
                };
                let git_info = crate::git::discover_git_info(&ws_input).await;
                let tenant_str = identity.tenant_public_id.to_string();
                let board = if let Ok(board_id) = Uuid::parse_str(req.target_id.trim()) {
                    db.get_board(board_id).await.map_err(DaemonError::from)?
                } else {
                    let boards = db.list_boards().await.map_err(DaemonError::from)?;
                    let matched = boards.into_iter().find(|b| {
                        (!git_info.workspace_root.is_empty()
                            && b.workspace_path == git_info.workspace_root)
                            || (!git_info.worktree_path.is_empty()
                                && b.workspace_path == git_info.worktree_path)
                            || (!ws_input.is_empty() && b.workspace_path == ws_input)
                            || (git_info.repo_slug.is_some() && b.repo == git_info.repo_slug)
                    });
                    match matched {
                        Some(found) => found,
                        None => {
                            let created = db
                                .create_board(CreateBoardInput {
                                    name: git_info.board_name.clone(),
                                    workspace_path: Some(git_info.workspace_root.clone()),
                                    repo: git_info.repo_slug.clone(),
                                    gh_org: git_info.gh_org.clone(),
                                    ..Default::default()
                                })
                                .await
                                .map_err(DaemonError::from)?;
                            self.state.event_bus().publish(
                                tenant_str.clone(),
                                team_str,
                                "board.created",
                                json!({ "id": created.public_id, "name": created.name }),
                            );
                            created
                        }
                    }
                };

                let mut roots: Vec<&Path> = Vec::new();
                if !git_info.workspace_root.is_empty() {
                    roots.push(Path::new(&git_info.workspace_root));
                }
                if !git_info.worktree_path.is_empty()
                    && git_info.worktree_path != git_info.workspace_root
                {
                    roots.push(Path::new(&git_info.worktree_path));
                }
                let report = crate::todo_plan::import_workspace_todo_plan(&db, &board, &roots)
                    .await
                    .map_err(Status::from)?;

                self.state.event_bus().publish(
                    tenant_str.clone(),
                    team_str,
                    "board.imported",
                    json!({
                        "board_id": report.board_id,
                        "sources_found": report.sources_found,
                        "plan_upserted": report.plan_upserted,
                        "created_count": report.created_count,
                        "updated_count": report.updated_count,
                        "skipped_duplicates": report.skipped_duplicates,
                        "skipped_completed": report.skipped_completed,
                    }),
                );

                let now = time::OffsetDateTime::now_utc();
                let done_retention_secs = self.state.config_snapshot().hooks.done_retention_secs;
                let board_tasks = db
                    .list_tasks(TaskFilter {
                        board_public_id: Some(board.public_id),
                        ..Default::default()
                    })
                    .await
                    .map_err(DaemonError::from)?;

                let visible_proto: Vec<proto::TaskRecord> = board_tasks
                    .into_iter()
                    .filter(|t| crate::dto::is_task_visible_on_board(t, now, done_retention_secs))
                    .map(|t| t.to_proto(&git_info.workspace_root))
                    .collect();

                if report.created_count > 0 || report.updated_count > 0 || report.plan_upserted {
                    if let Some(first_task) = visible_proto.first() {
                        self.state.event_bus().publish_with_proto(
                            tenant_str,
                            team_str,
                            EventOrigin {
                                workspace_id: git_info.workspace_root.clone(),
                                session_id: ctx.session_id.clone(),
                                pane_id: ctx.pane_id.clone(),
                            },
                            "task.updated",
                            json!({
                                "board_id": board.public_id,
                                "created_count": report.created_count,
                                "updated_count": report.updated_count,
                            }),
                            Some(assistant_event::Payload::TaskUpdated(first_task.clone())),
                        );
                    } else {
                        self.state.event_bus().publish(
                            tenant_str,
                            team_str,
                            "task.updated",
                            json!({
                                "board_id": board.public_id,
                                "created_count": report.created_count,
                                "updated_count": report.updated_count,
                            }),
                        );
                    }
                }

                resp.tasks = visible_proto.into_iter().take(limit).collect();
                resp.total_count = report.created_count.saturating_add(report.updated_count);
                resp.summary = format!(
                    "Imported `{}` ({} source(s)): created={}, updated={}, skipped_duplicates={}, skipped_completed={}",
                    board.name,
                    report.sources_found.len(),
                    report.created_count,
                    report.updated_count,
                    report.skipped_duplicates,
                    report.skipped_completed
                );
            }
            ("note" | "notes", "list") => {
                let task_id = parse_uuid_arg(&req.target_id, "task_id")?;
                let notes = db
                    .list_task_notes(task_id)
                    .await
                    .map_err(DaemonError::from)?;
                resp.notes = notes.iter().map(note_to_proto).collect();
                resp.total_count = u32::try_from(resp.notes.len()).unwrap_or(u32::MAX);
                resp.summary = format!("Listed {} note(s)", resp.total_count);
            }
            ("note" | "notes", "create" | "add") => {
                let task_id = parse_uuid_arg(&req.target_id, "task_id")?;
                let kind =
                    NoteKindCode::try_from(req.kind_code as i16).unwrap_or(NoteKindCode::Context);
                let created = db
                    .create_task_note(CreateTaskNoteInput {
                        task_public_id: task_id,
                        author: if ctx.user_id.trim().is_empty() {
                            "assistant".to_string()
                        } else {
                            ctx.user_id.clone()
                        },
                        kind_code: Some(kind),
                        content: req.body.clone(),
                    })
                    .await
                    .map_err(DaemonError::from)?;
                resp.notes.push(note_to_proto(&created));
                resp.total_count = 1;
                resp.summary = format!("Added note {}", created.public_id);
            }
            ("rule" | "rules", "list") => {
                let rules = db
                    .list_arch_rules(None, true)
                    .await
                    .map_err(DaemonError::from)?;
                let watches = db.list_doc_watches(None).await.map_err(DaemonError::from)?;
                resp.rules = rules.iter().map(aa_db::ArchRuleRecord::to_proto).collect();
                resp.doc_watches = watches
                    .iter()
                    .map(aa_db::DocWatchRecord::to_proto)
                    .collect();
                resp.total_count = u32::try_from(resp.rules.len()).unwrap_or(u32::MAX);
                resp.summary = format!("Listed {} rule(s)", resp.total_count);
            }
            ("rule" | "rules", "create") => {
                let code = attr_or(&req.attributes, "code", &req.target_id);
                let glob = attr_or(&req.attributes, "pattern_glob", "**/*");
                let expr = attr_or(&req.attributes, "match_expression", &req.query);
                validate_rule_pattern(&code, &glob, &expr).map_err(DaemonError::from)?;
                let sev = SeverityCode::try_from(req.priority_code as i16)
                    .unwrap_or(SeverityCode::Warning);
                let scope =
                    ScopeCode::try_from(req.scope_code as i16).unwrap_or(ScopeCode::Workspace);
                let created = db
                    .create_arch_rule(CreateArchRuleInput {
                        code,
                        title: req.title.clone(),
                        description: req.body.clone(),
                        pattern_glob: glob,
                        match_expression: expr,
                        workspace_id: (!ctx.workspace_root.trim().is_empty())
                            .then(|| ctx.workspace_root.clone()),
                        scope_code: Some(scope),
                        domain_code: Some(DomainCode::Tpm),
                        severity_code: Some(sev),
                        blocking: matches!(sev, SeverityCode::Error | SeverityCode::Critical),
                        tags: req.tags.clone(),
                        ..Default::default()
                    })
                    .await
                    .map_err(DaemonError::from)?;
                let _ = self.state.reload_rule_matcher(&db).await;
                let proto_rule = created.to_proto();
                self.state.event_bus().publish_with_proto(
                    identity.tenant_public_id.to_string(),
                    team_str,
                    EventOrigin::default(),
                    "rule.updated",
                    json!({ "id": created.public_id, "code": created.code }),
                    Some(assistant_event::Payload::RuleUpdated(proto_rule.clone())),
                );
                resp.rules.push(proto_rule);
                resp.total_count = 1;
                resp.summary = format!("Created rule {}", created.code);
            }
            ("package" | "packages" | "skill" | "skills", "list") => {
                let pkgs = db
                    .list_packages(None, None)
                    .await
                    .map_err(DaemonError::from)?;
                let props = db
                    .list_rule_proposals(None, None)
                    .await
                    .map_err(DaemonError::from)?;
                resp.packages = pkgs.iter().map(aa_db::PackageRecord::to_proto).collect();
                resp.proposals = props
                    .iter()
                    .map(aa_db::RuleProposalRecord::to_proto)
                    .collect();
                resp.total_count = u32::try_from(resp.packages.len()).unwrap_or(u32::MAX);
                resp.summary = format!("Listed {} skill package(s)", resp.total_count);
            }
            ("package" | "packages" | "skill" | "skills", "approve") => {
                let pkg_id = parse_uuid_arg(&req.target_id, "package_id")?;
                let pkg = self
                    .apply_package_decision(
                        &db,
                        &identity.tenant_public_id.to_string(),
                        team_str,
                        &ctx.workspace_root,
                        pkg_id,
                        true,
                        &mut resp.summary,
                    )
                    .await?;
                if let Some(p) = pkg {
                    resp.packages.push(p);
                }
                resp.total_count = 1;
            }
            ("package" | "packages" | "skill" | "skills", "dismiss") => {
                let pkg_id = parse_uuid_arg(&req.target_id, "package_id")?;
                let _ = self
                    .apply_package_decision(
                        &db,
                        &identity.tenant_public_id.to_string(),
                        team_str,
                        &ctx.workspace_root,
                        pkg_id,
                        false,
                        &mut resp.summary,
                    )
                    .await?;
                resp.total_count = 1;
            }
            ("package" | "packages" | "skill" | "skills", "update") => {
                let pkg_id = parse_uuid_arg(&req.target_id, "package_id")?;
                let decision = attr_or(&req.attributes, "decision", "").to_ascii_lowercase();
                let approve = match decision.as_str() {
                    "approve" | "approved" | "publish" | "published" => true,
                    "dismiss" | "dismissed" | "revoke" | "revoked" | "reject" => false,
                    "" => match PackageStatusCode::try_from(req.status_code as i16) {
                        Ok(PackageStatusCode::Published) => true,
                        Ok(PackageStatusCode::Revoked | PackageStatusCode::Deprecated) => false,
                        _ => {
                            return Err(Status::invalid_argument(
                                "package.update requires `attributes.decision` (`approve`|`dismiss`) or `status_code` (`published`|`revoked`)",
                            ));
                        }
                    },
                    other => {
                        return Err(Status::invalid_argument(format!(
                            "unsupported package.update decision `{other}`"
                        )));
                    }
                };
                let pkg = self
                    .apply_package_decision(
                        &db,
                        &identity.tenant_public_id.to_string(),
                        team_str,
                        &ctx.workspace_root,
                        pkg_id,
                        approve,
                        &mut resp.summary,
                    )
                    .await?;
                if let Some(p) = pkg {
                    resp.packages.push(p);
                }
                resp.total_count = 1;
            }
            ("proposal" | "proposals", "approve") => {
                let prop_id = parse_uuid_arg(&req.target_id, "proposal_id")?;
                let (proposal, rule) = promote_rule_proposal(&db, prop_id)
                    .await
                    .map_err(DaemonError::from)?;
                let _ = self.state.reload_rule_matcher(&db).await;
                resp.proposals.push(proposal.to_proto());
                resp.rules.push(rule.to_proto());
                resp.total_count = 1;
                resp.summary = format!("Promoted rule proposal {}", proposal.proposed_rule_code);
            }
            ("handoff" | "handoffs", "list") => {
                let items = db
                    .list_handoffs_scoped(
                        canonical_ws_opt,
                        (!ctx.session_id.trim().is_empty()).then_some(ctx.session_id.as_str()),
                        (!ctx.pane_id.trim().is_empty()).then_some(ctx.pane_id.as_str()),
                        true,
                    )
                    .await
                    .map_err(DaemonError::from)?;
                resp.handoffs = items
                    .into_iter()
                    .take(limit)
                    .map(|h| h.to_proto())
                    .collect();
                resp.total_count = u32::try_from(resp.handoffs.len()).unwrap_or(u32::MAX);
                resp.summary = format!("Listed {} handoff(s)", resp.total_count);
            }
            ("handoff" | "handoffs", "ack" | "claim") => {
                let hid = parse_uuid_arg(&req.target_id, "handoff_id")?;
                let updated = self
                    .state
                    .ack_or_claim_handoff(
                        &db,
                        &identity.tenant_public_id.to_string(),
                        team_str,
                        hid,
                        &verb,
                        (!ctx.pane_id.is_empty()).then(|| ctx.pane_id.clone()),
                    )
                    .await
                    .map_err(Status::from)?;
                resp.handoffs.push(updated.to_proto());
                resp.total_count = 1;
                resp.summary = format!("Updated handoff {hid} via `{verb}`");
            }
            ("pane" | "panes" | "activity" | "activities", "list") => {
                let active = self
                    .state
                    .pane_tracker()
                    .list_active(&identity.tenant_public_id.to_string(), team_hint);
                resp.activities = active
                    .into_iter()
                    .filter(|p| canonical_ws_opt.is_none_or(|ws| p.workspace_id == ws))
                    .take(limit)
                    .map(|p| p.to_proto(&canonical_ws))
                    .collect();
                resp.total_count = u32::try_from(resp.activities.len()).unwrap_or(u32::MAX);
                resp.summary = format!("Listed {} active pane(s)", resp.total_count);
            }
            ("doc_watch" | "doc_watches", "list") => {
                let watches = db
                    .list_doc_watches(canonical_ws_opt)
                    .await
                    .map_err(DaemonError::from)?;
                resp.doc_watches = watches
                    .iter()
                    .map(aa_db::DocWatchRecord::to_proto)
                    .collect();
                resp.total_count = u32::try_from(resp.doc_watches.len()).unwrap_or(u32::MAX);
                resp.summary = format!("Listed {} doc watch(es)", resp.total_count);
            }
            ("doc_watch" | "doc_watches", "verify") => {
                let wid = parse_uuid_arg(&req.target_id, "watch_id")?;
                let updated = db
                    .mark_doc_watch_verified(wid, "verified-manual", None)
                    .await
                    .map_err(DaemonError::from)?;
                let _ = self.state.reload_rule_matcher(&db).await;
                resp.doc_watches.push(updated.to_proto());
                resp.total_count = 1;
                resp.summary = format!("Verified doc watch {}", updated.doc_path);
            }
            ("graph", "list" | "search" | "get") => {
                let limit = i64::from(req.limit.clamp(1, 100));
                let kind_filter = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "kind")
                    .map(|kv| kv.value.as_str())
                    .filter(|s| !s.trim().is_empty());
                let entities = db
                    .list_entities_for_workspace(canonical_ws_opt, kind_filter, limit)
                    .await
                    .map_err(DaemonError::from)?;
                let edges = db
                    .list_graph_edges_for_workspace(canonical_ws_opt, limit)
                    .await
                    .map_err(DaemonError::from)?;
                let q = req.query.trim().to_ascii_lowercase();
                let filtered_edges: Vec<_> = if q.is_empty() {
                    edges
                } else {
                    edges
                        .into_iter()
                        .filter(|e| {
                            e.from_name.to_ascii_lowercase().contains(&q)
                                || e.to_name.to_ascii_lowercase().contains(&q)
                                || e.relation.to_ascii_lowercase().contains(&q)
                                || e.from_kind.to_ascii_lowercase().contains(&q)
                                || e.to_kind.to_ascii_lowercase().contains(&q)
                        })
                        .collect()
                };
                resp.total_count = u32::try_from(filtered_edges.len()).unwrap_or(u32::MAX);
                let lines: Vec<String> = filtered_edges
                    .iter()
                    .take(25)
                    .map(|e| {
                        format!(
                            "[{}] {} --{}--> [{}] {}",
                            e.from_kind, e.from_name, e.relation, e.to_kind, e.to_name
                        )
                    })
                    .collect();
                resp.summary = if lines.is_empty() {
                    format!("Code graph: {} entities, 0 matching edges", entities.len())
                } else {
                    format!(
                        "Code graph ({} entities, {} edges):\n{}",
                        entities.len(),
                        filtered_edges.len(),
                        lines.join("\n")
                    )
                };
            }
            ("graph", "scan" | "create") => {
                let target = if !req.query.trim().is_empty() {
                    req.query.trim().to_string()
                } else {
                    ctx.workspace_root.clone()
                };
                let report = crate::code_graph::scan_workspace_code_graph(&db, &target)
                    .await
                    .map_err(Status::from)?;
                resp.total_count = u32::try_from(report.entities_upserted).unwrap_or(u32::MAX);
                resp.summary = format!(
                    "Scanned `{}` ({}): {} entities, {} edges",
                    report.repository,
                    report.ecosystems.join(", "),
                    report.entities_upserted,
                    report.edges_upserted
                );
            }
            ("forum" | "forums", "list" | "topics") => {
                let requested_ws = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "workspace_path")
                    .map(|kv| kv.value.trim())
                    .filter(|s| !s.is_empty());
                if let (Some(caller_ws), Some(req_ws)) = (canonical_ws_opt, requested_ws)
                    && req_ws != caller_ws
                {
                    return Err(Status::permission_denied(
                        "cannot access another repository's forum from this workspace",
                    ));
                }
                let ws = requested_ws.unwrap_or(&canonical_ws).to_string();
                if ws.is_empty() {
                    return Err(Status::invalid_argument(
                        "forum.topics requires workspace_path context",
                    ));
                }
                let topics = db
                    .list_forum_topics(&ws, i64::try_from(limit).unwrap_or(20))
                    .await
                    .map_err(DaemonError::from)?;
                resp.total_count = u32::try_from(topics.len()).unwrap_or(u32::MAX);
                let lines: Vec<String> = topics
                    .iter()
                    .map(|t| {
                        let pin = if t.pinned { "[PINNED] " } else { "" };
                        format!("- {pin}#{} ({}): {}", t.slug, t.title, t.description)
                    })
                    .collect();
                resp.summary = if lines.is_empty() {
                    format!("No forum topics in {ws}")
                } else {
                    format!(
                        "Forum topics in {ws} ({}):\n{}",
                        topics.len(),
                        lines.join("\n")
                    )
                };
            }
            ("forum" | "forums", "read" | "posts" | "get") => {
                let requested_ws = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "workspace_path")
                    .map(|kv| kv.value.trim())
                    .filter(|s| !s.is_empty());
                if let (Some(caller_ws), Some(req_ws)) = (canonical_ws_opt, requested_ws)
                    && req_ws != caller_ws
                {
                    return Err(Status::permission_denied(
                        "cannot access another repository's forum from this workspace",
                    ));
                }
                let ws = requested_ws.unwrap_or(&canonical_ws).to_string();
                if ws.is_empty() {
                    return Err(Status::invalid_argument(
                        "forum.posts requires workspace_path context",
                    ));
                }
                let topic_slug = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "topic_slug" || kv.key == "topic")
                    .map(|kv| kv.value.trim())
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!req.query.trim().is_empty()).then_some(req.query.trim()));
                let topic_id = (!req.target_id.trim().is_empty())
                    .then(|| parse_uuid_arg(&req.target_id, "topic_id"))
                    .transpose()?;
                let posts = db
                    .list_forum_posts(
                        &ws,
                        topic_slug,
                        topic_id,
                        i64::try_from(limit).unwrap_or(20),
                    )
                    .await
                    .map_err(DaemonError::from)?;
                resp.total_count = u32::try_from(posts.len()).unwrap_or(u32::MAX);
                let lines: Vec<String> = posts
                    .iter()
                    .map(|p| {
                        let pin = if p.pinned || p.author_kind == AuthorKindCode::Operator {
                            "[OPERATOR PINNED] "
                        } else {
                            ""
                        };
                        format!(
                            "- {pin}[#{}/{}] ({}): {}",
                            p.topic_slug,
                            p.post_kind.as_str(),
                            p.author_id,
                            p.body
                        )
                    })
                    .collect();
                resp.summary = if lines.is_empty() {
                    format!("No forum posts in {ws}")
                } else {
                    format!(
                        "Forum posts in {ws} ({}):\n{}",
                        posts.len(),
                        lines.join("\n")
                    )
                };
            }
            ("forum" | "forums", "create" | "post") => {
                let author_kind = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "author_kind")
                    .and_then(|kv| kv.value.parse::<AuthorKindCode>().ok())
                    .unwrap_or(AuthorKindCode::Agent);
                let post_kind = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "post_kind")
                    .and_then(|kv| kv.value.parse::<ForumPostKindCode>().ok())
                    .unwrap_or(ForumPostKindCode::Update);
                if author_kind == AuthorKindCode::Operator
                    || post_kind == ForumPostKindCode::OperatorDirective
                {
                    require_rules_admin(&identity)?;
                }
                let requested_ws = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "workspace_path")
                    .map(|kv| kv.value.trim())
                    .filter(|s| !s.is_empty());
                if let (Some(caller_ws), Some(req_ws)) = (canonical_ws_opt, requested_ws)
                    && req_ws != caller_ws
                    && author_kind != AuthorKindCode::Operator
                {
                    return Err(Status::permission_denied(
                        "cannot access another repository's forum from this workspace",
                    ));
                }
                let ws = requested_ws.unwrap_or(&canonical_ws).to_string();
                if ws.is_empty() {
                    return Err(Status::invalid_argument(
                        "forum.post requires workspace_path context",
                    ));
                }
                let topic_id = (!req.target_id.trim().is_empty())
                    .then(|| parse_uuid_arg(&req.target_id, "topic_id"))
                    .transpose()?;
                let topic_slug = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "topic_slug" || kv.key == "topic")
                    .map(|kv| kv.value.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!req.title.trim().is_empty()).then(|| req.title.clone()));
                let pinned =
                    parse_optional_bool_attr(&req.attributes, &["pinned"])?.unwrap_or(false);
                let harness =
                    HarnessKind::try_from(ctx.harness_kind).unwrap_or(HarnessKind::GenericMcp);
                let author_id = if !ctx.session_id.trim().is_empty() {
                    ctx.session_id.clone()
                } else if !ctx.pane_id.trim().is_empty() {
                    ctx.pane_id.clone()
                } else {
                    "agent".to_string()
                };
                let created = db
                    .create_forum_post(CreateForumPostInput {
                        topic_public_id: topic_id,
                        topic_slug,
                        workspace_path: ws,
                        author_kind: Some(author_kind),
                        author_id,
                        harness_kind: Some(harness),
                        post_kind: Some(post_kind),
                        body: req.body.clone(),
                        file_refs: req.file_refs.clone(),
                        pinned,
                        ..Default::default()
                    })
                    .await
                    .map_err(DaemonError::from)?;
                self.state.event_bus().publish(
                    identity.tenant_public_id.to_string(),
                    team_str,
                    "forum.post.created",
                    json!({
                        "id": created.public_id,
                        "topic_id": created.topic_public_id,
                        "topic_slug": created.topic_slug,
                        "workspace_path": created.workspace_path,
                        "author_kind": created.author_kind.as_str(),
                        "post_kind": created.post_kind.as_str(),
                        "pinned": created.pinned,
                    }),
                );
                resp.total_count = 1;
                resp.summary = format!(
                    "Posted {} to forum #{} ({})",
                    created.public_id, created.topic_slug, created.workspace_path
                );
            }
            ("dm" | "dms" | "direct_message" | "direct_messages", "send" | "create") => {
                let to_session_id = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "to_session_id" || kv.key == "to_session")
                    .map(|kv| kv.value.trim().to_string())
                    .filter(|s| !s.is_empty());
                let to_pane_id = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "to_pane_id" || kv.key == "to_pane")
                    .map(|kv| kv.value.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!req.target_id.trim().is_empty()).then(|| req.target_id.clone()));
                if to_session_id.is_none() && to_pane_id.is_none() {
                    return Err(Status::invalid_argument(
                        "dm.send requires to_session_id or to_pane_id (broadcast DMs are forbidden; use an intra-repo forum instead)",
                    ));
                }
                let to_workspace_path = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "to_workspace_path" || kv.key == "to_workspace")
                    .map(|kv| kv.value.trim().to_string())
                    .filter(|s| !s.is_empty());
                let author_kind = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "author_kind")
                    .and_then(|kv| kv.value.parse::<AuthorKindCode>().ok())
                    .unwrap_or(AuthorKindCode::Agent);
                let from_harness =
                    HarnessKind::try_from(ctx.harness_kind).unwrap_or(HarnessKind::GenericMcp);
                let from_session_id = if !ctx.session_id.trim().is_empty() {
                    ctx.session_id.clone()
                } else {
                    "agent".to_string()
                };
                let created = db
                    .send_direct_message(SendDirectMessageInput {
                        from_session_id,
                        from_pane_id: (!ctx.pane_id.trim().is_empty()).then(|| ctx.pane_id.clone()),
                        from_workspace_path: canonical_ws_opt.map(ToString::to_string),
                        from_harness: Some(from_harness),
                        author_kind: Some(author_kind),
                        to_session_id,
                        to_pane_id,
                        to_workspace_path,
                        subject: req.title.clone(),
                        body: req.body.clone(),
                    })
                    .await
                    .map_err(DaemonError::from)?;
                self.state.event_bus().publish(
                    identity.tenant_public_id.to_string(),
                    team_str,
                    "dm.created",
                    json!({
                        "id": created.public_id,
                        "from_session_id": created.from_session_id,
                        "to_session_id": created.to_session_id,
                        "to_pane_id": created.to_pane_id,
                        "cross_repo": created.cross_repo,
                    }),
                );
                resp.total_count = 1;
                resp.summary = format!(
                    "Sent unicast DM {} (cross_repo={})",
                    created.public_id, created.cross_repo
                );
            }
            ("dm" | "dms" | "direct_message" | "direct_messages", "list" | "inbox" | "get") => {
                let to_session_id = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "to_session_id" || kv.key == "session")
                    .map(|kv| kv.value.trim())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        (!ctx.session_id.trim().is_empty()).then_some(ctx.session_id.as_str())
                    });
                let to_pane_id = req
                    .attributes
                    .iter()
                    .find(|kv| kv.key == "to_pane_id" || kv.key == "pane")
                    .map(|kv| kv.value.trim())
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!ctx.pane_id.trim().is_empty()).then_some(ctx.pane_id.as_str()));
                let unread_only =
                    parse_optional_bool_attr(&req.attributes, &["unread_only"])?.unwrap_or(true);
                let dms = db
                    .list_direct_messages(
                        to_session_id,
                        to_pane_id,
                        unread_only,
                        i64::try_from(limit).unwrap_or(20),
                    )
                    .await
                    .map_err(DaemonError::from)?;
                resp.total_count = u32::try_from(dms.len()).unwrap_or(u32::MAX);
                let lines: Vec<String> = dms
                    .iter()
                    .map(|dm| {
                        let cross = if dm.cross_repo { "[cross-repo] " } else { "" };
                        let subj = if dm.subject.trim().is_empty() {
                            String::new()
                        } else {
                            format!("{}: ", dm.subject.trim())
                        };
                        format!(
                            "- {cross}[{}] from {}: {}{}",
                            dm.public_id, dm.from_session_id, subj, dm.body
                        )
                    })
                    .collect();
                resp.summary = if lines.is_empty() {
                    "No matching direct messages".to_string()
                } else {
                    format!("Direct messages ({}):\n{}", dms.len(), lines.join("\n"))
                };
            }
            ("dm" | "dms" | "direct_message" | "direct_messages", "ack" | "read") => {
                let dm_id = parse_uuid_arg(&req.target_id, "dm_id")?;
                let updated = db
                    .ack_direct_message(dm_id)
                    .await
                    .map_err(DaemonError::from)?;
                self.state.event_bus().publish(
                    identity.tenant_public_id.to_string(),
                    team_str,
                    "dm.acked",
                    json!({ "id": updated.public_id }),
                );
                resp.total_count = 1;
                resp.summary = format!("Acknowledged DM {}", updated.public_id);
            }
            ("status" | "modes", "get" | "list" | "status") => {
                let modes = self.state.modes();
                resp.total_count = 1;
                resp.summary = format!(
                    "Modes active: ea={}, tpm={}, dev={}",
                    modes.ea, modes.tpm, modes.dev
                );
            }
            ("status" | "modes", "update") => {
                let next_ea = parse_optional_bool_attr(&req.attributes, &["ea_enabled", "ea"])?;
                let next_tpm = parse_optional_bool_attr(&req.attributes, &["tpm_enabled", "tpm"])?;
                let next_dev = parse_optional_bool_attr(&req.attributes, &["dev_enabled", "dev"])?;
                let updated = self.state.update_modes(
                    next_ea,
                    next_tpm,
                    next_dev,
                    &identity.tenant_public_id.to_string(),
                );
                resp.total_count = 1;
                resp.summary = format!(
                    "Updated modes: ea={}, tpm={}, dev={}",
                    updated.ea, updated.tpm, updated.dev
                );
            }
            _ => {
                return Err(Status::invalid_argument(format!(
                    "unsupported universal action `{}.{}`",
                    req.resource, req.verb
                )));
            }
        }

        counter!("aa_daemon_grpc_requests_total", "rpc" => "UniversalAction").increment(1);
        Ok(Response::new(resp))
    }

    async fn mem0_compat(
        &self,
        request: Request<Mem0CompatRequest>,
    ) -> Result<Response<Mem0CompatResponse>, Status> {
        let identity = {
            let inner = request.get_ref();
            self.verify_request(&request, &inner.api_version, inner.context.as_ref())?
        };
        let req = request.into_inner();
        let op = req.operation.trim().to_ascii_lowercase();
        if op == "search" || op == "get_all" {
            require_read(&identity)?;
        } else {
            require_write(&identity)?;
        }

        let ctx = req.context.clone().unwrap_or_default();
        let tenant_hint = (!ctx.tenant_id.trim().is_empty()).then_some(ctx.tenant_id.as_str());
        let team_hint = (!ctx.team_id.trim().is_empty()).then_some(ctx.team_id.as_str());
        let db = self
            .state
            .scoped_db(&identity, tenant_hint)
            .await
            .map_err(Status::from)?;

        let out = self
            .state
            .execute_mem0_compat(
                &db,
                &identity.tenant_public_id.to_string(),
                team_hint.unwrap_or("default"),
                &req,
            )
            .await
            .map_err(Status::from)?;

        counter!("aa_daemon_grpc_requests_total", "rpc" => "Mem0Compat").increment(1);
        Ok(Response::new(out))
    }

    async fn evaluate_document(
        &self,
        request: Request<EvaluateDocumentRequest>,
    ) -> Result<Response<EvaluateDocumentResponse>, Status> {
        let identity = {
            let inner = request.get_ref();
            self.verify_request(&request, &inner.api_version, inner.context.as_ref())?
        };
        require_read(&identity)?;

        let req = request.into_inner();
        let ctx = req.context.clone().unwrap_or_default();
        let tenant_hint = (!ctx.tenant_id.trim().is_empty()).then_some(ctx.tenant_id.as_str());
        let team_hint = (!ctx.team_id.trim().is_empty()).then_some(ctx.team_id.as_str());
        let db = self
            .state
            .scoped_db(&identity, tenant_hint)
            .await
            .map_err(Status::from)?;

        if self.state.rule_matcher_generation() == 0 {
            let _ = self.state.reload_rule_matcher(&db).await;
        }

        let tenant_id = identity.tenant_public_id.to_string();
        let outcome = self
            .state
            .evaluate_document(EvaluateDocParams {
                tenant_id: &tenant_id,
                session_id: &ctx.session_id,
                file_path: &req.file_path,
                content: &req.content,
                cursor: req.cursor,
                include_hover: req.include_hover,
                include_code_actions: req.include_code_actions,
                check_doc_watches: req.check_doc_watches,
            })
            .await;

        if !outcome.diagnostics.is_empty()
            && let Some(first_diag) = outcome.diagnostics.first()
        {
            self.state.event_bus().publish_with_proto(
                identity.tenant_public_id.to_string(),
                team_hint.unwrap_or("default"),
                EventOrigin {
                    workspace_id: ctx.workspace_root.clone(),
                    session_id: ctx.session_id.clone(),
                    pane_id: ctx.pane_id.clone(),
                },
                "diagnostic.emitted",
                json!({ "file_path": req.file_path, "count": outcome.diagnostics.len() }),
                Some(assistant_event::Payload::Diagnostic(first_diag.clone())),
            );
        }

        counter!("aa_daemon_grpc_requests_total", "rpc" => "EvaluateDocument").increment(1);
        Ok(Response::new(EvaluateDocumentResponse {
            file_path: outcome.file_path,
            diagnostics: outcome.diagnostics,
            hover: outcome.hover,
            code_actions: outcome.code_actions,
            matched_rules: outcome.matched_rules,
            doc_watch_hits: outcome.doc_watch_hits,
            has_blocking_diagnostics: outcome.has_blocking_diagnostics,
            evaluation_ms: outcome.evaluation_ms,
        }))
    }

    async fn get_edge_snapshot(
        &self,
        request: Request<GetEdgeSnapshotRequest>,
    ) -> Result<Response<GetEdgeSnapshotResponse>, Status> {
        let identity = {
            let inner = request.get_ref();
            self.verify_request(&request, &inner.api_version, inner.context.as_ref())?
        };
        require_read(&identity)?;

        let req = request.into_inner();
        let ctx = req.context.clone().unwrap_or_default();
        let tenant_hint = (!ctx.tenant_id.trim().is_empty()).then_some(ctx.tenant_id.as_str());
        let team_hint = (!ctx.team_id.trim().is_empty()).then_some(ctx.team_id.as_str());
        let db = self
            .state
            .scoped_db(&identity, tenant_hint)
            .await
            .map_err(Status::from)?;

        let rules = db
            .list_arch_rules(None, true)
            .await
            .map_err(DaemonError::from)?;
        let watches = db.list_doc_watches(None).await.map_err(DaemonError::from)?;
        let generation = self
            .state
            .reload_rule_matcher(&db)
            .await
            .map_err(Status::from)?;

        let mem_limit = if req.memory_limit == 0 {
            25
        } else {
            usize::try_from(req.memory_limit).unwrap_or(25)
        };
        let recall = self
            .state
            .hybrid_recall_and_track(
                &db,
                &identity.tenant_public_id.to_string(),
                &ctx.session_id,
                HybridRecallQuery {
                    query_text: ctx.workspace_root.clone(),
                    workspace_path: (!ctx.workspace_root.is_empty())
                        .then(|| ctx.workspace_root.clone()),
                    modes: self.state.modes(),
                    limit: mem_limit,
                    ..Default::default()
                },
            )
            .await
            .map_err(Status::from)?;

        let act_limit = if req.activity_limit == 0 {
            25
        } else {
            usize::try_from(req.activity_limit).unwrap_or(25)
        };
        let recent_activities = self
            .state
            .pane_tracker()
            .list_active(&identity.tenant_public_id.to_string(), team_hint)
            .into_iter()
            .take(act_limit)
            .map(|p| p.to_proto(""))
            .collect();

        let active_packages = if req.include_packages {
            let all_pkgs = db
                .list_packages(None, None)
                .await
                .map_err(DaemonError::from)?;
            all_pkgs
                .iter()
                .filter(|p| {
                    matches!(
                        p.package_status,
                        PackageStatusCode::Candidate
                            | PackageStatusCode::Staging
                            | PackageStatusCode::Published
                    )
                })
                .map(aa_db::PackageRecord::to_proto)
                .collect()
        } else {
            Vec::new()
        };

        let active_handoffs = if req.include_handoffs {
            db.list_handoffs(None, true)
                .await
                .map_err(DaemonError::from)?
                .iter()
                .map(aa_db::HandoffRecord::to_proto)
                .collect()
        } else {
            Vec::new()
        };

        let board_workspaces: std::collections::HashMap<Uuid, String> = db
            .list_boards()
            .await
            .map_err(DaemonError::from)?
            .into_iter()
            .map(|b| (b.public_id, b.workspace_path))
            .collect();
        let open_tasks = db
            .list_tasks(TaskFilter::default())
            .await
            .map_err(DaemonError::from)?
            .into_iter()
            .filter(|t| {
                !matches!(
                    t.status_code,
                    TaskStatusCode::Done | TaskStatusCode::Cancelled
                )
            })
            .map(|t| {
                let ws = board_workspaces
                    .get(&t.board_public_id)
                    .map(String::as_str)
                    .unwrap_or("");
                t.to_proto(ws)
            })
            .collect();

        counter!("aa_daemon_grpc_requests_total", "rpc" => "GetEdgeSnapshot").increment(1);
        Ok(Response::new(GetEdgeSnapshotResponse {
            snapshot_unix_ms: crate::events::now_unix_ms(),
            generation,
            rules: rules.iter().map(aa_db::ArchRuleRecord::to_proto).collect(),
            doc_watches: watches
                .iter()
                .map(aa_db::DocWatchRecord::to_proto)
                .collect(),
            recent_activities,
            pinned_memories: recall
                .memories
                .iter()
                .map(RecalledMemory::to_proto)
                .collect(),
            active_packages,
            active_handoffs,
            open_tasks,
            active_diagnostics: Vec::new(),
        }))
    }

    async fn create_handoff(
        &self,
        request: Request<CreateHandoffRequest>,
    ) -> Result<Response<CreateHandoffResponse>, Status> {
        let identity = {
            let inner = request.get_ref();
            self.verify_request(&request, &inner.api_version, inner.context.as_ref())?
        };
        require_write(&identity)?;

        let req = request.into_inner();
        let ctx = req.context.clone().unwrap_or_default();
        let tenant_hint = (!ctx.tenant_id.trim().is_empty()).then_some(ctx.tenant_id.as_str());
        let team_hint = (!ctx.team_id.trim().is_empty()).then_some(ctx.team_id.as_str());
        let db = self
            .state
            .scoped_db(&identity, tenant_hint)
            .await
            .map_err(Status::from)?;

        let from_harness =
            HarnessKind::try_from(ctx.harness_kind).unwrap_or(HarnessKind::GenericMcp);
        let to_harness = (req.to_harness > 0)
            .then(|| HarnessKind::try_from(req.to_harness).ok())
            .flatten();
        let expires_at = (req.ttl_seconds > 0)
            .then(|| time::OffsetDateTime::now_utc() + time::Duration::seconds(req.ttl_seconds));

        let created = db
            .create_handoff(CreateHandoffInput {
                team_public_id: team_hint.and_then(|s| Uuid::parse_str(s).ok()),
                workspace_path: (!ctx.workspace_root.is_empty())
                    .then_some(ctx.workspace_root.clone()),
                from_session_id: if ctx.session_id.trim().is_empty() {
                    "session".to_string()
                } else {
                    ctx.session_id.clone()
                },
                to_session_id: (!req.to_session_id.is_empty()).then_some(req.to_session_id),
                from_pane_id: (!ctx.pane_id.is_empty()).then_some(ctx.pane_id.clone()),
                to_pane_id: (!req.to_pane_id.is_empty()).then_some(req.to_pane_id),
                from_harness: Some(from_harness),
                to_harness,
                title: req.title,
                summary: req.summary,
                open_files: req.open_files,
                next_steps: req.next_steps,
                blocker_notes: req.blocker_notes,
                task_ids: req.task_ids,
                memory_ids: req.memory_ids,
                expires_at,
                ..Default::default()
            })
            .await
            .map_err(DaemonError::from)?;

        let proto_rec = created.to_proto();
        self.state.event_bus().publish_with_proto(
            identity.tenant_public_id.to_string(),
            team_hint.unwrap_or("default"),
            EventOrigin {
                workspace_id: ctx.workspace_root,
                session_id: ctx.session_id,
                pane_id: ctx.pane_id,
            },
            "handoff.created",
            json!({ "id": created.public_id, "title": created.title }),
            Some(assistant_event::Payload::HandoffCreated(proto_rec.clone())),
        );

        counter!("aa_daemon_grpc_requests_total", "rpc" => "CreateHandoff").increment(1);
        Ok(Response::new(CreateHandoffResponse {
            handoff: Some(proto_rec),
        }))
    }

    async fn run_distillation(
        &self,
        request: Request<RunDistillationRequest>,
    ) -> Result<Response<RunDistillationResponse>, Status> {
        let identity = {
            let inner = request.get_ref();
            self.verify_request(&request, &inner.api_version, inner.context.as_ref())?
        };
        require_write(&identity)?;

        let req = request.into_inner();
        let ctx = req.context.clone().unwrap_or_default();
        let tenant_hint = (!ctx.tenant_id.trim().is_empty()).then_some(ctx.tenant_id.as_str());
        let team_hint = (!ctx.team_id.trim().is_empty()).then_some(ctx.team_id.as_str());
        let db = self
            .state
            .scoped_db(&identity, tenant_hint)
            .await
            .map_err(Status::from)?;

        let cfg = self.state.config_snapshot();
        let opts = DistillOptions {
            workspace_path: (!ctx.workspace_root.is_empty()).then_some(ctx.workspace_root.clone()),
            min_signal_count: if req.min_signal_count > 0 {
                req.min_signal_count
            } else {
                cfg.distill.min_signal_count
            },
            min_recall: (req.min_signal_count > 0).then_some(req.min_signal_count),
            min_sessions: (req.min_signal_count > 0).then_some(req.min_signal_count.min(2)),
            lookback_hours: if req.lookback_hours > 0 {
                req.lookback_hours
            } else {
                cfg.distill.lookback_hours
            },
            dry_run: req.dry_run,
            auto_propose_rules: req.auto_propose_rules,
            scope_filter: (req.scope_code > 0)
                .then(|| ScopeCode::try_from(req.scope_code as i16).ok())
                .flatten(),
            domain_filter: (req.domain_code > 0)
                .then(|| DomainCode::try_from(req.domain_code as i16).ok())
                .flatten(),
            min_confidence: cfg.distill.min_confidence,
        };

        let report = run_distillation(&db, &opts, self.state.sidecar_llm())
            .await
            .map_err(DaemonError::from)?;

        self.state.event_bus().publish(
            identity.tenant_public_id.to_string(),
            team_hint.unwrap_or("default"),
            "distill.completed",
            json!({
                "run_id": report.run_id,
                "examined_events": report.examined_events,
                "candidate_packages": report.candidate_packages.len(),
                "rule_proposals": report.rule_proposals.len(),
            }),
        );

        counter!("aa_daemon_grpc_requests_total", "rpc" => "RunDistillation").increment(1);
        Ok(Response::new(distillation_report_to_proto(&report)))
    }

    async fn import_memories(
        &self,
        request: Request<ImportMemoriesRequest>,
    ) -> Result<Response<ImportMemoriesResponse>, Status> {
        let identity = {
            let inner = request.get_ref();
            self.verify_request(&request, &inner.api_version, inner.context.as_ref())?
        };
        require_write(&identity)?;

        let req = request.into_inner();
        let ctx = req.context.clone().unwrap_or_default();
        let tenant_hint = (!ctx.tenant_id.trim().is_empty()).then_some(ctx.tenant_id.as_str());
        let team_hint = (!ctx.team_id.trim().is_empty()).then_some(ctx.team_id.as_str());
        let db = self
            .state
            .scoped_db(&identity, tenant_hint)
            .await
            .map_err(Status::from)?;

        let outcome = self
            .state
            .import_memory_entries(
                &db,
                &identity.tenant_public_id.to_string(),
                team_hint.unwrap_or("default"),
                req.dry_run,
                req.deduplicate,
                &req.items,
            )
            .await
            .map_err(Status::from)?;

        counter!("aa_daemon_grpc_requests_total", "rpc" => "ImportMemories").increment(1);
        Ok(Response::new(ImportMemoriesResponse {
            examined_count: outcome.examined_count,
            imported_count: outcome.imported_count,
            skipped_duplicate_count: outcome.skipped_duplicate_count,
            rejected_count: outcome.rejected_count,
            errors: outcome.errors,
            imported_memories: outcome.imported_memories,
        }))
    }

    type SubscribeEventsStream =
        Pin<Box<dyn Stream<Item = Result<AssistantEvent, Status>> + Send + 'static>>;

    async fn subscribe_events(
        &self,
        request: Request<SubscribeEventsRequest>,
    ) -> Result<Response<Self::SubscribeEventsStream>, Status> {
        let identity = {
            let inner = request.get_ref();
            self.verify_request(&request, &inner.api_version, inner.context.as_ref())?
        };
        require_read(&identity)?;

        let req = request.into_inner();
        let (replayed, mut rx) = self
            .state
            .event_bus()
            .subscribe_with_replay(&identity.tenant_public_id.to_string(), req.since_unix_ms);

        let (tx, stream_rx) = mpsc::channel(128);
        let tenant_id = identity.tenant_public_id.to_string();
        let mut shutdown_rx = self.state.subscribe_shutdown();

        tokio::spawn(async move {
            for ev in replayed {
                if let Some(proto_ev) = ev.to_proto_event()
                    && tx.send(Ok(proto_ev)).await.is_err()
                {
                    return;
                }
            }

            loop {
                tokio::select! {
                    _ = tx.closed() => break,
                    _ = shutdown_rx.changed() => break,
                    recv_res = rx.recv() => {
                        match recv_res {
                            Ok(ev) => {
                                if tenant_id != "system" && ev.tenant_id != tenant_id {
                                    continue;
                                }
                                if let Some(proto_ev) = ev.to_proto_event()
                                    && tx.send(Ok(proto_ev)).await.is_err()
                                {
                                    break;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                debug!(skipped, "SubscribeEvents subscriber lagged");
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        });

        counter!("aa_daemon_grpc_requests_total", "rpc" => "SubscribeEvents").increment(1);
        Ok(Response::new(Box::pin(ReceiverStream::new(stream_rx))))
    }
}

/// Tower wrapper adding `tonic::server::NamedService` onto `aa_auth::auth::AuthService`.
#[derive(Clone)]
struct NamedAuthService<S> {
    inner: aa_auth::auth::AuthService<S>,
}

impl<S: tonic::server::NamedService> tonic::server::NamedService for NamedAuthService<S> {
    const NAME: &'static str = S::NAME;
}

impl<S, B, ResBody> tower::Service<tonic::codegen::http::Request<B>> for NamedAuthService<S>
where
    S: tower::Service<
            tonic::codegen::http::Request<B>,
            Response = tonic::codegen::http::Response<ResBody>,
        > + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    B: Send + 'static,
    ResBody: Default + Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future =
        Pin<Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: tonic::codegen::http::Request<B>) -> Self::Future {
        self.inner.call(req)
    }
}

/// Bound gRPC socket address paired with listener task join handles.
pub type GrpcServerHandles = (
    std::net::SocketAddr,
    Vec<tokio::task::JoinHandle<Result<(), DaemonError>>>,
);

/// Builds the Tonic router wrapping `AssistantService` with `AuthLayer` alongside unauthenticated `tonic-health`.
pub fn spawn_grpc_servers(
    state: Arc<AppState>,
    grpc_addr: &str,
    unix_socket: Option<&Path>,
    tls_cert: Option<&Path>,
    tls_key: Option<&Path>,
    tls_ca: Option<&Path>,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<GrpcServerHandles, DaemonError> {
    let mut handles = Vec::new();
    let bind_addr: std::net::SocketAddr = grpc_addr.parse().map_err(|err| {
        DaemonError::InvalidInput(format!("invalid gRPC bind address `{grpc_addr}`: {err}"))
    })?;

    let tcp_listener = std::net::TcpListener::bind(bind_addr)?;
    tcp_listener.set_nonblocking(true)?;
    let tcp_listener = TcpListener::from_std(tcp_listener)?;
    let actual_addr = tcp_listener.local_addr()?;

    let (reporter, health_service) = health_reporter();
    let svc_impl = GrpcAssistantService::new(Arc::clone(&state));
    let auth_layer = state.authenticator().layer();
    let protected_svc = NamedAuthService {
        inner: ServiceBuilder::new()
            .layer(auth_layer.clone())
            .service(AssistantServiceServer::new(svc_impl.clone())),
    };

    let mut shutdown_tcp = shutdown_rx.clone();
    let shutdown_fut = async move {
        while !*shutdown_tcp.borrow() {
            if shutdown_tcp.changed().await.is_err() {
                break;
            }
        }
    };

    if let (Some(cert_path), Some(key_path)) = (tls_cert, tls_key) {
        let acceptor = build_tls_acceptor(cert_path, key_path, tls_ca)?;
        let (incoming, accept_handle) = spawn_tls_incoming(tcp_listener, acceptor);
        info!(addr = %actual_addr, tls = true, "starting Tonic gRPC server over rustls");

        let handle = tokio::spawn(async move {
            reporter
                .set_serving::<AssistantServiceServer<GrpcAssistantService>>()
                .await;
            let res = tonic::transport::Server::builder()
                .add_service(health_service)
                .add_service(protected_svc)
                .serve_with_incoming_shutdown(incoming, shutdown_fut)
                .await
                .map_err(|err| DaemonError::Internal(format!("gRPC TLS server error: {err}")));
            accept_handle.abort();
            res
        });
        handles.push(handle);
    } else {
        info!(addr = %actual_addr, tls = false, "starting Tonic gRPC server");
        let incoming = TcpListenerStream::new(tcp_listener);
        let handle = tokio::spawn(async move {
            reporter
                .set_serving::<AssistantServiceServer<GrpcAssistantService>>()
                .await;
            tonic::transport::Server::builder()
                .add_service(health_service)
                .add_service(protected_svc)
                .serve_with_incoming_shutdown(incoming, shutdown_fut)
                .await
                .map_err(|err| DaemonError::Internal(format!("gRPC TCP server error: {err}")))
        });
        handles.push(handle);
    }

    #[cfg(unix)]
    if let Some(sock_path) = unix_socket {
        if let Some(parent) = sock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        if sock_path.exists() {
            std::fs::remove_file(sock_path)?;
        }
        let uds = UnixListener::bind(sock_path)?;
        info!(path = %sock_path.display(), "starting Tonic gRPC Unix domain socket listener");
        let uds_stream = UnixListenerStream::new(uds);
        let (uds_reporter, uds_health_svc) = health_reporter();
        let protected_uds_svc = NamedAuthService {
            inner: ServiceBuilder::new()
                .layer(auth_layer)
                .service(AssistantServiceServer::new(svc_impl)),
        };
        let mut shutdown_uds = shutdown_rx;
        let uds_shutdown = async move {
            while !*shutdown_uds.borrow() {
                if shutdown_uds.changed().await.is_err() {
                    break;
                }
            }
        };
        let handle = tokio::spawn(async move {
            uds_reporter
                .set_serving::<AssistantServiceServer<GrpcAssistantService>>()
                .await;
            tonic::transport::Server::builder()
                .add_service(uds_health_svc)
                .add_service(protected_uds_svc)
                .serve_with_incoming_shutdown(uds_stream, uds_shutdown)
                .await
                .map_err(|err| DaemonError::Internal(format!("gRPC UDS server error: {err}")))
        });
        handles.push(handle);
    }

    #[cfg(not(unix))]
    {
        let _ = (auth_layer, svc_impl, shutdown_rx);
        if unix_socket.is_some() {
            return Err(DaemonError::InvalidInput(
                "gRPC Unix domain socket listener is only supported on Unix platforms; configure --grpc-bind TCP instead"
                    .to_string(),
            ));
        }
    }

    Ok((actual_addr, handles))
}

fn parse_uuid_arg(raw: &str, name: &str) -> Result<Uuid, Status> {
    Uuid::parse_str(raw.trim())
        .map_err(|_| Status::invalid_argument(format!("invalid {name} UUID `{}`", raw.trim())))
}

fn attr_or(attrs: &[proto::KeyValueEntry], key: &str, default_val: &str) -> String {
    attrs
        .iter()
        .find(|kv| kv.key == key)
        .map(|kv| kv.value.trim().to_string())
        .filter(|val| !val.is_empty())
        .unwrap_or_else(|| default_val.trim().to_string())
}

fn parse_optional_bool_attr(
    attrs: &[proto::KeyValueEntry],
    keys: &[&str],
) -> Result<Option<bool>, Status> {
    for key in keys {
        if let Some(entry) = attrs.iter().find(|kv| kv.key == *key) {
            let normalized = entry.value.trim().to_ascii_lowercase();
            let parsed = match normalized.as_str() {
                "true" | "1" | "yes" | "on" => true,
                "false" | "0" | "no" | "off" => false,
                "" => continue,
                other => {
                    return Err(Status::invalid_argument(format!(
                        "invalid boolean attribute `{key}` = `{other}`"
                    )));
                }
            };
            return Ok(Some(parsed));
        }
    }
    Ok(None)
}

impl GrpcAssistantService {
    #[allow(clippy::too_many_arguments)]
    async fn apply_package_decision(
        &self,
        db: &aa_db::ScopedDb,
        tenant_id: &str,
        team_str: &str,
        workspace_root: &str,
        pkg_id: Uuid,
        approve: bool,
        summary_out: &mut String,
    ) -> Result<Option<proto::SkillPackage>, Status> {
        if approve {
            let ws_root = if !workspace_root.trim().is_empty() {
                Path::new(workspace_root).to_path_buf()
            } else {
                std::env::current_dir().map_err(DaemonError::from)?
            };
            let outcome = approve_and_write_skill(db, &ws_root, pkg_id)
                .await
                .map_err(DaemonError::from)?;
            let proto_pkg = outcome.package.to_proto();
            self.state.event_bus().publish_with_proto(
                tenant_id,
                team_str,
                EventOrigin {
                    workspace_id: ws_root.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                "package.updated",
                json!({
                    "id": outcome.package.public_id,
                    "slug": outcome.package.slug,
                    "skill_file": outcome.skill_path,
                }),
                Some(assistant_event::Payload::PackageUpdated(proto_pkg.clone())),
            );
            *summary_out = format!(
                "Approved skill `{}` to {}",
                outcome.package.slug,
                outcome.skill_path.display()
            );
            Ok(Some(proto_pkg))
        } else {
            let kind = dismiss_candidate(db, pkg_id)
                .await
                .map_err(DaemonError::from)?;
            self.state.event_bus().publish(
                tenant_id,
                team_str,
                "package.updated",
                json!({ "id": pkg_id, "dismissed_kind": format!("{kind:?}") }),
            );
            *summary_out = format!("Dismissed {pkg_id}");
            Ok(None)
        }
    }
}

fn summarize_activity(req: &HandleHookRequest) -> String {
    if !req.tool_name.trim().is_empty() {
        if !req.active_file_path.trim().is_empty() {
            return format!("{} on {}", req.tool_name, req.active_file_path);
        }
        let summary_line = first_line_truncated(&req.tool_output_summary, 120);
        if !summary_line.is_empty() {
            return format!("{}: {}", req.tool_name, summary_line);
        }
        return format!("{} ({})", req.tool_name, req.hook_event);
    }
    let clean_prompt = crate::state::clean_prompt_for_title(&req.prompt_text);
    if !clean_prompt.is_empty() {
        return clean_prompt.replace('\n', " ").chars().take(120).collect();
    }
    let summary_line = first_line_truncated(&req.tool_output_summary, 120);
    if !summary_line.is_empty() {
        return summary_line;
    }
    req.hook_event.clone()
}

fn first_line_truncated(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .replace('\n', " ")
        .chars()
        .take(max_chars)
        .collect()
}

/// Builds the prompt-injection task list excluding the session's own auto-mirrored turn task.
fn filter_context_tasks(
    suggested: &[proto::TaskRecord],
    recall_open: &[TaskRecord],
    own_auto_id: Option<Uuid>,
    workspace_root: &str,
) -> Vec<proto::TaskRecord> {
    let own_str = own_auto_id.map(|id| id.to_string());
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for t in suggested {
        if own_str.as_deref() != Some(t.id.as_str()) && seen.insert(t.id.clone()) {
            out.push(t.clone());
        }
    }
    for t in recall_open {
        let id_str = t.public_id.to_string();
        if own_auto_id != Some(t.public_id) && seen.insert(id_str) {
            out.push(t.to_proto(workspace_root));
        }
    }
    out
}

fn render_context_block(
    memories: &[proto::MemoryRecord],
    handoffs: &[proto::HandoffRecord],
    tasks: &[proto::TaskRecord],
    graph_edges: &[aa_db::GraphEdgeHit],
    warnings: &[String],
    token_budget: u32,
) -> String {
    let mut parts = Vec::new();
    if !tasks.is_empty() {
        let task_lines: Vec<String> = tasks
            .iter()
            .take(3)
            .map(|t| format!("- [Task {}] {}", t.id, t.title))
            .collect();
        parts.push(format!("Active Tasks:\n{}", task_lines.join("\n")));
    }
    if !handoffs.is_empty() {
        let handoff_lines: Vec<String> = handoffs
            .iter()
            .take(2)
            .map(|h| format!("- [Handoff {}] {}: {}", h.id, h.title, h.summary))
            .collect();
        parts.push(format!("Pending Handoffs:\n{}", handoff_lines.join("\n")));
    }
    if !memories.is_empty() {
        let mem_lines: Vec<String> = memories
            .iter()
            .take(6)
            .map(|m| format!("- {}: {}", m.title, m.content))
            .collect();
        parts.push(format!("Relevant Memories:\n{}", mem_lines.join("\n")));
    }
    if !graph_edges.is_empty() {
        let edge_lines: Vec<String> = graph_edges
            .iter()
            .take(5)
            .map(|e| {
                format!(
                    "- [{}] {} --{}--> [{}] {}",
                    e.from_kind, e.from_name, e.relation, e.to_kind, e.to_name
                )
            })
            .collect();
        parts.push(format!("Code Graph:\n{}", edge_lines.join("\n")));
    }
    if !warnings.is_empty() {
        parts.push(format!("Warnings:\n- {}", warnings.join("\n- ")));
    }
    if parts.is_empty() {
        return String::new();
    }
    let body = format!(
        "<assistant_context>\n{}\n</assistant_context>",
        parts.join("\n\n")
    );
    truncate_to_budget(body, token_budget)
}

fn truncate_to_budget(text: String, token_budget: u32) -> String {
    if token_budget == 0 {
        return text;
    }
    let max_chars = usize::try_from(token_budget)
        .unwrap_or(2_000)
        .saturating_mul(MAX_INJECTED_CHARS_PER_TOKEN);
    if text.chars().count() <= max_chars {
        return text;
    }
    let mut truncated: String = text.chars().take(max_chars.saturating_sub(24)).collect();
    truncated.push_str("\n...</assistant_context>");
    truncated
}

async fn read_file_capped(workspace_root: &str, file_path: &str) -> Option<String> {
    let path = Path::new(file_path);
    let resolved = if path.is_absolute() || workspace_root.trim().is_empty() {
        path.to_path_buf()
    } else {
        Path::new(workspace_root).join(path)
    };
    let meta = tokio::fs::metadata(&resolved).await.ok()?;
    if !meta.is_file() || meta.len() > 262_144 {
        return None;
    }
    tokio::fs::read_to_string(&resolved).await.ok()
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

#[allow(clippy::too_many_arguments)]
async fn mirror_subagent_forum_post(
    db: &aa_db::ScopedDb,
    event_bus: &crate::events::LiveEventBus,
    team_id: &str,
    workspace_path: &str,
    agent_id: &str,
    harness: HarnessKind,
    post_kind: ForumPostKindCode,
    raw_body: &str,
    file_refs: &[String],
    auto_task_id: Option<Uuid>,
) {
    let ws = workspace_path.trim();
    let body = raw_body.trim();
    if ws.is_empty() || body.is_empty() {
        return;
    }
    let task_ids = auto_task_id
        .map(|id| vec![id.to_string()])
        .unwrap_or_default();
    if let Ok(post) = db
        .create_forum_post(CreateForumPostInput {
            topic_slug: Some("swarm".to_string()),
            topic_title: Some("Swarm Coordination".to_string()),
            workspace_path: ws.to_string(),
            author_kind: Some(AuthorKindCode::Subagent),
            author_id: agent_id.to_string(),
            harness_kind: Some(harness),
            post_kind: Some(post_kind),
            body: body.chars().take(1_200).collect(),
            file_refs: file_refs.to_vec(),
            task_ids,
            pinned: false,
            ..Default::default()
        })
        .await
    {
        event_bus.publish(
            db.scope().tenant_public_id.to_string(),
            team_id,
            "forum.post.created",
            json!({
                "id": post.public_id,
                "topic_id": post.topic_public_id,
                "topic_slug": post.topic_slug,
                "workspace_path": post.workspace_path,
                "author_kind": post.author_kind.as_str(),
                "post_kind": post.post_kind.as_str(),
            }),
        );
    }
}

/// Persists a subagent completion or crash-recovery handoff so the parent session
/// (and future sessions after compaction/restart) can see exactly what the subagent
/// finished and where it stopped.
#[allow(clippy::too_many_arguments)]
async fn persist_subagent_handoff(
    db: &aa_db::ScopedDb,
    event_bus: &crate::events::LiveEventBus,
    team_id: &str,
    ctx: &proto::RequestContext,
    canonical_ws: &str,
    parent_session_id: &str,
    harness: HarnessKind,
    rep: &crate::panes::SubagentReport,
) {
    let status_label = match rep.status {
        SubagentStatus::Completed => "completed",
        SubagentStatus::CrashedOrStalled => "died/stalled",
        SubagentStatus::Running => "running",
    };
    let title = format!(
        "Subagent {} ({}) {}",
        rep.agent_type, rep.agent_id, status_label
    );
    let summary = if !rep.stop_summary.is_empty() {
        rep.stop_summary.clone()
    } else if !rep.completed_actions.is_empty() {
        format!(
            "Completed {} action(s): {}",
            rep.completed_actions.len(),
            rep.completed_actions.join(" -> ")
        )
    } else if !rep.task_summary.is_empty() {
        format!("Started task: {} (0 completed actions)", rep.task_summary)
    } else {
        format!("Subagent {} {}", rep.agent_id, status_label)
    };
    let mut blocker_notes = Vec::new();
    if let Some(ref in_flight) = rep.in_flight_action {
        blocker_notes.push(format!(
            "Interrupted / likely undone (in-flight when stopped): {in_flight}"
        ));
    } else if rep.status == SubagentStatus::CrashedOrStalled {
        blocker_notes.push("Subagent stopped responding before emitting SubagentStop".to_string());
    }
    let next_steps = if rep.status == SubagentStatus::CrashedOrStalled {
        vec!["Review touched files and resume or retry the interrupted step".to_string()]
    } else {
        Vec::new()
    };
    let task_ids = rep
        .auto_task_id
        .map(|id| vec![id.to_string()])
        .unwrap_or_default();

    if let Ok(handoff) = db
        .create_handoff(CreateHandoffInput {
            scope_code: Some(ScopeCode::Workspace),
            workspace_path: if !canonical_ws.trim().is_empty() {
                Some(canonical_ws.trim().to_string())
            } else {
                (!ctx.workspace_root.trim().is_empty()).then(|| ctx.workspace_root.clone())
            },
            from_session_id: format!("{parent_session_id}::subagent::{}", rep.agent_id),
            to_session_id: Some(parent_session_id.to_string()),
            from_pane_id: Some(ctx.pane_id.clone()),
            from_harness: Some(harness),
            to_harness: Some(harness),
            title: title.clone(),
            summary: summary.clone(),
            open_files: rep.touched_files.clone(),
            next_steps,
            blocker_notes,
            task_ids,
            ..Default::default()
        })
        .await
    {
        event_bus.publish(
            db.scope().tenant_public_id.to_string(),
            team_id,
            "handoff.created",
            json!({
                "id": handoff.public_id,
                "title": title,
                "summary": summary,
                "from_session_id": handoff.from_session_id,
                "to_session_id": parent_session_id,
            }),
        );
    }
}

/// Returns the wire API version enforced across all server RPCs.
pub fn current_api_version() -> &'static str {
    SUPPORTED_API_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;
    use aa_auth::Authenticator;
    use aa_db::{DbConfig, connect_pool};
    use aa_migration::Migrator;
    use aa_protocol::config::{AssistantConfig, AuthMode, ModesConfig};
    use aa_protocol::flags::{FlagClient, FlagClientOptions};
    use sea_orm_migration::MigratorTrait;

    #[allow(clippy::too_many_arguments)]
    fn make_hook_req(
        workspace_root: &str,
        session_id: &str,
        pane_id: &str,
        hook_event: &str,
        prompt_text: &str,
        tool_name: &str,
        tool_output_summary: &str,
        changed_paths: Vec<String>,
        metadata: Vec<(&str, &str)>,
    ) -> Request<HandleHookRequest> {
        Request::new(HandleHookRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(proto::RequestContext {
                tenant_id: String::new(),
                team_id: "default".to_string(),
                workspace_id: String::new(),
                user_id: String::new(),
                session_id: session_id.to_string(),
                pane_id: pane_id.to_string(),
                harness_kind: HarnessKind::GeminiCli.as_i32(),
                workspace_root: workspace_root.to_string(),
                request_id: Uuid::new_v4().to_string(),
            }),
            hook_event: hook_event.to_string(),
            tool_name: tool_name.to_string(),
            prompt_text: prompt_text.to_string(),
            active_file_path: changed_paths.first().cloned().unwrap_or_default(),
            changed_paths,
            command_line: String::new(),
            tool_output_summary: tool_output_summary.to_string(),
            token_budget: 1_500,
            git_branch: "main".to_string(),
            timestamp_unix_ms: crate::events::now_unix_ms(),
            metadata: metadata
                .into_iter()
                .map(|(k, v)| proto::KeyValueEntry {
                    key: k.to_string(),
                    value: v.to_string(),
                })
                .collect(),
        })
    }

    #[tokio::test]
    async fn antigravity_swarm_pre_post_invocation_and_subagent_stop_isolation() {
        let mut db_cfg = DbConfig::new("sqlite::memory:");
        db_cfg.max_connections = 1;
        db_cfg.min_connections = 1;
        let pool = connect_pool(&db_cfg)
            .await
            .expect("connect sqlite::memory:");
        Migrator::up(&pool, None)
            .await
            .expect("apply migrations on sqlite");

        let mut cfg = AssistantConfig::default();
        cfg.auth.mode = AuthMode::Local;
        cfg.auth.default_tenant_slug = "default".to_string();
        cfg.auth.default_team_slug = "default".to_string();
        cfg.modes = ModesConfig {
            ea: true,
            tpm: true,
            dev: false,
        };
        cfg.llm.enabled = false;

        let auth = Arc::new(Authenticator::new(cfg.auth.clone()).unwrap());
        let local_id = auth.local_identity();
        let flags = Arc::new(
            FlagClient::new(FlagClientOptions {
                cache_path: None,
                ..Default::default()
            })
            .unwrap(),
        );
        let state = AppState::from_parts(cfg, pool.clone(), auth, flags, None, None)
            .await
            .expect("init AppState");
        let svc = GrpcAssistantService::new(Arc::clone(&state));
        let db = state.scoped_db(&local_id, None).await.unwrap();

        let ws = tempfile::TempDir::new().unwrap();
        let ws_path = ws.path().to_string_lossy().into_owned();

        // Seed a dirty doc watch to verify subagent Stop skips stop-nag.
        let _ = db
            .upsert_doc_watch(aa_db::UpsertDocWatchInput {
                workspace_path: Some(ws_path.clone()),
                title: "Guide parity".to_string(),
                doc_path: "docs/GUIDE.md".to_string(),
                watched_code_globs: vec!["src/**/*.rs".to_string()],
                severity_code: Some(SeverityCode::Error),
                ..Default::default()
            })
            .await
            .unwrap();

        // Coordinator PreInvocation creates its own task and saves an EA fact via directive.
        let mut coord_pre = make_hook_req(
            &ws_path,
            "coord-1",
            "orca-pane-1",
            "PreInvocation",
            "[[EA: fact | Coord Fact | Coordinator initialized]] Plan swarm",
            "",
            "",
            vec![],
            vec![("invocation_num", "0")],
        );
        coord_pre.extensions_mut().insert(local_id.clone());
        let _ = svc.handle_hook(coord_pre).await.unwrap();
        state.worker().flush().await.unwrap();

        let coord_task_id = state
            .auto_task_id_for_session(&local_id.tenant_public_id.to_string(), "coord-1")
            .expect("coordinator auto task created");

        // Swarm worker PreInvocation + PostToolUse + PostInvocation + Stop
        let mut worker_pre = make_hook_req(
            &ws_path,
            "worker-1",
            "orca-pane-1::subagent::worker-1",
            "PreInvocation",
            "[[TPM: lesson | debugging | Swarm Lesson | Worker fixed race]] Audit hooks",
            "",
            "",
            vec![],
            vec![
                ("parent_session_id", "coord-1"),
                ("agent_id", "worker-1"),
                ("agent_type", "fixer"),
                ("invocation_num", "0"),
            ],
        );
        worker_pre.extensions_mut().insert(local_id.clone());
        let _ = svc.handle_hook(worker_pre).await.unwrap();

        let worker_task_id = state
            .auto_task_id_for_session(&local_id.tenant_public_id.to_string(), "worker-1")
            .expect("worker auto task created");
        assert_ne!(coord_task_id, worker_task_id);

        let mut worker_tool = make_hook_req(
            &ws_path,
            "worker-1",
            "orca-pane-1::subagent::worker-1",
            "PostToolUse",
            "",
            "post_message",
            "Patched src/hook.rs",
            vec!["src/hook.rs".to_string()],
            vec![
                ("parent_session_id", "coord-1"),
                ("agent_id", "worker-1"),
                ("agent_type", "fixer"),
            ],
        );
        worker_tool.extensions_mut().insert(local_id.clone());
        let _ = svc.handle_hook(worker_tool).await.unwrap();

        let mut worker_post = make_hook_req(
            &ws_path,
            "worker-1",
            "orca-pane-1::subagent::worker-1",
            "PostInvocation",
            "",
            "",
            "Swarm worker finished patch cleanly",
            vec![],
            vec![
                ("parent_session_id", "coord-1"),
                ("agent_id", "worker-1"),
                ("agent_type", "fixer"),
            ],
        );
        worker_post.extensions_mut().insert(local_id.clone());
        let _ = svc.handle_hook(worker_post).await.unwrap();

        let mut worker_stop = make_hook_req(
            &ws_path,
            "worker-1",
            "orca-pane-1::subagent::worker-1",
            "Stop",
            "",
            "",
            "",
            vec![],
            vec![
                ("parent_session_id", "coord-1"),
                ("agent_id", "worker-1"),
                ("agent_type", "fixer"),
            ],
        );
        worker_stop.extensions_mut().insert(local_id.clone());
        let stop_resp = svc.handle_hook(worker_stop).await.unwrap().into_inner();
        assert!(stop_resp.allow, "subagent Stop must not trigger stop-nag");
        state.worker().flush().await.unwrap();

        // Worker task is Done while coordinator task remains InProgress.
        let coord_task = db.get_task(coord_task_id).await.unwrap();
        let worker_task = db.get_task(worker_task_id).await.unwrap();
        assert_eq!(coord_task.status_code, TaskStatusCode::InProgress);
        assert_eq!(worker_task.status_code, TaskStatusCode::Done);

        // Directives persisted via SidecarWorker from PreInvocation.
        let recall = db
            .hybrid_recall(&HybridRecallQuery {
                query_text: "Swarm Lesson".to_string(),
                modes: ModesConfig {
                    ea: true,
                    tpm: true,
                    dev: false,
                },
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            recall.memories.iter().any(|m| m.title == "Swarm Lesson"),
            "expected worker directive lesson persisted"
        );

        // DB handoff was persisted for worker-1.
        let handoffs = db.list_handoffs(None, true).await.unwrap();
        assert!(
            handoffs.iter().any(|h| {
                h.from_session_id == "coord-1::subagent::worker-1"
                    && h.to_session_id == "coord-1"
                    && h.summary.contains("Swarm worker finished patch cleanly")
            }),
            "expected subagent handoff in DB, got: {handoffs:?}"
        );

        // Swarm messaging tool output and stop summary mirrored into repo `swarm` forum topic.
        let swarm_posts = db
            .list_forum_posts(&ws_path, Some("swarm"), None, 10)
            .await
            .unwrap();
        assert!(
            swarm_posts
                .iter()
                .any(|p| p.body.contains("Patched src/hook.rs")),
            "expected post_message mirrored to swarm forum, got: {swarm_posts:?}"
        );
        assert!(
            swarm_posts
                .iter()
                .any(|p| p.body.contains("Swarm worker finished patch cleanly")),
            "expected worker stop summary mirrored to swarm forum, got: {swarm_posts:?}"
        );

        // Coordinator's next PostInvocation receives Subagent Progress / Crash Recovery block.
        let mut coord_post = make_hook_req(
            &ws_path,
            "coord-1",
            "orca-pane-1",
            "PostInvocation",
            "",
            "",
            "Checking worker status",
            vec![],
            vec![],
        );
        coord_post.extensions_mut().insert(local_id.clone());
        let coord_post_resp = svc.handle_hook(coord_post).await.unwrap().into_inner();
        assert!(
            coord_post_resp
                .injected_context
                .contains("Subagent Progress / Crash Recovery:"),
            "expected subagent report in coordinator PostInvocation, got: {}",
            coord_post_resp.injected_context
        );
        assert!(
            coord_post_resp
                .injected_context
                .contains("Swarm worker finished patch cleanly")
        );
        assert!(coord_post_resp.injected_context.contains("src/hook.rs"));

        state.shutdown().await;
        let _ = pool.close().await;
    }

    #[tokio::test]
    async fn cross_repo_isolation_forums_operator_directives_and_unicast_dms() {
        let mut db_cfg = DbConfig::new("sqlite::memory:");
        db_cfg.max_connections = 1;
        db_cfg.min_connections = 1;
        let pool = connect_pool(&db_cfg)
            .await
            .expect("connect sqlite::memory:");
        Migrator::up(&pool, None)
            .await
            .expect("apply migrations on sqlite");

        let mut cfg = AssistantConfig::default();
        cfg.auth.mode = AuthMode::Local;
        cfg.auth.default_tenant_slug = "default".to_string();
        cfg.auth.default_team_slug = "default".to_string();
        cfg.modes = ModesConfig {
            ea: true,
            tpm: true,
            dev: false,
        };
        cfg.llm.enabled = false;

        let auth = Arc::new(Authenticator::new(cfg.auth.clone()).unwrap());
        let local_id = auth.local_identity();
        let flags = Arc::new(
            FlagClient::new(FlagClientOptions {
                cache_path: None,
                ..Default::default()
            })
            .unwrap(),
        );
        let state = AppState::from_parts(cfg, pool.clone(), auth, flags, None, None)
            .await
            .expect("init AppState");
        let svc = GrpcAssistantService::new(Arc::clone(&state));
        let db = state.scoped_db(&local_id, None).await.unwrap();

        let repo_a = tempfile::TempDir::new().unwrap();
        let repo_b = tempfile::TempDir::new().unwrap();
        let ws_a = repo_a.path().to_string_lossy().into_owned();
        let ws_b = repo_b.path().to_string_lossy().into_owned();

        // Operator pins a directive in Repo A's forum.
        let _ = db
            .create_forum_post(CreateForumPostInput {
                topic_slug: Some("security".to_string()),
                workspace_path: ws_a.clone(),
                author_kind: Some(AuthorKindCode::Operator),
                author_id: "operator".to_string(),
                post_kind: Some(ForumPostKindCode::OperatorDirective),
                body: "Freeze secrets rotation in Repo A".to_string(),
                pinned: true,
                ..Default::default()
            })
            .await
            .unwrap();

        // UniversalAction rejects broadcast DM.
        let mut bad_dm = Request::new(UniversalActionRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(proto::RequestContext {
                session_id: "sess-a".to_string(),
                workspace_root: ws_a.clone(),
                harness_kind: HarnessKind::GeminiCli.as_i32(),
                ..Default::default()
            }),
            resource: "dm".to_string(),
            verb: "send".to_string(),
            body: "Broadcast attempt".to_string(),
            ..Default::default()
        });
        bad_dm.extensions_mut().insert(local_id.clone());
        let err = svc.universal_action(bad_dm).await.unwrap_err();
        assert_eq!(err.code(), tonic::Code::InvalidArgument);

        // UniversalAction sends unicast cross-repo DM from Repo A to sess-b in Repo B.
        let mut send_dm = Request::new(UniversalActionRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(proto::RequestContext {
                session_id: "sess-a".to_string(),
                workspace_root: ws_a.clone(),
                harness_kind: HarnessKind::GeminiCli.as_i32(),
                ..Default::default()
            }),
            resource: "dm".to_string(),
            verb: "send".to_string(),
            title: "API Contract".to_string(),
            body: "Ping me@secret.io when ready".to_string(),
            attributes: vec![
                proto::KeyValueEntry {
                    key: "to_session_id".to_string(),
                    value: "sess-b".to_string(),
                },
                proto::KeyValueEntry {
                    key: "to_workspace_path".to_string(),
                    value: ws_b.clone(),
                },
            ],
            ..Default::default()
        });
        send_dm.extensions_mut().insert(local_id.clone());
        let dm_res = svc.universal_action(send_dm).await.unwrap().into_inner();
        assert!(dm_res.summary.contains("cross_repo=true"));

        // Repo A sees pinned operator directive, NOT Repo B's DM.
        let mut hook_a = make_hook_req(
            &ws_a,
            "sess-a",
            "pane-a",
            "PreInvocation",
            "Start work",
            "",
            "",
            vec![],
            vec![("invocation_num", "0")],
        );
        hook_a.extensions_mut().insert(local_id.clone());
        let resp_a = svc.handle_hook(hook_a).await.unwrap().into_inner();
        assert!(resp_a.injected_context.contains("[OPERATOR PINNED]"));
        assert!(
            resp_a
                .injected_context
                .contains("Freeze secrets rotation in Repo A")
        );
        assert!(!resp_a.injected_context.contains("API Contract"));

        // Repo B receives sanitized cross-repo DM, NOT Repo A's forum directive.
        let mut hook_b = make_hook_req(
            &ws_b,
            "sess-b",
            "pane-b",
            "PreInvocation",
            "Check inbox",
            "",
            "",
            vec![],
            vec![("invocation_num", "0")],
        );
        hook_b.extensions_mut().insert(local_id.clone());
        let resp_b = svc.handle_hook(hook_b).await.unwrap().into_inner();
        assert!(resp_b.injected_context.contains("[cross-repo]"));
        assert!(resp_b.injected_context.contains("API Contract"));
        assert!(!resp_b.injected_context.contains("me@secret.io"));
        assert!(
            !resp_b
                .injected_context
                .contains("Freeze secrets rotation in Repo A")
        );

        // UniversalAction forum.post + forum.posts roundtrip in Repo A stays invisible to Repo B.
        let mut post_a = Request::new(UniversalActionRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(proto::RequestContext {
                session_id: "sess-a".to_string(),
                workspace_root: ws_a.clone(),
                harness_kind: HarnessKind::GeminiCli.as_i32(),
                ..Default::default()
            }),
            resource: "forum".to_string(),
            verb: "post".to_string(),
            body: "Design plan for Repo A".to_string(),
            attributes: vec![proto::KeyValueEntry {
                key: "topic_slug".to_string(),
                value: "plans".to_string(),
            }],
            ..Default::default()
        });
        post_a.extensions_mut().insert(local_id.clone());
        let _ = svc.universal_action(post_a).await.unwrap();

        let mut list_b = Request::new(UniversalActionRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(proto::RequestContext {
                session_id: "sess-b".to_string(),
                workspace_root: ws_b.clone(),
                harness_kind: HarnessKind::GeminiCli.as_i32(),
                ..Default::default()
            }),
            resource: "forum".to_string(),
            verb: "posts".to_string(),
            attributes: vec![proto::KeyValueEntry {
                key: "topic_slug".to_string(),
                value: "plans".to_string(),
            }],
            ..Default::default()
        });
        list_b.extensions_mut().insert(local_id.clone());
        let list_b_resp = svc.universal_action(list_b).await.unwrap().into_inner();
        assert_eq!(list_b_resp.total_count, 0);

        // Spoofing Repo A's workspace_path from a Repo B caller is denied.
        let mut spoof_b = Request::new(UniversalActionRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(proto::RequestContext {
                session_id: "sess-b".to_string(),
                workspace_root: ws_b.clone(),
                harness_kind: HarnessKind::GeminiCli.as_i32(),
                ..Default::default()
            }),
            resource: "forum".to_string(),
            verb: "posts".to_string(),
            attributes: vec![
                proto::KeyValueEntry {
                    key: "workspace_path".to_string(),
                    value: ws_a.clone(),
                },
                proto::KeyValueEntry {
                    key: "topic_slug".to_string(),
                    value: "plans".to_string(),
                },
            ],
            ..Default::default()
        });
        spoof_b.extensions_mut().insert(local_id.clone());
        let spoof_err = svc.universal_action(spoof_b).await.unwrap_err();
        assert_eq!(spoof_err.code(), tonic::Code::PermissionDenied);

        // Non-admin agent identity cannot spoof author_kind=operator or post_kind=operator_directive.
        let mut non_admin_id = local_id.clone();
        non_admin_id.scopes = std::collections::BTreeSet::from([
            aa_auth::SCOPE_ASSISTANT_READ.to_string(),
            aa_auth::SCOPE_ASSISTANT_WRITE.to_string(),
        ]);
        let mut op_spoof = Request::new(UniversalActionRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(proto::RequestContext {
                session_id: "sess-b".to_string(),
                workspace_root: ws_b.clone(),
                harness_kind: HarnessKind::GeminiCli.as_i32(),
                ..Default::default()
            }),
            resource: "forum".to_string(),
            verb: "post".to_string(),
            body: "Spoofed operator directive".to_string(),
            attributes: vec![
                proto::KeyValueEntry {
                    key: "topic_slug".to_string(),
                    value: "plans".to_string(),
                },
                proto::KeyValueEntry {
                    key: "author_kind".to_string(),
                    value: "operator".to_string(),
                },
                proto::KeyValueEntry {
                    key: "workspace_path".to_string(),
                    value: ws_a.clone(),
                },
            ],
            ..Default::default()
        });
        op_spoof.extensions_mut().insert(non_admin_id.clone());
        let op_spoof_err = svc.universal_action(op_spoof).await.unwrap_err();
        assert_eq!(op_spoof_err.code(), tonic::Code::PermissionDenied);

        let mut dir_spoof = Request::new(UniversalActionRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(proto::RequestContext {
                session_id: "sess-b".to_string(),
                workspace_root: ws_b.clone(),
                harness_kind: HarnessKind::GeminiCli.as_i32(),
                ..Default::default()
            }),
            resource: "forum".to_string(),
            verb: "post".to_string(),
            body: "Spoofed directive".to_string(),
            attributes: vec![
                proto::KeyValueEntry {
                    key: "topic_slug".to_string(),
                    value: "plans".to_string(),
                },
                proto::KeyValueEntry {
                    key: "post_kind".to_string(),
                    value: "operator_directive".to_string(),
                },
            ],
            ..Default::default()
        });
        dir_spoof.extensions_mut().insert(non_admin_id);
        let dir_spoof_err = svc.universal_action(dir_spoof).await.unwrap_err();
        assert_eq!(dir_spoof_err.code(), tonic::Code::PermissionDenied);

        state.shutdown().await;
        let _ = pool.close().await;
    }
}
