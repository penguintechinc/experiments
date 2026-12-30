//! Axum localhost WebUI, REST API bridge, WebSocket live event stream, and static SPA server.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aa_auth::AuthenticatedIdentity;
use aa_db::{
    CreateArchRuleInput, CreateBoardInput, CreateFactInput, CreateForumPostInput,
    CreateHandoffInput, CreateTaskInput, CreateTaskNoteInput, CreateTeamLessonInput,
    HybridRecallQuery, ScopedDb, SendDirectMessageInput, TaskFilter, UpdateTaskInput,
    UpsertForumTopicInput, UpsertPreferenceInput,
};
use aa_distiller::{DistillOptions, approve_and_write_skill, dismiss_candidate, run_distillation};
use aa_guardrails::validate_rule_pattern;
use aa_protocol::config::AuthMode;
use aa_protocol::enums::{
    AuthorKindCode, DomainCode, ForumPostKindCode, HarnessKind, LessonKindCode, NoteKindCode,
    ScopeCode, SeverityCode,
};
use aa_protocol::proto::assistant_event;
use aa_sync::{GhCliClient, sync_board};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use metrics::counter;
use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::net::TcpListener;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use tracing::{debug, info};
use uuid::Uuid;

use crate::dto::{
    BoardDto, DistillationReportDto, DocWatchDto, GraphEdgeDto, HandoffDto, MemoryDto,
    PaneActivityDto, RuleDto, RuleProposalDto, SkillPackageDto, TaskDto, TaskNoteDto, domain_slug,
    format_rfc3339, is_task_visible_on_board, lesson_kind_slug, parse_domain, parse_harness_name,
    parse_lesson_kind_with_tag, parse_note_kind, parse_priority, parse_scope, parse_severity,
    parse_task_status, scope_slug,
};
use crate::error::DaemonError;
use crate::events::EventOrigin;
use crate::state::AppState;
use crate::todo_plan::import_workspace_todo_plan;

const EXPECTED_EMBEDDING_DIMS: usize = 768;

/// Resolves the built WebUI asset directory from `AA_WEBUI_DIR`, workspace CWD, or executable sibling.
pub fn resolve_webui_dir() -> Option<PathBuf> {
    if let Ok(env_dir) = std::env::var("AA_WEBUI_DIR")
        && !env_dir.trim().is_empty()
    {
        let p = PathBuf::from(env_dir.trim());
        if p.is_dir() {
            return Some(p);
        }
    }

    let cwd_dist = PathBuf::from("server/webui/dist");
    if cwd_dist.is_dir() {
        return Some(cwd_dist);
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        let sibling = exe_dir.join("webui/dist");
        if sibling.is_dir() {
            return Some(sibling);
        }
    }

    None
}

/// Builds the Axum router serving `/api/v1/*`, `/ws`, and optional static SPA WebUI assets.
pub fn build_http_router(state: Arc<AppState>, webui_dir: Option<PathBuf>) -> Router {
    let api_router = Router::new()
        .route("/api/v1/health", get(get_health))
        .route("/api/v1/status", get(get_status))
        .route(
            "/api/v1/modes",
            get(get_modes).patch(update_modes).post(update_modes),
        )
        .route("/api/v1/boards", get(list_boards).post(create_board))
        .route("/api/v1/boards/{id}/sync", post(sync_board_handler))
        .route(
            "/api/v1/boards/{id}/import-todo-plan",
            post(import_board_todo_plan_handler),
        )
        .route("/api/v1/tasks", get(list_tasks).post(create_task))
        .route("/api/v1/tasks/{id}", patch(update_task).delete(delete_task))
        .route(
            "/api/v1/tasks/{id}/notes",
            get(list_task_notes).post(create_task_note),
        )
        .route("/api/v1/handoffs", get(list_handoffs).post(create_handoff))
        .route("/api/v1/handoffs/{id}/ack", post(ack_handoff))
        .route(
            "/api/v1/forums/topics",
            get(list_forum_topics).post(upsert_forum_topic),
        )
        .route(
            "/api/v1/forums/posts",
            get(list_forum_posts).post(create_forum_post),
        )
        .route(
            "/api/v1/dms",
            get(list_direct_messages).post(send_direct_message),
        )
        .route("/api/v1/dms/{id}/ack", post(ack_direct_message))
        .route("/api/v1/panes", get(list_panes))
        .route("/api/v1/activities", get(list_panes))
        .route("/api/v1/memories", get(list_memories).post(create_memory))
        .route("/api/v1/graph", get(get_code_graph))
        .route("/api/v1/graph/scan", post(scan_code_graph))
        .route("/api/v1/utcp", get(get_utcp_manual))
        .route("/api/v1/lessons", get(list_lessons).post(create_lesson))
        .route("/api/v1/rules", get(list_rules).post(create_rule))
        .route("/api/v1/skills", get(list_skills))
        .route("/api/v1/skills/{id}/approve", post(approve_skill))
        .route("/api/v1/skills/{id}/dismiss", post(dismiss_skill))
        .route("/api/v1/distill/run", post(run_distill_handler))
        .route("/ws", get(ws_upgrade_handler))
        .route(
            "/api/{*rest}",
            get(api_not_found)
                .post(api_not_found)
                .patch(api_not_found)
                .delete(api_not_found),
        )
        .with_state(state);

    let router = match webui_dir {
        Some(dir) => {
            let index_file = dir.join("index.html");
            let serve_dir = ServeDir::new(&dir).fallback(ServeFile::new(index_file));
            api_router.fallback_service(serve_dir)
        }
        None => api_router,
    };

    router.layer(
        CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any),
    )
}

/// Spawns the Axum localhost HTTP + WebSocket + WebUI listener task.
pub fn spawn_http_server(
    state: Arc<AppState>,
    http_addr: &str,
    webui_dir: Option<PathBuf>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<
    (
        std::net::SocketAddr,
        tokio::task::JoinHandle<Result<(), DaemonError>>,
    ),
    DaemonError,
> {
    let bind_addr: std::net::SocketAddr = http_addr.parse().map_err(|err| {
        DaemonError::InvalidInput(format!("invalid HTTP bind address `{http_addr}`: {err}"))
    })?;
    let std_listener = std::net::TcpListener::bind(bind_addr)?;
    std_listener.set_nonblocking(true)?;
    let listener = TcpListener::from_std(std_listener)?;
    let actual_addr = listener.local_addr()?;

    let router = build_http_router(state, webui_dir);
    info!(addr = %actual_addr, "starting Axum HTTP + WebSocket + WebUI server");

    let handle = tokio::spawn(async move {
        let shutdown_fut = async move {
            while !*shutdown_rx.borrow() {
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }
        };
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown_fut)
            .await
            .map_err(|err| DaemonError::Internal(format!("HTTP server error: {err}")))
    });

    Ok((actual_addr, handle))
}

