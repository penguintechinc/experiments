use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::DbError;

/// Workflow column status for a kanban task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Backlog,
    Todo,
    InProgress,
    Review,
    Done,
}

impl TaskStatus {
    /// Returns the canonical snake_case string stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Backlog => "backlog",
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::Review => "review",
            Self::Done => "done",
        }
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskStatus {
    type Err = DbError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "backlog" => Ok(Self::Backlog),
            "todo" => Ok(Self::Todo),
            "in_progress" => Ok(Self::InProgress),
            "review" => Ok(Self::Review),
            "done" => Ok(Self::Done),
            other => Err(DbError::InvalidInput(format!(
                "invalid task status: {other}"
            ))),
        }
    }
}

/// Priority level for a kanban task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskPriority {
    Low,
    Medium,
    High,
    Urgent,
}

impl TaskPriority {
    /// Returns the canonical snake_case string stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Urgent => "urgent",
        }
    }
}

impl fmt::Display for TaskPriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskPriority {
    type Err = DbError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "urgent" => Ok(Self::Urgent),
            other => Err(DbError::InvalidInput(format!(
                "invalid task priority: {other}"
            ))),
        }
    }
}

/// Classification for a task handoff or status note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    Handoff,
    Plan,
    Blocker,
    Review,
    Note,
}

impl NoteKind {
    /// Returns the canonical snake_case string stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Handoff => "handoff",
            Self::Plan => "plan",
            Self::Blocker => "blocker",
            Self::Review => "review",
            Self::Note => "note",
        }
    }
}

impl fmt::Display for NoteKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for NoteKind {
    type Err = DbError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "handoff" => Ok(Self::Handoff),
            "plan" => Ok(Self::Plan),
            "blocker" => Ok(Self::Blocker),
            "review" => Ok(Self::Review),
            "note" => Ok(Self::Note),
            other => Err(DbError::InvalidInput(format!("invalid note kind: {other}"))),
        }
    }
}

/// A kanban board, optionally linked to a GitHub repository and Projects v2 board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    pub id: String,
    pub name: String,
    pub repo: Option<String>,
    pub gh_project_number: Option<i64>,
    pub gh_org: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Input payload for creating a new board.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateBoard {
    pub name: String,
    pub repo: Option<String>,
    pub gh_project_number: Option<i64>,
    pub gh_org: Option<String>,
}

/// A task card belonging to a board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub board_id: String,
    pub title: String,
    pub description: String,
    pub plan: String,
    pub status: TaskStatus,
    pub priority: TaskPriority,
    pub assigned_to: String,
    pub branch: Option<String>,
    pub gh_item_id: Option<String>,
    pub gh_issue_number: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

/// Input payload for creating a new task.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateTask {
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

/// Partial update payload for an existing task.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateTask {
    pub title: Option<String>,
    pub description: Option<String>,
    pub plan: Option<String>,
    pub status: Option<TaskStatus>,
    pub priority: Option<TaskPriority>,
    pub assigned_to: Option<String>,
    pub branch: Option<String>,
}

/// Optional filter criteria for listing tasks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskFilter {
    pub board_id: Option<String>,
    pub status: Option<TaskStatus>,
    pub assigned_to: Option<String>,
}

/// A note attached to a task (handoff, plan, blocker, review, or general note).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    pub task_id: String,
    pub author: String,
    pub kind: NoteKind,
    pub content: String,
    pub created_at: String,
}

/// Input payload for creating a new note on a task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateNote {
    pub task_id: String,
    pub author: String,
    pub kind: Option<NoteKind>,
    pub content: String,
}

/// Payload used by the GitHub sync engine to upsert a remote project item into SQLite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GithubTaskUpsert {
    pub board_id: String,
    pub gh_item_id: String,
    pub gh_issue_number: Option<i64>,
    pub title: String,
    pub description: String,
    pub status: TaskStatus,
    pub priority: Option<TaskPriority>,
    pub assigned_to: Option<String>,
}
