use agentic_kanban_db::{Board, Note, NoteKind, Task, TaskPriority, TaskStatus};
use agentic_kanban_sync::SyncReport;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: &'static str,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub error: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BoardsResponse {
    pub boards: Vec<Board>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BoardResponse {
    pub board: Board,
}

#[derive(Debug, Deserialize)]
pub struct CreateBoardRequest {
    pub name: String,
    pub repo: Option<String>,
    pub gh_project_number: Option<i64>,
    pub gh_org: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct TasksQuery {
    pub board_id: Option<String>,
    pub status: Option<TaskStatus>,
    pub assigned_to: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TasksResponse {
    pub tasks: Vec<Task>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TaskResponse {
    pub task: Task,
}

#[derive(Debug, Deserialize)]
pub struct CreateTaskRequest {
    pub board_id: String,
    pub title: String,
    pub description: Option<String>,
    pub plan: Option<String>,
    pub status: Option<TaskStatus>,
    pub priority: Option<TaskPriority>,
    pub assigned_to: Option<String>,
    pub branch: Option<String>,
    pub gh_item_id: Option<String>,
    pub gh_issue_number: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateTaskRequest {
    pub title: Option<String>,
    pub description: Option<String>,
    pub plan: Option<String>,
    pub status: Option<TaskStatus>,
    pub priority: Option<TaskPriority>,
    pub assigned_to: Option<String>,
    pub branch: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct NotesResponse {
    pub notes: Vec<Note>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct NoteResponse {
    pub note: Note,
}

#[derive(Debug, Deserialize)]
pub struct CreateNoteRequest {
    pub author: String,
    pub kind: Option<NoteKind>,
    pub content: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SyncResponse {
    pub report: SyncReport,
}