async fn resolve_write_db(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(AuthenticatedIdentity, ScopedDb), DaemonError> {
    let identity = state.authenticate_http_headers(headers).await?;
    if !identity.can_write() {
        return Err(DaemonError::Forbidden(
            "caller lacks required assistant:write scope".to_string(),
        ));
    }
    let db = state.scoped_db(&identity, None).await?;
    Ok((identity, db))
}

async fn resolve_read_db(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(AuthenticatedIdentity, ScopedDb), DaemonError> {
    let identity = state.authenticate_http_headers(headers).await?;
    if !identity.can_read() {
        return Err(DaemonError::Forbidden(
            "caller lacks required assistant:read scope".to_string(),
        ));
    }
    let db = state.scoped_db(&identity, None).await?;
    Ok((identity, db))
}

async fn resolve_rules_admin_db(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(AuthenticatedIdentity, ScopedDb), DaemonError> {
    let identity = state.authenticate_http_headers(headers).await?;
    if !identity.can_admin_rules() {
        return Err(DaemonError::Forbidden(
            "caller lacks required assistant:rules:admin scope".to_string(),
        ));
    }
    let db = state.scoped_db(&identity, None).await?;
    Ok((identity, db))
}

fn parse_query_params(uri: &Uri) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(query) = uri.query() else {
        return out;
    };
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(percent_decode(k), percent_decode(v));
    }
    out
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b'+' => {
                out.push(b' ');
                idx += 1;
            }
            b'%' if idx + 2 < bytes.len() => {
                if let Ok(hex_str) = std::str::from_utf8(&bytes[idx + 1..idx + 3])
                    && let Ok(byte_val) = u8::from_str_radix(hex_str, 16)
                {
                    out.push(byte_val);
                    idx += 3;
                    continue;
                }
                out.push(bytes[idx]);
                idx += 1;
            }
            other => {
                out.push(other);
                idx += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn api_not_found() -> Response {
    DaemonError::NotFound("API endpoint not found".to_string()).into_response()
}

async fn get_health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let modes = state.modes();
    counter!("aa_daemon_http_requests_total", "endpoint" => "health").increment(1);
    Json(json!({
        "status": "ok",
        "ea_enabled": modes.ea,
        "tpm_enabled": modes.tpm,
        "dev_enabled": modes.dev,
        "version": env!("CARGO_PKG_VERSION"),
        "service": "aa-server",
        "uptime_seconds": state.uptime_seconds(),
    }))
}

async fn get_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let modes = state.modes();
    counter!("aa_daemon_http_requests_total", "endpoint" => "status").increment(1);
    Json(json!({
        "status": "ok",
        "ea_enabled": modes.ea,
        "tpm_enabled": modes.tpm,
        "dev_enabled": modes.dev,
    }))
}

async fn get_modes(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, DaemonError> {
    let identity = state.authenticate_http_headers(&headers).await?;
    if !identity.can_read() {
        return Err(DaemonError::Forbidden(
            "caller lacks required assistant:read scope".to_string(),
        ));
    }
    let modes = state.modes();
    let cfg = state.config_snapshot();
    let auth_mode = match cfg.auth.mode {
        AuthMode::Local => "local",
        AuthMode::Oidc => "oidc",
    };
    let team = identity
        .teams
        .first()
        .cloned()
        .unwrap_or_else(|| "default".to_string());
    Ok(Json(json!({
        "modes": { "ea": modes.ea, "tpm": modes.tpm, "dev": modes.dev },
        "ea_enabled": modes.ea,
        "tpm_enabled": modes.tpm,
        "dev_enabled": modes.dev,
        "auth_mode": auth_mode,
        "tenant": identity.tenant_public_id.to_string(),
        "team": team,
    })))
}

#[derive(Debug, Deserialize)]
struct UpdateModesRequest {
    ea: Option<bool>,
    tpm: Option<bool>,
    dev: Option<bool>,
    ea_enabled: Option<bool>,
    tpm_enabled: Option<bool>,
    dev_enabled: Option<bool>,
}

async fn update_modes(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<UpdateModesRequest>,
) -> Result<Json<Value>, DaemonError> {
    let identity = state.authenticate_http_headers(&headers).await?;
    if !identity.can_write() {
        return Err(DaemonError::Forbidden(
            "caller lacks required assistant:write scope".to_string(),
        ));
    }
    let next_ea = body.ea.or(body.ea_enabled);
    let next_tpm = body.tpm.or(body.tpm_enabled);
    let next_dev = body.dev.or(body.dev_enabled);
    let modes = state.update_modes(
        next_ea,
        next_tpm,
        next_dev,
        &identity.tenant_public_id.to_string(),
    );
    let cfg = state.config_snapshot();
    let auth_mode = match cfg.auth.mode {
        AuthMode::Local => "local",
        AuthMode::Oidc => "oidc",
    };
    let team = identity
        .teams
        .first()
        .cloned()
        .unwrap_or_else(|| "default".to_string());
    Ok(Json(json!({
        "modes": { "ea": modes.ea, "tpm": modes.tpm, "dev": modes.dev },
        "ea_enabled": modes.ea,
        "tpm_enabled": modes.tpm,
        "dev_enabled": modes.dev,
        "auth_mode": auth_mode,
        "tenant": identity.tenant_public_id.to_string(),
        "team": team,
    })))
}

async fn get_code_graph(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Value>, DaemonError> {
    let (_id, db) = resolve_read_db(&state, &headers).await?;
    let params = parse_query_params(&uri);
    let kind_filter = params
        .get("kind")
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty());
    let limit = params
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(200)
        .clamp(1, 500);
    let entities = db.list_entities(kind_filter, limit).await?;
    let edges = db.list_graph_edges(limit).await?;
    let mut by_kind: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for ent in &entities {
        *by_kind.entry(ent.kind.clone()).or_insert(0) += 1;
    }
    Ok(Json(json!({
        "entities": entities,
        "edges": edges,
        "counts": {
            "entities": entities.len(),
            "edges": edges.len(),
            "by_kind": by_kind,
        },
    })))
}

#[derive(Debug, Deserialize)]
struct ScanCodeGraphRequest {
    workspace_path: Option<String>,
}

async fn scan_code_graph(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<ScanCodeGraphRequest>,
) -> Result<Json<Value>, DaemonError> {
    let (_id, db) = resolve_write_db(&state, &headers).await?;
    let target = body
        .workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    if target.is_empty() {
        return Err(DaemonError::InvalidInput(
            "workspace_path is required to scan the DEV code graph".to_string(),
        ));
    }
    let report = crate::code_graph::scan_workspace_code_graph(&db, &target).await?;
    Ok(Json(json!({ "report": report })))
}

async fn get_utcp_manual(State(state): State<Arc<AppState>>) -> Json<Value> {
    let bind = state.config_snapshot().server.http_bind_addr;
    let base = format!("http://{bind}");
    Json(json!({
        "utcp_version": "1.0.0",
        "manual_version": env!("CARGO_PKG_VERSION"),
        "name": "agentic-assistant",
        "description": "Lightweight UTCP manual for Agentic Assistant (EA + TPM + DEV hybrid code graph).",
        "tools": [
            {
                "name": "aa.graph.get",
                "description": "Query top-level DEV code graph entities and relationships (crates, packages, libraries).",
                "inputs": { "type": "object", "properties": { "kind": { "type": "string" }, "limit": { "type": "integer" } } },
                "tool_call_template": { "call_template_type": "http", "http_method": "GET", "url": format!("{base}/api/v1/graph") }
            },
            {
                "name": "aa.graph.scan",
                "description": "Scan a workspace's top-level code structure and libraries into the DEV graph.",
                "inputs": { "type": "object", "properties": { "workspace_path": { "type": "string" } } },
                "tool_call_template": { "call_template_type": "http", "http_method": "POST", "url": format!("{base}/api/v1/graph/scan") }
            },
            {
                "name": "aa.memories.search",
                "description": "Hybrid pgvector + FTS search over EA preferences/facts, DEV library notes, and lessons.",
                "inputs": { "type": "object", "properties": { "q": { "type": "string" }, "limit": { "type": "integer" } } },
                "tool_call_template": { "call_template_type": "http", "http_method": "GET", "url": format!("{base}/api/v1/memories") }
            },
            {
                "name": "aa.tasks.list",
                "description": "List worktree-shared Kanban tasks (including 5m Done retention).",
                "inputs": { "type": "object", "properties": { "board_id": { "type": "string" }, "include_aged_done": { "type": "boolean" } } },
                "tool_call_template": { "call_template_type": "http", "http_method": "GET", "url": format!("{base}/api/v1/tasks") }
            },
            {
                "name": "aa.modes.update",
                "description": "Toggle EA, TPM, and DEV assistant modes independently.",
                "inputs": { "type": "object", "properties": { "ea_enabled": { "type": "boolean" }, "tpm_enabled": { "type": "boolean" }, "dev_enabled": { "type": "boolean" } } },
                "tool_call_template": { "call_template_type": "http", "http_method": "PATCH", "url": format!("{base}/api/v1/modes") }
            },
            {
                "name": "aa.forums.topics.list",
                "description": "List intra-repo forum topics for a canonical workspace_path.",
                "inputs": { "type": "object", "properties": { "workspace_path": { "type": "string" }, "limit": { "type": "integer" } }, "required": ["workspace_path"] },
                "tool_call_template": { "call_template_type": "http", "http_method": "GET", "url": format!("{base}/api/v1/forums/topics") }
            },
            {
                "name": "aa.forums.topics.upsert",
                "description": "Create or update an intra-repo forum topic (strictly scoped by workspace_path).",
                "inputs": { "type": "object", "properties": { "workspace_path": { "type": "string" }, "slug": { "type": "string" }, "title": { "type": "string" }, "description": { "type": "string" }, "pinned": { "type": "boolean" } }, "required": ["workspace_path", "slug"] },
                "tool_call_template": { "call_template_type": "http", "http_method": "POST", "url": format!("{base}/api/v1/forums/topics") }
            },
            {
                "name": "aa.forums.posts.list",
                "description": "Read intra-repo forum posts (pinned operator directives sort first).",
                "inputs": { "type": "object", "properties": { "workspace_path": { "type": "string" }, "topic_slug": { "type": "string" }, "topic_id": { "type": "string" }, "limit": { "type": "integer" } }, "required": ["workspace_path"] },
                "tool_call_template": { "call_template_type": "http", "http_method": "GET", "url": format!("{base}/api/v1/forums/posts") }
            },
            {
                "name": "aa.forums.posts.create",
                "description": "Post an intra-repo update, context note, plan, or operator directive to a forum topic.",
                "inputs": { "type": "object", "properties": { "workspace_path": { "type": "string" }, "topic_slug": { "type": "string" }, "topic_id": { "type": "string" }, "body": { "type": "string" }, "post_kind": { "type": "string" }, "author_kind": { "type": "string" }, "pinned": { "type": "boolean" } }, "required": ["workspace_path", "body"] },
                "tool_call_template": { "call_template_type": "http", "http_method": "POST", "url": format!("{base}/api/v1/forums/posts") }
            },
            {
                "name": "aa.dms.list",
                "description": "List unicast Direct Messages by recipient session/pane (or all for operator audit when omitted).",
                "inputs": { "type": "object", "properties": { "to_session_id": { "type": "string" }, "to_pane_id": { "type": "string" }, "unread_only": { "type": "boolean" }, "limit": { "type": "integer" } } },
                "tool_call_template": { "call_template_type": "http", "http_method": "GET", "url": format!("{base}/api/v1/dms") }
            },
            {
                "name": "aa.dms.send",
                "description": "Send a unicast Direct Message (intra-repo or inter-repo; broadcast rejected).",
                "inputs": { "type": "object", "properties": { "to_session_id": { "type": "string" }, "to_pane_id": { "type": "string" }, "to_workspace_path": { "type": "string" }, "from_session_id": { "type": "string" }, "from_workspace_path": { "type": "string" }, "subject": { "type": "string" }, "body": { "type": "string" }, "author_kind": { "type": "string" } }, "required": ["body"] },
                "tool_call_template": { "call_template_type": "http", "http_method": "POST", "url": format!("{base}/api/v1/dms") }
            },
            {
                "name": "aa.dms.ack",
                "description": "Acknowledge / mark a Direct Message as read.",
                "inputs": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] },
                "tool_call_template": { "call_template_type": "http", "http_method": "POST", "url": format!("{base}/api/v1/dms/{{id}}/ack") }
            }
        ]
    }))
}

