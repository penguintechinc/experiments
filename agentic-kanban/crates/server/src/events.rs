use agentic_kanban_db::{Board, Note, Task};
use agentic_kanban_sync::SyncReport;
use serde::{Deserialize, Serialize};

/// Real-time board mutation events broadcast over `/ws`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BoardEvent {
    BoardCreated {
        board: Board,
    },
    BoardSynced {
        board_id: String,
        report: SyncReport,
    },
    TaskCreated {
        task: Task,
    },
    TaskUpdated {
        task: Task,
    },
    TaskDeleted {
        task_id: String,
    },
    NoteCreated {
        note: Note,
    },
}
