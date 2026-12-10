//! SQLite storage layer for `agentic-kanban`.

pub mod db;
pub mod error;
pub mod models;

pub use db::Database;
pub use error::{DbError, Result};
pub use models::{
    Board, CreateBoard, CreateNote, CreateTask, GithubTaskUpsert, Note, NoteKind, Task, TaskFilter,
    TaskPriority, TaskStatus, UpdateTask,
};