async fn list_boards(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, DaemonError> {
    let (_id, db) = resolve_read_db(&state, &headers).await?;
    let boards = db.list_boards().await?;
    let dtos: Vec<BoardDto> = boards.iter().map(BoardDto::from).collect();
    Ok(Json(json!({ "boards": dtos })))
}

#[derive(Debug, Deserialize)]
struct CreateBoardPayload {
    name: String,
    workspace_path: Option<String>,
    repo: Option<String>,
    gh_org: Option<String>,
    gh_project_number: Option<i64>,
}

async fn create_board(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreateBoardPayload>,
) -> Result<Response, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    if body.name.trim().is_empty() {
        return Err(DaemonError::InvalidInput(
            "board name is required".to_string(),
        ));
    }
    let created = db
        .create_board(CreateBoardInput {
            name: body.name.trim().to_string(),
            workspace_path: body.workspace_path,
            repo: body.repo,
            gh_org: body.gh_org,
            gh_project_number: body.gh_project_number,
        })
        .await?;
    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
        "board.created",
        json!({ "id": created.public_id, "name": created.name }),
    );
    let dto = BoardDto::from(&created);
    Ok((StatusCode::CREATED, Json(json!({ "board": dto }))).into_response())
}

async fn sync_board_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(board_id): AxumPath<Uuid>,
) -> Result<Json<Value>, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    let board = db.get_board(board_id).await?;
    if board.gh_org.is_none() && board.repo.is_none() {
        return Err(DaemonError::NotImplemented(format!(
            "board {} has neither gh_org nor repo configured for GitHub Projects sync",
            board.public_id
        )));
    }
    let gh = GhCliClient::default();
    let report = sync_board(&db, board_id, &gh)
        .await
        .map_err(|err| DaemonError::Internal(format!("board sync failed: {err}")))?;
    let summary = format!(
        "Synced board `{}`: pulled={}, pushed={}, updated={}",
        board.name, report.pulled, report.pushed, report.updated
    );
    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
        "board.synced",
        json!({
            "board_id": board_id,
            "pulled": report.pulled,
            "pushed": report.pushed,
            "updated": report.updated,
        }),
    );
    Ok(Json(json!({
        "ok": true,
        "message": summary,
        "report": {
            "pulled": report.pulled,
            "pushed": report.pushed,
            "updated": report.updated,
            "summary": summary,
        }
    })))
}

#[derive(Debug, Default, Deserialize)]
struct ImportTodoPlanPayload {
    workspace_path: Option<String>,
}

async fn import_board_todo_plan_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(board_id): AxumPath<Uuid>,
    body: Option<Json<ImportTodoPlanPayload>>,
) -> Result<Json<Value>, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    let board = db.get_board(board_id).await?;
    let extra_ws = body.and_then(|j| j.0.workspace_path);

    let mut roots: Vec<PathBuf> = Vec::new();
    if !board.workspace_path.trim().is_empty() {
        roots.push(PathBuf::from(board.workspace_path.trim()));
    }
    if let Some(ref extra) = extra_ws
        && !extra.trim().is_empty()
    {
        roots.push(PathBuf::from(extra.trim()));
    }
    let root_refs: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
    let report = import_workspace_todo_plan(&db, &board, &root_refs).await?;

    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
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

    Ok(Json(json!({
        "ok": true,
        "report": report,
    })))
}

