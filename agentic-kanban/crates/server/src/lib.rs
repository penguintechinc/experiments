//! HTTP and WebSocket API server for `agentic-kanban`.

pub mod dto;
pub mod events;

use std::net::SocketAddr;
use std::path::PathBuf;

use agentic_kanban_db::{
    CreateBoard, CreateNote, CreateTask, Database, DbError, TaskFilter, UpdateTask,
};
use agentic_kanban_sync::{GhCliClient, sync_board};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;
use tracing::{debug, info, warn};

pub use dto::*;
pub use events::BoardEvent;

#[derive(Clone)]
struct AppState {
    db: Database,
    tx: broadcast::Sender<BoardEvent>,
}

enum ApiError {
    Db(DbError),
    Sync(anyhow::Error),
}

impl From<DbError> for ApiError {
    fn from(err: DbError) -> Self {
        Self::Db(err)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Db(err) => {
                let status = match &err {
                    DbError::NotFound(_) => StatusCode::NOT_FOUND,
                    DbError::InvalidInput(_) => StatusCode::BAD_REQUEST,
                    DbError::Sqlite(_) | DbError::LockPoisoned => StatusCode::INTERNAL_SERVER_ERROR,
                };
                (status, err.to_string())
            }
            Self::Sync(err) => (StatusCode::BAD_GATEWAY, err.to_string()),
        };
        let body = ErrorResponse { error: message };
        (status, Json(body)).into_response()
    }
}

/// Builds the Axum router with REST API, WebSocket `/ws`, CORS, and optional static web UI.
pub fn build_router(
    db: Database,
    tx: broadcast::Sender<BoardEvent>,
    webui_dir: Option<PathBuf>,
) -> Router {
    let state = AppState { db, tx };

    let cors = CorsLayer::new()
        .allow_origin([
            HeaderValue::from_static("http://localhost:5173"),
            HeaderValue::from_static("http://127.0.0.1:5173"),
        ])
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([header::CONTENT_TYPE, header::AUTHORIZATION]);

    let mut router = Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/boards", get(list_boards).post(create_board))
        .route("/api/v1/boards/{id}/sync", post(sync_board_handler))
        .route("/api/v1/tasks", get(list_tasks).post(create_task))
        .route(
            "/api/v1/tasks/{id}",
            get(get_task).patch(update_task).delete(delete_task),
        )
        .route(
            "/api/v1/tasks/{id}/notes",
            get(list_notes).post(create_note),
        )
        .route("/ws", get(ws_handler))
        .with_state(state)
        .layer(cors)
        .layer(TraceLayer::new_for_http());

    if let Some(dir) = webui_dir {
        let index = dir.join("index.html");
        let service = ServeDir::new(dir).not_found_service(ServeFile::new(index));
        router = router.fallback_service(service);
    }

    router
}