async fn list_tasks(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Value>, DaemonError> {
    let (_id, db) = resolve_read_db(&state, &headers).await?;
    let params = parse_query_params(&uri);
    let board_public_id = match params.get("board_id").filter(|s| !s.trim().is_empty()) {
        Some(raw) => Some(
            Uuid::parse_str(raw.trim())
                .map_err(|_| DaemonError::InvalidInput(format!("invalid board_id UUID `{raw}`")))?,
        ),
        None => None,
    };
    let status_code = params
        .get("status")
        .map(String::as_str)
        .and_then(parse_task_status);
    let assigned_to = params
        .get("assigned_to")
        .filter(|s| !s.trim().is_empty())
        .cloned();
    let include_aged_done = params.get("include_aged_done").is_some_and(|raw| {
        let norm = raw.trim().to_ascii_lowercase();
        norm == "true" || norm == "1" || norm == "yes"
    });

    let tasks = db
        .list_tasks(TaskFilter {
            board_public_id,
            status_code,
            assigned_to,
            ..Default::default()
        })
        .await?;
    let now = OffsetDateTime::now_utc();
    let done_retention_secs = state.config_snapshot().hooks.done_retention_secs;
    let dtos: Vec<TaskDto> = tasks
        .iter()
        .filter(|t| include_aged_done || is_task_visible_on_board(t, now, done_retention_secs))
        .map(|t| TaskDto::from_record_with_retention(t, now, done_retention_secs))
        .collect();
    Ok(Json(json!({
        "tasks": dtos,
        "done_retention_secs": done_retention_secs,
    })))
}

#[derive(Debug, Deserialize)]
struct CreateTaskPayload {
    board_id: Option<Uuid>,
    title: String,
    description: Option<String>,
    plan: Option<String>,
    status: Option<String>,
    priority: Option<String>,
    assigned_to: Option<String>,
    branch: Option<String>,
    touched_paths: Option<Vec<String>>,
    linked_files: Option<Vec<String>>,
}

async fn create_task(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreateTaskPayload>,
) -> Result<Response, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    if body.title.trim().is_empty() {
        return Err(DaemonError::InvalidInput(
            "task title is required".to_string(),
        ));
    }
    let board_id = match body.board_id {
        Some(bid) => bid,
        None => {
            let boards = db.list_boards().await?;
            match boards.first() {
                Some(b) => b.public_id,
                None => {
                    let created = db
                        .create_board(CreateBoardInput {
                            name: "Workspace".to_string(),
                            workspace_path: Some(".".to_string()),
                            ..Default::default()
                        })
                        .await?;
                    created.public_id
                }
            }
        }
    };
    let status_code = body.status.as_deref().and_then(parse_task_status);
    let priority_code = body.priority.as_deref().and_then(parse_priority);
    let touched = body.touched_paths.or(body.linked_files).unwrap_or_default();

    let created = db
        .create_task(CreateTaskInput {
            board_public_id: board_id,
            title: body.title.trim().to_string(),
            description: body.description,
            plan: body.plan,
            status_code,
            priority_code,
            domain_code: Some(DomainCode::Tpm),
            assigned_to: body.assigned_to,
            branch: body.branch,
            touched_paths: touched,
            ..Default::default()
        })
        .await?;
    state.note_task_status_change(&id.tenant_public_id.to_string(), &created);
    let proto_task = created.to_proto("");
    state.event_bus().publish_with_proto(
        id.tenant_public_id.to_string(),
        "default",
        EventOrigin::default(),
        "task.updated",
        json!({ "id": created.public_id, "title": created.title }),
        Some(assistant_event::Payload::TaskUpdated(proto_task)),
    );
    let done_retention_secs = state.config_snapshot().hooks.done_retention_secs;
    let dto = TaskDto::from_record_with_retention(
        &created,
        OffsetDateTime::now_utc(),
        done_retention_secs,
    );
    Ok((StatusCode::CREATED, Json(json!({ "task": dto }))).into_response())
}

fn deserialize_optional_nullable_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(deserializer)?))
}

#[derive(Debug, Default, Deserialize)]
struct UpdateTaskPayload {
    title: Option<String>,
    description: Option<String>,
    plan: Option<String>,
    status: Option<String>,
    priority: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable_string")]
    assigned_to: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable_string")]
    branch: Option<Option<String>>,
    touched_paths: Option<Vec<String>>,
}

async fn update_task(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(task_id): AxumPath<Uuid>,
    Json(body): Json<UpdateTaskPayload>,
) -> Result<Json<Value>, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    let status_code = match body.status {
        Some(ref raw) => Some(parse_task_status(raw).ok_or_else(|| {
            DaemonError::InvalidInput(format!("unsupported task status `{raw}`"))
        })?),
        None => None,
    };
    let priority_code = match body.priority {
        Some(ref raw) => Some(parse_priority(raw).ok_or_else(|| {
            DaemonError::InvalidInput(format!("unsupported task priority `{raw}`"))
        })?),
        None => None,
    };

    let (assigned_to, clear_assigned_to) = match body.assigned_to {
        Some(None) => (None, true),
        Some(Some(s)) if s.trim().is_empty() => (None, true),
        Some(Some(s)) => (Some(s.trim().to_string()), false),
        None => (None, false),
    };
    let (branch, clear_branch) = match body.branch {
        Some(None) => (None, true),
        Some(Some(s)) if s.trim().is_empty() => (None, true),
        Some(Some(s)) => (Some(s.trim().to_string()), false),
        None => (None, false),
    };

    let updated = state
        .update_task_with_clear(
            &db,
            task_id,
            UpdateTaskInput {
                title: body.title,
                description: body.description,
                plan: body.plan,
                status_code,
                priority_code,
                assigned_to,
                branch,
                touched_paths: body.touched_paths,
                ..Default::default()
            },
            clear_branch,
            clear_assigned_to,
        )
        .await?;

    state.note_task_status_change(&id.tenant_public_id.to_string(), &updated);
    let proto_task = updated.to_proto("");
    state.event_bus().publish_with_proto(
        id.tenant_public_id.to_string(),
        "default",
        EventOrigin::default(),
        "task.updated",
        json!({ "id": updated.public_id, "status_code": updated.status_code.as_i16() }),
        Some(assistant_event::Payload::TaskUpdated(proto_task)),
    );
    let done_retention_secs = state.config_snapshot().hooks.done_retention_secs;
    let dto = TaskDto::from_record_with_retention(
        &updated,
        OffsetDateTime::now_utc(),
        done_retention_secs,
    );
    Ok(Json(json!({ "task": dto })))
}

async fn delete_task(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(task_id): AxumPath<Uuid>,
) -> Result<StatusCode, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    db.delete_task(task_id).await?;
    state.clear_done_expiry(task_id);
    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
        "task.deleted",
        json!({ "id": task_id }),
    );
    Ok(StatusCode::NO_CONTENT)
}

async fn list_task_notes(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(task_id): AxumPath<Uuid>,
) -> Result<Json<Value>, DaemonError> {
    let (_id, db) = resolve_read_db(&state, &headers).await?;
    let notes = db.list_task_notes(task_id).await?;
    let dtos: Vec<TaskNoteDto> = notes.iter().map(TaskNoteDto::from).collect();
    Ok(Json(json!({ "notes": dtos })))
}

#[derive(Debug, Deserialize)]
struct CreateNotePayload {
    author: Option<String>,
    kind: Option<String>,
    content: String,
}

async fn create_task_note(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(task_id): AxumPath<Uuid>,
    Json(body): Json<CreateNotePayload>,
) -> Result<Response, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    if body.content.trim().is_empty() {
        return Err(DaemonError::InvalidInput(
            "note content is required".to_string(),
        ));
    }
    let kind_code = body
        .kind
        .as_deref()
        .and_then(parse_note_kind)
        .unwrap_or(NoteKindCode::Context);
    let created = db
        .create_task_note(CreateTaskNoteInput {
            task_public_id: task_id,
            author: body
                .author
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "webui".to_string()),
            kind_code: Some(kind_code),
            content: body.content.trim().to_string(),
        })
        .await?;
    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
        "task.note.created",
        json!({ "id": created.public_id, "task_id": task_id }),
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({ "note": TaskNoteDto::from(&created) })),
    )
        .into_response())
}

async fn list_handoffs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, DaemonError> {
    let (_id, db) = resolve_read_db(&state, &headers).await?;
    let items = db.list_handoffs(None, false).await?;
    let dtos: Vec<HandoffDto> = items.iter().map(HandoffDto::from).collect();
    Ok(Json(json!({ "handoffs": dtos })))
}

#[derive(Debug, Deserialize)]
struct CreateHandoffPayload {
    from_harness: Option<String>,
    to_harness: Option<String>,
    from_pane_id: Option<String>,
    to_pane_id: Option<String>,
    to_session_id: Option<String>,
    title: String,
    summary: String,
    open_files: Option<Vec<String>>,
    next_steps: Option<Vec<String>>,
    blocker_notes: Option<Vec<String>>,
    task_ids: Option<Vec<Uuid>>,
    memory_ids: Option<Vec<Uuid>>,
    ttl_seconds: Option<i64>,
}

async fn create_handoff(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreateHandoffPayload>,
) -> Result<Response, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    if body.title.trim().is_empty() || body.summary.trim().is_empty() {
        return Err(DaemonError::InvalidInput(
            "handoff title and summary are required".to_string(),
        ));
    }
    let from_harness = body
        .from_harness
        .as_deref()
        .and_then(parse_harness_name)
        .unwrap_or(HarnessKind::GenericMcp);
    let to_harness = body.to_harness.as_deref().and_then(parse_harness_name);
    let expires_at = body
        .ttl_seconds
        .filter(|&s| s > 0)
        .map(|s| OffsetDateTime::now_utc() + time::Duration::seconds(s));

    let created = db
        .create_handoff(CreateHandoffInput {
            from_session_id: "webui".to_string(),
            from_pane_id: Some(body.from_pane_id.unwrap_or_else(|| "webui".to_string())),
            to_pane_id: body.to_pane_id,
            to_session_id: body.to_session_id,
            from_harness: Some(from_harness),
            to_harness,
            title: body.title.trim().to_string(),
            summary: body.summary.trim().to_string(),
            open_files: body.open_files.unwrap_or_default(),
            next_steps: body.next_steps.unwrap_or_default(),
            blocker_notes: body.blocker_notes.unwrap_or_default(),
            task_ids: body
                .task_ids
                .unwrap_or_default()
                .into_iter()
                .map(|u| u.to_string())
                .collect(),
            memory_ids: body
                .memory_ids
                .unwrap_or_default()
                .into_iter()
                .map(|u| u.to_string())
                .collect(),
            expires_at,
            ..Default::default()
        })
        .await?;

    state.event_bus().publish_with_proto(
        id.tenant_public_id.to_string(),
        "default",
        EventOrigin::default(),
        "handoff.created",
        json!({ "id": created.public_id, "title": created.title }),
        Some(assistant_event::Payload::HandoffCreated(created.to_proto())),
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({ "handoff": HandoffDto::from(&created) })),
    )
        .into_response())
}

#[derive(Debug, Default, Deserialize)]
struct AckHandoffPayload {
    action: Option<String>,
    claimed_by: Option<String>,
}

async fn ack_handoff(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(handoff_id): AxumPath<Uuid>,
    body: Option<Json<AckHandoffPayload>>,
) -> Result<Json<Value>, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    let payload = body.map(|j| j.0).unwrap_or_default();
    let action = payload.action.as_deref().unwrap_or("ack");
    let updated = state
        .ack_or_claim_handoff(
            &db,
            &id.tenant_public_id.to_string(),
            "default",
            handoff_id,
            action,
            payload.claimed_by,
        )
        .await?;
    Ok(Json(json!({ "handoff": HandoffDto::from(&updated) })))
}

async fn list_forum_topics(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Value>, DaemonError> {
    let (_id, db) = resolve_read_db(&state, &headers).await?;
    let params = parse_query_params(&uri);
    let ws = params
        .get("workspace_path")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DaemonError::InvalidInput("workspace_path query parameter is required".to_string())
        })?;
    let limit = params
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, 200);
    let topics = db.list_forum_topics(&ws, limit).await?;
    Ok(Json(json!({ "topics": topics })))
}

#[derive(Debug, Deserialize)]
struct UpsertForumTopicPayload {
    board_id: Option<Uuid>,
    workspace_path: String,
    slug: String,
    title: Option<String>,
    description: Option<String>,
    pinned: Option<bool>,
    created_by: Option<String>,
    linked_task_ids: Option<Vec<String>>,
    linked_memory_ids: Option<Vec<String>>,
}

async fn upsert_forum_topic(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<UpsertForumTopicPayload>,
) -> Result<Response, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    let topic = db
        .upsert_forum_topic(UpsertForumTopicInput {
            board_public_id: body.board_id,
            workspace_path: body.workspace_path,
            slug: body.slug,
            title: body.title.unwrap_or_default(),
            description: body.description.unwrap_or_default(),
            pinned: body.pinned.unwrap_or(false),
            created_by: body.created_by.unwrap_or_else(|| "operator".to_string()),
            linked_task_ids: body.linked_task_ids.unwrap_or_default(),
            linked_memory_ids: body.linked_memory_ids.unwrap_or_default(),
        })
        .await?;
    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
        "forum.topic.updated",
        json!({
            "id": topic.public_id,
            "slug": topic.slug,
            "workspace_path": topic.workspace_path,
            "pinned": topic.pinned,
        }),
    );
    Ok((StatusCode::CREATED, Json(json!({ "topic": topic }))).into_response())
}

async fn list_forum_posts(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Value>, DaemonError> {
    let (_id, db) = resolve_read_db(&state, &headers).await?;
    let params = parse_query_params(&uri);
    let ws = params
        .get("workspace_path")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DaemonError::InvalidInput("workspace_path query parameter is required".to_string())
        })?;
    let topic_slug = params
        .get("topic_slug")
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty());
    let topic_id = match params.get("topic_id").filter(|s| !s.trim().is_empty()) {
        Some(raw) => Some(
            Uuid::parse_str(raw.trim())
                .map_err(|_| DaemonError::InvalidInput(format!("invalid topic_id UUID `{raw}`")))?,
        ),
        None => None,
    };
    let limit = params
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, 200);
    let posts = db
        .list_forum_posts(&ws, topic_slug, topic_id, limit)
        .await?;
    Ok(Json(json!({ "posts": posts })))
}

#[derive(Debug, Deserialize)]
struct CreateForumPostPayload {
    topic_id: Option<Uuid>,
    topic_slug: Option<String>,
    topic_title: Option<String>,
    workspace_path: String,
    author_kind: Option<String>,
    author_id: Option<String>,
    harness: Option<String>,
    post_kind: Option<String>,
    body: String,
    file_refs: Option<Vec<String>>,
    task_ids: Option<Vec<String>>,
    memory_ids: Option<Vec<String>>,
    pinned: Option<bool>,
}