/// Binds to `addr` and serves the `agentic-kanban` HTTP + WebSocket server.
pub async fn serve(
    addr: SocketAddr,
    db: Database,
    webui_dir: Option<PathBuf>,
) -> anyhow::Result<()> {
    let (tx, _rx) = broadcast::channel::<BoardEvent>(256);
    let app = build_router(db, tx, webui_dir);
    let listener = TcpListener::bind(addr).await?;
    info!(%addr, "agentic-kanban server listening");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

async fn list_boards(State(state): State<AppState>) -> Result<Json<BoardsResponse>, ApiError> {
    let boards = state.db.list_boards()?;
    Ok(Json(BoardsResponse { boards }))
}

async fn create_board(
    State(state): State<AppState>,
    Json(req): Json<CreateBoardRequest>,
) -> Result<(StatusCode, Json<BoardResponse>), ApiError> {
    let board = state.db.create_board(CreateBoard {
        name: req.name,
        repo: req.repo,
        gh_project_number: req.gh_project_number,
        gh_org: req.gh_org,
    })?;
    let _ = state.tx.send(BoardEvent::BoardCreated {
        board: board.clone(),
    });
    Ok((StatusCode::CREATED, Json(BoardResponse { board })))
}

async fn sync_board_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SyncResponse>, ApiError> {
    let db = state.db.clone();
    let board_id = id.clone();
    let report = tokio::task::spawn_blocking(move || sync_board(&db, &board_id, &GhCliClient))
        .await
        .map_err(|err| ApiError::Sync(anyhow::anyhow!("sync task panicked: {err}")))?
        .map_err(ApiError::Sync)?;
    let _ = state.tx.send(BoardEvent::BoardSynced {
        board_id: id,
        report: report.clone(),
    });
    Ok(Json(SyncResponse { report }))
}

async fn list_tasks(
    State(state): State<AppState>,
    Query(query): Query<TasksQuery>,
) -> Result<Json<TasksResponse>, ApiError> {
    let tasks = state.db.list_tasks(TaskFilter {
        board_id: query.board_id,
        status: query.status,
        assigned_to: query.assigned_to,
    })?;
    Ok(Json(TasksResponse { tasks }))
}

async fn create_task(
    State(state): State<AppState>,
    Json(req): Json<CreateTaskRequest>,
) -> Result<(StatusCode, Json<TaskResponse>), ApiError> {
    let task = state.db.create_task(CreateTask {
        board_id: req.board_id,
        title: req.title,
        description: req.description,
        plan: req.plan,
        status: req.status,
        priority: req.priority,
        assigned_to: req.assigned_to,
        branch: req.branch,
        gh_item_id: req.gh_item_id,
        gh_issue_number: req.gh_issue_number,
    })?;
    let _ = state
        .tx
        .send(BoardEvent::TaskCreated { task: task.clone() });
    Ok((StatusCode::CREATED, Json(TaskResponse { task })))
}

async fn get_task(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<TaskResponse>, ApiError> {
    let task = state.db.get_task(&id)?;
    Ok(Json(TaskResponse { task }))
}

async fn update_task(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateTaskRequest>,
) -> Result<Json<TaskResponse>, ApiError> {
    let task = state.db.update_task(
        &id,
        UpdateTask {
            title: req.title,
            description: req.description,
            plan: req.plan,
            status: req.status,
            priority: req.priority,
            assigned_to: req.assigned_to,
            branch: req.branch,
        },
    )?;
    let _ = state
        .tx
        .send(BoardEvent::TaskUpdated { task: task.clone() });
    Ok(Json(TaskResponse { task }))
}

async fn delete_task(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.db.delete_task(&id)?;
    let _ = state.tx.send(BoardEvent::TaskDeleted { task_id: id });
    Ok(StatusCode::NO_CONTENT)
}

async fn list_notes(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> Result<Json<NotesResponse>, ApiError> {
    let notes = state.db.list_notes(&task_id)?;
    Ok(Json(NotesResponse { notes }))
}

async fn create_note(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(req): Json<CreateNoteRequest>,
) -> Result<(StatusCode, Json<NoteResponse>), ApiError> {
    let note = state.db.create_note(CreateNote {
        task_id,
        author: req.author,
        kind: req.kind,
        content: req.content,
    })?;
    let _ = state
        .tx
        .send(BoardEvent::NoteCreated { note: note.clone() });
    Ok((StatusCode::CREATED, Json(NoteResponse { note })))
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    let rx = state.tx.subscribe();
    ws.on_upgrade(move |socket| handle_ws(socket, rx))
}

async fn handle_ws(mut socket: WebSocket, mut rx: broadcast::Receiver<BoardEvent>) {
    debug!("websocket client connected");
    loop {
        tokio::select! {
            event = rx.recv() => {
                match event {
                    Ok(ev) => {
                        match serde_json::to_string(&ev) {
                            Ok(text) => {
                                if socket.send(Message::Text(text.into())).await.is_err() {
                                    break;
                                }
                            }
                            Err(err) => warn!(%err, "failed to serialize BoardEvent"),
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "websocket client lagged behind broadcast channel");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
    debug!("websocket client disconnected");
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentic_kanban_db::TaskStatus;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use serde_json::json;
    use tower::ServiceExt;

    fn test_app() -> (Router, broadcast::Receiver<BoardEvent>) {
        let db = Database::open_in_memory().unwrap();
        let (tx, rx) = broadcast::channel(32);
        (build_router(db, tx, None), rx)
    }

    async fn read_json<T: serde::de::DeserializeOwned>(resp: Response) -> T {
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn health_endpoint() {
        let (app, _rx) = test_app();
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = read_json(resp).await;
        assert_eq!(body, json!({"status": "ok"}));
    }

    #[tokio::test]
    async fn boards_tasks_notes_full_lifecycle_and_events() {
        let (app, mut rx) = test_app();

        // Create board
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/boards")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"name": "Agentic Kanban", "repo": "penguintechinc/agentic-kanban"})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let board_resp: BoardResponse = read_json(resp).await;
        let board_id = board_resp.board.id.clone();
        assert!(matches!(
            rx.try_recv().unwrap(),
            BoardEvent::BoardCreated { .. }
        ));

        // Create task
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/tasks")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "board_id": board_id,
                            "title": "Implement server",
                            "status": "in_progress",
                            "assigned_to": "agy"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let task_resp: TaskResponse = read_json(resp).await;
        let task_id = task_resp.task.id.clone();
        assert!(matches!(
            rx.try_recv().unwrap(),
            BoardEvent::TaskCreated { .. }
        ));

        // Filter tasks
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/tasks?board_id={board_id}&status=in_progress&assigned_to=agy"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let tasks_resp: TasksResponse = read_json(resp).await;
        assert_eq!(tasks_resp.tasks.len(), 1);
        assert_eq!(tasks_resp.tasks[0].id, task_id);

        // Patch task
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri(format!("/api/v1/tasks/{task_id}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({"status": "review"}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let updated: TaskResponse = read_json(resp).await;
        assert_eq!(updated.task.status, TaskStatus::Review);
        assert!(matches!(
            rx.try_recv().unwrap(),
            BoardEvent::TaskUpdated { .. }
        ));

        // Add note
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/v1/tasks/{task_id}/notes"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "author": "agy",
                            "kind": "handoff",
                            "content": "Ready for review"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        assert!(matches!(
            rx.try_recv().unwrap(),
            BoardEvent::NoteCreated { .. }
        ));

        // List notes
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/tasks/{task_id}/notes"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let notes_resp: NotesResponse = read_json(resp).await;
        assert_eq!(notes_resp.notes.len(), 1);
        assert_eq!(notes_resp.notes[0].author, "agy");

        // Delete task
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/api/v1/tasks/{task_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert!(matches!(
            rx.try_recv().unwrap(),
            BoardEvent::TaskDeleted { .. }
        ));

        // Get deleted task -> 404
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/tasks/{task_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}