async fn create_forum_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreateForumPostPayload>,
) -> Result<Response, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    let author_kind = body
        .author_kind
        .as_deref()
        .and_then(|s| s.parse::<AuthorKindCode>().ok())
        .unwrap_or(AuthorKindCode::Operator);
    let post_kind = body
        .post_kind
        .as_deref()
        .and_then(|s| s.parse::<ForumPostKindCode>().ok())
        .unwrap_or(if author_kind == AuthorKindCode::Operator {
            ForumPostKindCode::OperatorDirective
        } else {
            ForumPostKindCode::Update
        });
    let harness_kind = body
        .harness
        .as_deref()
        .and_then(parse_harness_name)
        .unwrap_or(HarnessKind::GenericMcp);
    let post = db
        .create_forum_post(CreateForumPostInput {
            topic_public_id: body.topic_id,
            topic_slug: body.topic_slug,
            topic_title: body.topic_title,
            workspace_path: body.workspace_path,
            author_kind: Some(author_kind),
            author_id: body.author_id.unwrap_or_else(|| "operator".to_string()),
            harness_kind: Some(harness_kind),
            post_kind: Some(post_kind),
            body: body.body,
            file_refs: body.file_refs.unwrap_or_default(),
            task_ids: body.task_ids.unwrap_or_default(),
            memory_ids: body.memory_ids.unwrap_or_default(),
            pinned: body.pinned.unwrap_or(false),
        })
        .await?;
    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
        "forum.post.created",
        json!({
            "id": post.public_id,
            "topic_id": post.topic_public_id,
            "topic_slug": post.topic_slug,
            "workspace_path": post.workspace_path,
            "author_kind": post.author_kind.as_str(),
            "post_kind": post.post_kind.as_str(),
            "pinned": post.pinned,
        }),
    );
    Ok((StatusCode::CREATED, Json(json!({ "post": post }))).into_response())
}

async fn list_direct_messages(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Value>, DaemonError> {
    let (_id, db) = resolve_read_db(&state, &headers).await?;
    let params = parse_query_params(&uri);
    let to_session_id = params
        .get("to_session_id")
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty());
    let to_pane_id = params
        .get("to_pane_id")
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty());
    let unread_only = params.get("unread_only").is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "true" | "1" | "yes"
        )
    });
    let limit = params
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, 200);
    let messages = db
        .list_direct_messages(to_session_id, to_pane_id, unread_only, limit)
        .await?;
    Ok(Json(json!({ "messages": messages })))
}

#[derive(Debug, Deserialize)]
struct SendDirectMessagePayload {
    from_session_id: Option<String>,
    from_pane_id: Option<String>,
    from_workspace_path: Option<String>,
    from_harness: Option<String>,
    author_kind: Option<String>,
    to_session_id: Option<String>,
    to_pane_id: Option<String>,
    to_workspace_path: Option<String>,
    subject: Option<String>,
    body: String,
}

async fn send_direct_message(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<SendDirectMessagePayload>,
) -> Result<Response, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    let author_kind = body
        .author_kind
        .as_deref()
        .and_then(|s| s.parse::<AuthorKindCode>().ok())
        .unwrap_or(AuthorKindCode::Operator);
    let from_harness = body
        .from_harness
        .as_deref()
        .and_then(parse_harness_name)
        .unwrap_or(HarnessKind::GenericMcp);
    let message = db
        .send_direct_message(SendDirectMessageInput {
            from_session_id: body
                .from_session_id
                .unwrap_or_else(|| "operator".to_string()),
            from_pane_id: body.from_pane_id,
            from_workspace_path: body.from_workspace_path,
            from_harness: Some(from_harness),
            author_kind: Some(author_kind),
            to_session_id: body.to_session_id,
            to_pane_id: body.to_pane_id,
            to_workspace_path: body.to_workspace_path,
            subject: body.subject.unwrap_or_default(),
            body: body.body,
        })
        .await?;
    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
        "dm.created",
        json!({
            "id": message.public_id,
            "from_session_id": message.from_session_id,
            "to_session_id": message.to_session_id,
            "to_pane_id": message.to_pane_id,
            "cross_repo": message.cross_repo,
        }),
    );
    Ok((StatusCode::CREATED, Json(json!({ "message": message }))).into_response())
}

async fn ack_direct_message(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(dm_id): AxumPath<Uuid>,
) -> Result<Json<Value>, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    let message = db.ack_direct_message(dm_id).await?;
    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
        "dm.acked",
        json!({ "id": message.public_id }),
    );
    Ok(Json(json!({ "message": message })))
}

async fn list_panes(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, DaemonError> {
    let identity = state.authenticate_http_headers(&headers).await?;
    if !identity.can_read() {
        return Err(DaemonError::Forbidden(
            "caller lacks required assistant:read scope".to_string(),
        ));
    }
    let active = state
        .pane_tracker()
        .list_active(&identity.tenant_public_id.to_string(), None);
    let dtos: Vec<PaneActivityDto> = active.iter().map(PaneActivityDto::from).collect();
    Ok(Json(json!({ "activities": dtos })))
}

async fn list_memories(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Value>, DaemonError> {
    let (id, db) = resolve_read_db(&state, &headers).await?;
    let params = parse_query_params(&uri);
    let scope_filter = params
        .get("scope")
        .map(String::as_str)
        .and_then(parse_scope);
    let kind_param = params.get("kind").map(String::as_str);
    let q_trimmed = params.get("q").map(String::as_str).unwrap_or("").trim();

    if q_trimmed.is_empty() {
        let memories = state
            .list_memories_raw(&db, kind_param, scope_filter, 100)
            .await?;
        let edges = state.list_graph_edges_raw(&db, 100).await?;
        Ok(Json(json!({ "memories": memories, "edges": edges })))
    } else {
        let recall = state
            .hybrid_recall_and_track(
                &db,
                &id.tenant_public_id.to_string(),
                "webui",
                HybridRecallQuery {
                    query_text: q_trimmed.to_string(),
                    modes: state.modes(),
                    scope_filter,
                    limit: 50,
                    ..Default::default()
                },
            )
            .await?;
        let kind_filter = kind_param
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all");
        let memories: Vec<MemoryDto> = recall
            .memories
            .iter()
            .filter(|m| {
                kind_filter.as_ref().is_none_or(|k| {
                    let dto_kind = match m.kind {
                        aa_db::MemoryKind::Preference => "preference",
                        aa_db::MemoryKind::Fact => "fact",
                        aa_db::MemoryKind::TeamLesson => "lesson",
                        aa_db::MemoryKind::ArchRule => "rule",
                    };
                    dto_kind == *k
                        || (k == "preferences" && dto_kind == "preference")
                        || (k == "facts" && dto_kind == "fact")
                        || (k == "lessons" && dto_kind == "lesson")
                        || lesson_kind_slug(m.lesson_kind, &m.tags) == *k
                })
            })
            .map(MemoryDto::from)
            .collect();
        let edges: Vec<GraphEdgeDto> = recall.graph_edges.iter().map(GraphEdgeDto::from).collect();
        Ok(Json(json!({ "memories": memories, "edges": edges })))
    }
}

#[derive(Debug, Deserialize)]
struct CreateMemoryPayload {
    kind: Option<String>,
    scope: Option<String>,
    domain: Option<String>,
    key: Option<String>,
    title: String,
    content: String,
    tags: Option<Vec<String>>,
    file_refs: Option<Vec<String>>,
    embedding: Option<Vec<f32>>,
}

async fn create_memory(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreateMemoryPayload>,
) -> Result<Response, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    if body.title.trim().is_empty() || body.content.trim().is_empty() {
        return Err(DaemonError::InvalidInput(
            "memory title and content are required".to_string(),
        ));
    }
    let embedding = match body.embedding {
        Some(vec) if vec.len() == EXPECTED_EMBEDDING_DIMS => Some(vec),
        Some(vec) => {
            return Err(DaemonError::InvalidInput(format!(
                "expected {EXPECTED_EMBEDDING_DIMS}-dim embedding, got {}",
                vec.len()
            )));
        }
        None => {
            state
                .try_embed_non_fatal(&format!("{}\n{}", body.title, body.content))
                .await
        }
    };

    let scope_code = body
        .scope
        .as_deref()
        .and_then(parse_scope)
        .unwrap_or(ScopeCode::Workspace);
    let domain_code = body
        .domain
        .as_deref()
        .and_then(parse_domain)
        .unwrap_or(DomainCode::Ea);
    let kind_norm = body
        .kind
        .as_deref()
        .unwrap_or("fact")
        .trim()
        .to_ascii_lowercase();

    let dto = match kind_norm.as_str() {
        "preference" | "preferences" => {
            let key = body
                .key
                .filter(|k| !k.trim().is_empty())
                .unwrap_or_else(|| body.title.trim().to_ascii_lowercase());
            let out = db
                .upsert_preference(UpsertPreferenceInput {
                    scope_code: Some(scope_code),
                    domain_code: Some(domain_code),
                    key,
                    title: body.title.trim().to_string(),
                    content: body.content.trim().to_string(),
                    embedding,
                    ..Default::default()
                })
                .await?;
            MemoryDto {
                id: out.record.public_id,
                scope: scope_slug(out.record.scope_code).to_string(),
                scope_code: out.record.scope_code.as_i16(),
                domain: domain_slug(out.record.domain_code).to_string(),
                domain_code: out.record.domain_code.as_i16(),
                status: "active".to_string(),
                kind: "preference".to_string(),
                title: out.record.title,
                content: out.record.content,
                tags: Vec::new(),
                file_refs: Vec::new(),
                recall_count: out.record.recall_count,
                relevance_score: None,
                sanitized: false,
                created_at: format_rfc3339(out.record.created_at),
                updated_at: format_rfc3339(out.record.updated_at),
            }
        }
        "lesson" | "worked_well" | "anti_pattern" | "debugging" | "architecture" | "security"
        | "convention" | "workflow" => {
            let (lkind, extra_tag) = parse_lesson_kind_with_tag(&kind_norm)
                .unwrap_or((LessonKindCode::Convention, None));
            let mut tags = body.tags.unwrap_or_default();
            if let Some(t) = extra_tag
                && !tags.iter().any(|existing| existing == t)
            {
                tags.push(t.to_string());
            }
            let out = db
                .create_team_lesson(CreateTeamLessonInput {
                    scope_code: Some(scope_code),
                    domain_code: Some(DomainCode::Tpm),
                    lesson_kind: Some(lkind),
                    title: body.title.trim().to_string(),
                    content: body.content.trim().to_string(),
                    tags,
                    file_refs: body.file_refs.unwrap_or_default(),
                    embedding,
                    ..Default::default()
                })
                .await?;
            MemoryDto {
                id: out.record.public_id,
                scope: scope_slug(out.record.scope_code).to_string(),
                scope_code: out.record.scope_code.as_i16(),
                domain: domain_slug(out.record.domain_code).to_string(),
                domain_code: out.record.domain_code.as_i16(),
                status: "active".to_string(),
                kind: lesson_kind_slug(out.record.lesson_kind, &out.record.tags).to_string(),
                title: out.record.title,
                content: out.record.content,
                tags: out.record.tags,
                file_refs: out.record.file_refs,
                recall_count: out.record.recall_count,
                relevance_score: None,
                sanitized: false,
                created_at: format_rfc3339(out.record.created_at),
                updated_at: format_rfc3339(out.record.updated_at),
            }
        }
        _ => {
            let out = db
                .create_fact(CreateFactInput {
                    scope_code: Some(scope_code),
                    domain_code: Some(domain_code),
                    key: body.key,
                    title: body.title.trim().to_string(),
                    content: body.content.trim().to_string(),
                    tags: body.tags.unwrap_or_default(),
                    file_refs: body.file_refs.unwrap_or_default(),
                    embedding,
                    ..Default::default()
                })
                .await?;
            MemoryDto {
                id: out.record.public_id,
                scope: scope_slug(out.record.scope_code).to_string(),
                scope_code: out.record.scope_code.as_i16(),
                domain: domain_slug(out.record.domain_code).to_string(),
                domain_code: out.record.domain_code.as_i16(),
                status: "active".to_string(),
                kind: "fact".to_string(),
                title: out.record.title,
                content: out.record.content,
                tags: out.record.tags,
                file_refs: out.record.file_refs,
                recall_count: out.record.recall_count,
                relevance_score: None,
                sanitized: false,
                created_at: format_rfc3339(out.record.created_at),
                updated_at: format_rfc3339(out.record.updated_at),
            }
        }
    };

    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
        "memory.updated",
        json!({ "id": dto.id, "kind": dto.kind }),
    );
    Ok((StatusCode::CREATED, Json(json!({ "memory": dto }))).into_response())
}

async fn list_lessons(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, DaemonError> {
    let (_id, db) = resolve_read_db(&state, &headers).await?;
    let lessons = state
        .list_memories_raw(&db, Some("lessons"), None, 100)
        .await?;
    Ok(Json(json!({ "lessons": lessons })))
}

#[derive(Debug, Deserialize)]
struct CreateLessonPayload {
    kind: Option<String>,
    scope: Option<String>,
    title: String,
    content: String,
    tags: Option<Vec<String>>,
    file_refs: Option<Vec<String>>,
}

async fn create_lesson(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreateLessonPayload>,
) -> Result<Response, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    if body.title.trim().is_empty() || body.content.trim().is_empty() {
        return Err(DaemonError::InvalidInput(
            "lesson title and content are required".to_string(),
        ));
    }
    let (lkind, extra_tag) = body
        .kind
        .as_deref()
        .and_then(parse_lesson_kind_with_tag)
        .unwrap_or((LessonKindCode::Convention, None));
    let mut tags = body.tags.unwrap_or_default();
    if let Some(t) = extra_tag
        && !tags.iter().any(|existing| existing == t)
    {
        tags.push(t.to_string());
    }
    let scope_code = body
        .scope
        .as_deref()
        .and_then(parse_scope)
        .unwrap_or(ScopeCode::Team);
    let embedding = state
        .try_embed_non_fatal(&format!("{}\n{}", body.title, body.content))
        .await;

    let out = db
        .create_team_lesson(CreateTeamLessonInput {
            scope_code: Some(scope_code),
            domain_code: Some(DomainCode::Tpm),
            lesson_kind: Some(lkind),
            title: body.title.trim().to_string(),
            content: body.content.trim().to_string(),
            tags,
            file_refs: body.file_refs.unwrap_or_default(),
            embedding,
            ..Default::default()
        })
        .await?;

    let dto = MemoryDto {
        id: out.record.public_id,
        scope: scope_slug(out.record.scope_code).to_string(),
        scope_code: out.record.scope_code.as_i16(),
        domain: domain_slug(out.record.domain_code).to_string(),
        domain_code: out.record.domain_code.as_i16(),
        status: "active".to_string(),
        kind: lesson_kind_slug(out.record.lesson_kind, &out.record.tags).to_string(),
        title: out.record.title,
        content: out.record.content,
        tags: out.record.tags,
        file_refs: out.record.file_refs,
        recall_count: out.record.recall_count,
        relevance_score: None,
        sanitized: false,
        created_at: format_rfc3339(out.record.created_at),
        updated_at: format_rfc3339(out.record.updated_at),
    };
    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
        "memory.updated",
        json!({ "id": dto.id, "kind": dto.kind }),
    );
    Ok((StatusCode::CREATED, Json(json!({ "lesson": dto }))).into_response())
}

async fn list_rules(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, DaemonError> {
    let (_id, db) = resolve_read_db(&state, &headers).await?;
    let rules = db.list_arch_rules(None, true).await?;
    let watches = db.list_doc_watches(None).await?;
    let rule_dtos: Vec<RuleDto> = rules.iter().map(RuleDto::from).collect();
    let watch_dtos: Vec<DocWatchDto> = watches.iter().map(DocWatchDto::from).collect();
    Ok(Json(
        json!({ "rules": rule_dtos, "doc_watches": watch_dtos }),
    ))
}

#[derive(Debug, Deserialize)]
struct CreateRulePayload {
    code: String,
    title: String,
    description: Option<String>,
    pattern_glob: String,
    match_expression: String,
    severity: Option<String>,
    scope: Option<String>,
    blocking: Option<bool>,
    tags: Option<Vec<String>>,
}

async fn create_rule(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreateRulePayload>,
) -> Result<Response, DaemonError> {
    let (id, db) = resolve_rules_admin_db(&state, &headers).await?;
    validate_rule_pattern(&body.code, &body.pattern_glob, &body.match_expression)?;
    let severity_code = body
        .severity
        .as_deref()
        .and_then(parse_severity)
        .unwrap_or(SeverityCode::Warning);
    let scope_code = body
        .scope
        .as_deref()
        .and_then(parse_scope)
        .unwrap_or(ScopeCode::Workspace);
    let blocking = body.blocking.unwrap_or(matches!(
        severity_code,
        SeverityCode::Error | SeverityCode::Critical
    ));

    let created = db
        .create_arch_rule(CreateArchRuleInput {
            code: body.code.trim().to_string(),
            title: body.title.trim().to_string(),
            description: body.description.unwrap_or_default(),
            pattern_glob: body.pattern_glob.trim().to_string(),
            match_expression: body.match_expression,
            scope_code: Some(scope_code),
            domain_code: Some(DomainCode::Tpm),
            severity_code: Some(severity_code),
            blocking,
            tags: body.tags.unwrap_or_default(),
            ..Default::default()
        })
        .await?;
    let _ = state.reload_rule_matcher(&db).await;

    let proto_rule = created.to_proto();
    state.event_bus().publish_with_proto(
        id.tenant_public_id.to_string(),
        "default",
        EventOrigin::default(),
        "rule.updated",
        json!({ "id": created.public_id, "code": created.code }),
        Some(assistant_event::Payload::RuleUpdated(proto_rule)),
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({ "rule": RuleDto::from(&created) })),
    )
        .into_response())
}

async fn list_skills(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, DaemonError> {
    let (_id, db) = resolve_read_db(&state, &headers).await?;
    let pkgs = db.list_packages(None, None).await?;
    let props = db.list_rule_proposals(None, None).await?;
    let pkg_dtos: Vec<SkillPackageDto> = pkgs.iter().map(SkillPackageDto::from).collect();
    let prop_dtos: Vec<RuleProposalDto> = props.iter().map(RuleProposalDto::from).collect();
    Ok(Json(
        json!({ "packages": pkg_dtos, "proposals": prop_dtos }),
    ))
}

#[derive(Debug, Default, Deserialize)]
struct ApproveSkillPayload {
    workspace_root: Option<String>,
}

async fn approve_skill(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(pkg_id): AxumPath<Uuid>,
    body: Option<Json<ApproveSkillPayload>>,
) -> Result<Json<Value>, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    let payload = body.map(|j| j.0).unwrap_or_default();

    let ws_root = if let Some(ws) = payload.workspace_root.filter(|s| !s.trim().is_empty()) {
        PathBuf::from(ws.trim())
    } else if let Some(pkg) = db
        .list_packages(None, None)
        .await?
        .into_iter()
        .find(|p| p.public_id == pkg_id && !p.workspace_path.trim().is_empty())
    {
        PathBuf::from(pkg.workspace_path)
    } else if let Some(board) = db.list_boards().await?.into_iter().find(|b| {
        !b.workspace_path.trim().is_empty() && std::path::Path::new(&b.workspace_path).is_dir()
    }) {
        PathBuf::from(board.workspace_path)
    } else {
        std::env::current_dir()?
    };

    let outcome = approve_and_write_skill(&db, &ws_root, pkg_id).await?;
    let proto_pkg = outcome.package.to_proto();
    state.event_bus().publish_with_proto(
        id.tenant_public_id.to_string(),
        "default",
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
        Some(assistant_event::Payload::PackageUpdated(proto_pkg)),
    );
    Ok(Json(json!({
        "package": SkillPackageDto::from(&outcome.package),
        "skill_file_path": outcome.skill_path,
        "archived_source_ids": outcome.archived_source_ids,
    })))
}

async fn dismiss_skill(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(pkg_id): AxumPath<Uuid>,
) -> Result<Json<Value>, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    let kind = dismiss_candidate(&db, pkg_id).await?;
    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
        "package.updated",
        json!({ "id": pkg_id, "dismissed_kind": format!("{kind:?}") }),
    );
    Ok(Json(
        json!({ "ok": true, "dismissed": format!("{kind:?}") }),
    ))
}

#[derive(Debug, Default, Deserialize)]
struct DistillRunPayload {
    workspace: Option<String>,
    dry_run: Option<bool>,
    auto_propose_rules: Option<bool>,
    min_signal_count: Option<u32>,
    min_recall: Option<u32>,
    min_sessions: Option<u32>,
    lookback_hours: Option<u32>,
}

async fn run_distill_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<DistillRunPayload>>,
) -> Result<Json<Value>, DaemonError> {
    let (id, db) = resolve_write_db(&state, &headers).await?;
    let payload = body.map(|j| j.0).unwrap_or_default();
    let cfg = state.config_snapshot();

    let report = run_distillation(
        &db,
        &DistillOptions {
            workspace_path: payload.workspace,
            min_signal_count: payload
                .min_signal_count
                .unwrap_or(cfg.distill.min_signal_count),
            min_recall: payload.min_recall,
            min_sessions: payload.min_sessions,
            lookback_hours: payload.lookback_hours.unwrap_or(cfg.distill.lookback_hours),
            dry_run: payload.dry_run.unwrap_or(false),
            auto_propose_rules: payload
                .auto_propose_rules
                .unwrap_or(cfg.distill.auto_propose_rules),
            min_confidence: cfg.distill.min_confidence,
            ..Default::default()
        },
        state.sidecar_llm(),
    )
    .await?;

    let dto = DistillationReportDto::from(&report);
    state.event_bus().publish(
        id.tenant_public_id.to_string(),
        "default",
        "distill.completed",
        json!({
            "run_id": dto.run_id,
            "examined_events": dto.examined_events,
            "packages": dto.candidate_packages.len(),
            "proposals": dto.rule_proposals.len(),
        }),
    );

    Ok(Json(
        serde_json::to_value(dto).map_err(|e| DaemonError::Internal(e.to_string()))?,
    ))
}

async fn ws_upgrade_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, DaemonError> {
    let identity = state.authenticate_http_headers(&headers).await?;
    if !identity.can_read() {
        return Err(DaemonError::Forbidden(
            "caller lacks required assistant:read scope".to_string(),
        ));
    }
    Ok(ws.on_upgrade(move |socket| handle_ws_connection(state, identity, socket)))
}

async fn handle_ws_connection(
    state: Arc<AppState>,
    identity: AuthenticatedIdentity,
    mut socket: WebSocket,
) {
    let mut rx = state.event_bus().subscribe();
    let mut shutdown_rx = state.subscribe_shutdown();
    let tenant_id = identity.tenant_public_id.to_string();

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                let _ = socket.send(Message::Close(None)).await;
                break;
            }
            recv_res = rx.recv() => {
                match recv_res {
                    Ok(ev) => {
                        if tenant_id != "system" && ev.tenant_id != tenant_id {
                            continue;
                        }
                        if socket.send(Message::Text(ev.to_ws_json_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        debug!(skipped, "WebSocket client lagged");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            ws_msg = socket.recv() => {
                match ws_msg {
                    Some(Ok(Message::Ping(bytes))) => {
                        if socket.send(Message::Pong(bytes)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}
