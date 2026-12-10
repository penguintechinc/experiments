use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Row, params};
use tracing::debug;
use uuid::Uuid;

use crate::error::{DbError, Result};
use crate::models::{
    Board, CreateBoard, CreateNote, CreateTask, GithubTaskUpsert, Note, NoteKind, Task, TaskFilter,
    TaskPriority, TaskStatus, UpdateTask,
};

const SCHEMA_SQL: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS boards (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    repo TEXT,
    gh_project_number INTEGER,
    gh_org TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    plan TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'todo' CHECK (status IN ('backlog', 'todo', 'in_progress', 'review', 'done')),
    priority TEXT NOT NULL DEFAULT 'medium' CHECK (priority IN ('low', 'medium', 'high', 'urgent')),
    assigned_to TEXT NOT NULL DEFAULT 'unassigned',
    branch TEXT,
    gh_item_id TEXT,
    gh_issue_number INTEGER,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS notes (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    author TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'handoff' CHECK (kind IN ('handoff', 'plan', 'blocker', 'review', 'note')),
    content TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tasks_board_id ON tasks(board_id);
CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);
CREATE INDEX IF NOT EXISTS idx_tasks_assigned_to ON tasks(assigned_to);
CREATE INDEX IF NOT EXISTS idx_tasks_gh_item_id ON tasks(board_id, gh_item_id);
CREATE INDEX IF NOT EXISTS idx_notes_task_id ON notes(task_id);
"#;

/// Thread-safe handle to the SQLite kanban database.
#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

impl Database {
    /// Opens (or creates) a SQLite database at `path` and runs auto-migrations.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    /// Opens an in-memory SQLite database and runs auto-migrations (useful for tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA_SQL)?;
        debug!("agentic-kanban SQLite schema initialized");
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn now() -> String {
        Utc::now().to_rfc3339()
    }

    // ---- Boards ----

    /// Creates a new board.
    pub fn create_board(&self, input: CreateBoard) -> Result<Board> {
        if input.name.trim().is_empty() {
            return Err(DbError::InvalidInput("board name cannot be empty".into()));
        }
        let id = Uuid::new_v4().to_string();
        let now = Self::now();
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO boards (id, name, repo, gh_project_number, gh_org, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id,
                input.name,
                input.repo,
                input.gh_project_number,
                input.gh_org,
                now,
                now
            ],
        )?;
        Ok(Board {
            id,
            name: input.name,
            repo: input.repo,
            gh_project_number: input.gh_project_number,
            gh_org: input.gh_org,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    /// Lists all boards ordered by creation time ascending.
    pub fn list_boards(&self) -> Result<Vec<Board>> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, name, repo, gh_project_number, gh_org, created_at, updated_at
             FROM boards ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], row_to_board)?;
        let mut boards = Vec::new();
        for row in rows {
            boards.push(row?);
        }
        Ok(boards)
    }

    /// Fetches a single board by ID.
    pub fn get_board(&self, id: &str) -> Result<Board> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        conn.query_row(
            "SELECT id, name, repo, gh_project_number, gh_org, created_at, updated_at
             FROM boards WHERE id = ?1",
            params![id],
            row_to_board,
        )
        .optional()?
        .ok_or_else(|| DbError::NotFound(format!("board {id}")))
    }

    /// Updates a board's linked GitHub organization and Projects v2 number.
    pub fn set_board_github_project(
        &self,
        board_id: &str,
        gh_org: &str,
        gh_project_number: i64,
    ) -> Result<Board> {
        if gh_org.trim().is_empty() {
            return Err(DbError::InvalidInput("gh_org cannot be empty".into()));
        }
        let now = Self::now();
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let changed = conn.execute(
            "UPDATE boards SET gh_org = ?1, gh_project_number = ?2, updated_at = ?3 WHERE id = ?4",
            params![gh_org, gh_project_number, now, board_id],
        )?;
        if changed == 0 {
            return Err(DbError::NotFound(format!("board {board_id}")));
        }
        conn.query_row(
            "SELECT id, name, repo, gh_project_number, gh_org, created_at, updated_at
             FROM boards WHERE id = ?1",
            params![board_id],
            row_to_board,
        )
        .optional()?
        .ok_or_else(|| DbError::NotFound(format!("board {board_id}")))
    }

    /// Deletes a board and cascades to its tasks and notes.
    pub fn delete_board(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let changed = conn.execute("DELETE FROM boards WHERE id = ?1", params![id])?;
        if changed == 0 {
            return Err(DbError::NotFound(format!("board {id}")));
        }
        Ok(())
    }

    // ---- Tasks ----

    /// Creates a new task on an existing board.
    pub fn create_task(&self, input: CreateTask) -> Result<Task> {
        if input.title.trim().is_empty() {
            return Err(DbError::InvalidInput("task title cannot be empty".into()));
        }
        let id = Uuid::new_v4().to_string();
        let now = Self::now();
        let description = input.description.unwrap_or_default();
        let plan = input.plan.unwrap_or_default();
        let status = input.status.unwrap_or(TaskStatus::Todo);
        let priority = input.priority.unwrap_or(TaskPriority::Medium);
        let assigned_to = input
            .assigned_to
            .unwrap_or_else(|| "unassigned".to_string());

        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let board_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM boards WHERE id = ?1)",
            params![input.board_id],
            |r| r.get(0),
        )?;
        if !board_exists {
            return Err(DbError::NotFound(format!("board {}", input.board_id)));
        }

        conn.execute(
            "INSERT INTO tasks (
                id, board_id, title, description, plan, status, priority,
                assigned_to, branch, gh_item_id, gh_issue_number, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                id,
                input.board_id,
                input.title,
                description,
                plan,
                status.as_str(),
                priority.as_str(),
                assigned_to,
                input.branch,
                input.gh_item_id,
                input.gh_issue_number,
                now,
                now,
            ],
        )?;

        Ok(Task {
            id,
            board_id: input.board_id,
            title: input.title,
            description,
            plan,
            status,
            priority,
            assigned_to,
            branch: input.branch,
            gh_item_id: input.gh_item_id,
            gh_issue_number: input.gh_issue_number,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    /// Lists tasks matching optional `board_id`, `status`, and `assigned_to` filters.
    pub fn list_tasks(&self, filter: TaskFilter) -> Result<Vec<Task>> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut sql = String::from(
            "SELECT id, board_id, title, description, plan, status, priority,
                    assigned_to, branch, gh_item_id, gh_issue_number, created_at, updated_at
             FROM tasks WHERE 1=1",
        );
        let mut values: Vec<String> = Vec::new();
        if let Some(board_id) = filter.board_id {
            values.push(board_id);
            sql.push_str(&format!(" AND board_id = ?{}", values.len()));
        }
        if let Some(status) = filter.status {
            values.push(status.as_str().to_string());
            sql.push_str(&format!(" AND status = ?{}", values.len()));
        }
        if let Some(assigned_to) = filter.assigned_to {
            values.push(assigned_to);
            sql.push_str(&format!(" AND assigned_to = ?{}", values.len()));
        }
        sql.push_str(" ORDER BY created_at ASC");

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values.iter()), row_to_task)?;
        let mut tasks = Vec::new();
        for row in rows {
            tasks.push(row??);
        }
        Ok(tasks)
    }

    /// Fetches a single task by ID.
    pub fn get_task(&self, id: &str) -> Result<Task> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        get_task_with_conn(&conn, id)
    }

    /// Applies partial updates to an existing task and returns the updated record.
    pub fn update_task(&self, id: &str, input: UpdateTask) -> Result<Task> {
        if let Some(ref title) = input.title
            && title.trim().is_empty()
        {
            return Err(DbError::InvalidInput("task title cannot be empty".into()));
        }
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut task = get_task_with_conn(&conn, id)?;
        if let Some(title) = input.title {
            task.title = title;
        }
        if let Some(description) = input.description {
            task.description = description;
        }
        if let Some(plan) = input.plan {
            task.plan = plan;
        }
        if let Some(status) = input.status {
            task.status = status;
        }
        if let Some(priority) = input.priority {
            task.priority = priority;
        }
        if let Some(assigned_to) = input.assigned_to {
            task.assigned_to = assigned_to;
        }
        if let Some(branch) = input.branch {
            task.branch = Some(branch);
        }
        task.updated_at = Self::now();

        conn.execute(
            "UPDATE tasks
             SET title = ?1, description = ?2, plan = ?3, status = ?4, priority = ?5,
                 assigned_to = ?6, branch = ?7, updated_at = ?8
             WHERE id = ?9",
            params![
                task.title,
                task.description,
                task.plan,
                task.status.as_str(),
                task.priority.as_str(),
                task.assigned_to,
                task.branch,
                task.updated_at,
                task.id,
            ],
        )?;
        Ok(task)
    }

    /// Deletes a task and cascades to its notes.
    pub fn delete_task(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let changed = conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
        if changed == 0 {
            return Err(DbError::NotFound(format!("task {id}")));
        }
        Ok(())
    }

    // ---- Notes ----

    /// Appends a note to an existing task.
    pub fn create_note(&self, input: CreateNote) -> Result<Note> {
        if input.author.trim().is_empty() {
            return Err(DbError::InvalidInput("note author cannot be empty".into()));
        }
        if input.content.trim().is_empty() {
            return Err(DbError::InvalidInput("note content cannot be empty".into()));
        }
        let id = Uuid::new_v4().to_string();
        let now = Self::now();
        let kind = input.kind.unwrap_or(NoteKind::Handoff);

        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let task_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id = ?1)",
            params![input.task_id],
            |r| r.get(0),
        )?;
        if !task_exists {
            return Err(DbError::NotFound(format!("task {}", input.task_id)));
        }

        conn.execute(
            "INSERT INTO notes (id, task_id, author, kind, content, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                input.task_id,
                input.author,
                kind.as_str(),
                input.content,
                now
            ],
        )?;

        Ok(Note {
            id,
            task_id: input.task_id,
            author: input.author,
            kind,
            content: input.content,
            created_at: now,
        })
    }

    /// Lists all notes for a task ordered by creation time ascending.
    pub fn list_notes(&self, task_id: &str) -> Result<Vec<Note>> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let task_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id = ?1)",
            params![task_id],
            |r| r.get(0),
        )?;
        if !task_exists {
            return Err(DbError::NotFound(format!("task {task_id}")));
        }

        let mut stmt = conn.prepare(
            "SELECT id, task_id, author, kind, content, created_at
             FROM notes WHERE task_id = ?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![task_id], row_to_note)?;
        let mut notes = Vec::new();
        for row in rows {
            notes.push(row??);
        }
        Ok(notes)
    }

    // ---- GitHub Sync Helpers ----

    /// Upserts a task from a GitHub Projects v2 item, matching on `(board_id, gh_item_id)`.
    pub fn upsert_from_github(&self, input: GithubTaskUpsert) -> Result<Task> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let existing_id: Option<String> = conn
            .query_row(
                "SELECT id FROM tasks WHERE board_id = ?1 AND gh_item_id = ?2",
                params![input.board_id, input.gh_item_id],
                |r| r.get(0),
            )
            .optional()?;

        let now = Self::now();
        if let Some(id) = existing_id {
            let mut task = get_task_with_conn(&conn, &id)?;
            task.title = input.title;
            task.description = input.description;
            task.status = input.status;
            if let Some(priority) = input.priority {
                task.priority = priority;
            }
            if let Some(assigned_to) = input.assigned_to {
                task.assigned_to = assigned_to;
            }
            if input.gh_issue_number.is_some() {
                task.gh_issue_number = input.gh_issue_number;
            }
            task.updated_at = now;

            conn.execute(
                "UPDATE tasks
                 SET title = ?1, description = ?2, status = ?3, priority = ?4,
                     assigned_to = ?5, gh_issue_number = ?6, updated_at = ?7
                 WHERE id = ?8",
                params![
                    task.title,
                    task.description,
                    task.status.as_str(),
                    task.priority.as_str(),
                    task.assigned_to,
                    task.gh_issue_number,
                    task.updated_at,
                    task.id,
                ],
            )?;
            Ok(task)
        } else {
            let board_exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM boards WHERE id = ?1)",
                params![input.board_id],
                |r| r.get(0),
            )?;
            if !board_exists {
                return Err(DbError::NotFound(format!("board {}", input.board_id)));
            }

            let id = Uuid::new_v4().to_string();
            let priority = input.priority.unwrap_or(TaskPriority::Medium);
            let assigned_to = input
                .assigned_to
                .unwrap_or_else(|| "unassigned".to_string());

            conn.execute(
                "INSERT INTO tasks (
                    id, board_id, title, description, plan, status, priority,
                    assigned_to, branch, gh_item_id, gh_issue_number, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, '', ?5, ?6, ?7, NULL, ?8, ?9, ?10, ?11)",
                params![
                    id,
                    input.board_id,
                    input.title,
                    input.description,
                    input.status.as_str(),
                    priority.as_str(),
                    assigned_to,
                    input.gh_item_id,
                    input.gh_issue_number,
                    now,
                    now,
                ],
            )?;

            Ok(Task {
                id,
                board_id: input.board_id,
                title: input.title,
                description: input.description,
                plan: String::new(),
                status: input.status,
                priority,
                assigned_to,
                branch: None,
                gh_item_id: Some(input.gh_item_id),
                gh_issue_number: input.gh_issue_number,
                created_at: now.clone(),
                updated_at: now,
            })
        }
    }

    /// Associates an existing local task with its remote GitHub Projects v2 item ID and issue number.
    pub fn mark_synced(
        &self,
        task_id: &str,
        gh_item_id: &str,
        gh_issue_number: Option<i64>,
    ) -> Result<Task> {
        let conn = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut task = get_task_with_conn(&conn, task_id)?;
        task.gh_item_id = Some(gh_item_id.to_string());
        if gh_issue_number.is_some() {
            task.gh_issue_number = gh_issue_number;
        }
        task.updated_at = Self::now();

        conn.execute(
            "UPDATE tasks
             SET gh_item_id = ?1, gh_issue_number = ?2, updated_at = ?3
             WHERE id = ?4",
            params![
                task.gh_item_id,
                task.gh_issue_number,
                task.updated_at,
                task.id
            ],
        )?;
        Ok(task)
    }
}

fn get_task_with_conn(conn: &Connection, id: &str) -> Result<Task> {
    let row = conn
        .query_row(
            "SELECT id, board_id, title, description, plan, status, priority,
                    assigned_to, branch, gh_item_id, gh_issue_number, created_at, updated_at
             FROM tasks WHERE id = ?1",
            params![id],
            row_to_task,
        )
        .optional()?;
    match row {
        Some(task_res) => task_res,
        None => Err(DbError::NotFound(format!("task {id}"))),
    }
}

fn row_to_board(row: &Row<'_>) -> rusqlite::Result<Board> {
    Ok(Board {
        id: row.get(0)?,
        name: row.get(1)?,
        repo: row.get(2)?,
        gh_project_number: row.get(3)?,
        gh_org: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

fn row_to_task(row: &Row<'_>) -> rusqlite::Result<Result<Task>> {
    let status_str: String = row.get(5)?;
    let priority_str: String = row.get(6)?;
    let status = match TaskStatus::from_str(&status_str) {
        Ok(s) => s,
        Err(e) => return Ok(Err(e)),
    };
    let priority = match TaskPriority::from_str(&priority_str) {
        Ok(p) => p,
        Err(e) => return Ok(Err(e)),
    };

    Ok(Ok(Task {
        id: row.get(0)?,
        board_id: row.get(1)?,
        title: row.get(2)?,
        description: row.get(3)?,
        plan: row.get(4)?,
        status,
        priority,
        assigned_to: row.get(7)?,
        branch: row.get(8)?,
        gh_item_id: row.get(9)?,
        gh_issue_number: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    }))
}

fn row_to_note(row: &Row<'_>) -> rusqlite::Result<Result<Note>> {
    let kind_str: String = row.get(3)?;
    let kind = match NoteKind::from_str(&kind_str) {
        Ok(k) => k,
        Err(e) => return Ok(Err(e)),
    };
    Ok(Ok(Note {
        id: row.get(0)?,
        task_id: row.get(1)?,
        author: row.get(2)?,
        kind,
        content: row.get(4)?,
        created_at: row.get(5)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_board(db: &Database) -> Board {
        db.create_board(CreateBoard {
            name: "Core Platform".into(),
            repo: Some("penguintechinc/agentic-kanban".into()),
            gh_project_number: Some(42),
            gh_org: Some("penguintechinc".into()),
        })
        .expect("create board")
    }

    #[test]
    fn board_crud_and_validation() {
        let db = Database::open_in_memory().unwrap();
        assert!(db.list_boards().unwrap().is_empty());

        let err = db
            .create_board(CreateBoard {
                name: "   ".into(),
                repo: None,
                gh_project_number: None,
                gh_org: None,
            })
            .unwrap_err();
        assert!(matches!(err, DbError::InvalidInput(_)));

        let b = sample_board(&db);
        assert_eq!(b.name, "Core Platform");
        assert_eq!(b.gh_project_number, Some(42));

        let fetched = db.get_board(&b.id).unwrap();
        assert_eq!(fetched, b);
        assert_eq!(db.list_boards().unwrap().len(), 1);

        db.delete_board(&b.id).unwrap();
        assert!(matches!(db.get_board(&b.id), Err(DbError::NotFound(_))));
    }

    #[test]
    fn task_crud_and_filters() {
        let db = Database::open_in_memory().unwrap();
        let board = sample_board(&db);

        let t1 = db
            .create_task(CreateTask {
                board_id: board.id.clone(),
                title: "Build SQLite layer".into(),
                description: Some("Implement rusqlite CRUD".into()),
                plan: Some("1. Schema\n2. Methods".into()),
                status: Some(TaskStatus::InProgress),
                priority: Some(TaskPriority::High),
                assigned_to: Some("claude".into()),
                branch: Some("feature/db".into()),
                ..Default::default()
            })
            .unwrap();

        let t2 = db
            .create_task(CreateTask {
                board_id: board.id.clone(),
                title: "Build UI".into(),
                assigned_to: Some("agy".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(t2.status, TaskStatus::Todo);
        assert_eq!(t2.priority, TaskPriority::Medium);

        let all = db.list_tasks(TaskFilter::default()).unwrap();
        assert_eq!(all.len(), 2);

        let filtered = db
            .list_tasks(TaskFilter {
                board_id: Some(board.id.clone()),
                status: Some(TaskStatus::InProgress),
                assigned_to: Some("claude".into()),
            })
            .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, t1.id);

        let updated = db
            .update_task(
                &t1.id,
                UpdateTask {
                    status: Some(TaskStatus::Review),
                    assigned_to: Some("human".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.status, TaskStatus::Review);
        assert_eq!(updated.assigned_to, "human");
        assert_eq!(updated.title, "Build SQLite layer");

        db.delete_task(&t2.id).unwrap();
        assert_eq!(db.list_tasks(TaskFilter::default()).unwrap().len(), 1);
    }

    #[test]
    fn notes_and_cascade_delete() {
        let db = Database::open_in_memory().unwrap();
        let board = sample_board(&db);
        let task = db
            .create_task(CreateTask {
                board_id: board.id.clone(),
                title: "Wire WebSocket".into(),
                ..Default::default()
            })
            .unwrap();

        let n1 = db
            .create_note(CreateNote {
                task_id: task.id.clone(),
                author: "claude".into(),
                kind: Some(NoteKind::Handoff),
                content: "Router ready, needs frontend hookup".into(),
            })
            .unwrap();
        assert_eq!(n1.kind, NoteKind::Handoff);

        let n2 = db
            .create_note(CreateNote {
                task_id: task.id.clone(),
                author: "agy".into(),
                kind: Some(NoteKind::Review),
                content: "Looks good".into(),
            })
            .unwrap();

        let notes = db.list_notes(&task.id).unwrap();
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].id, n1.id);
        assert_eq!(notes[1].id, n2.id);

        // Deleting board cascades to tasks and notes
        db.delete_board(&board.id).unwrap();
        assert!(matches!(db.get_task(&task.id), Err(DbError::NotFound(_))));
        assert!(matches!(db.list_notes(&task.id), Err(DbError::NotFound(_))));
    }

    #[test]
    fn github_upsert_and_mark_synced() {
        let db = Database::open_in_memory().unwrap();
        let board = sample_board(&db);

        let inserted = db
            .upsert_from_github(GithubTaskUpsert {
                board_id: board.id.clone(),
                gh_item_id: "PVTI_123".into(),
                gh_issue_number: Some(7),
                title: "Initial title".into(),
                description: "Body".into(),
                status: TaskStatus::Todo,
                priority: Some(TaskPriority::High),
                assigned_to: Some("codex".into()),
            })
            .unwrap();
        assert_eq!(inserted.gh_item_id.as_deref(), Some("PVTI_123"));
        assert_eq!(inserted.gh_issue_number, Some(7));

        let updated = db
            .upsert_from_github(GithubTaskUpsert {
                board_id: board.id.clone(),
                gh_item_id: "PVTI_123".into(),
                gh_issue_number: Some(7),
                title: "Updated title".into(),
                description: "New body".into(),
                status: TaskStatus::InProgress,
                priority: None,
                assigned_to: None,
            })
            .unwrap();
        assert_eq!(updated.id, inserted.id);
        assert_eq!(updated.title, "Updated title");
        assert_eq!(updated.status, TaskStatus::InProgress);
        assert_eq!(updated.priority, TaskPriority::High);

        let local = db
            .create_task(CreateTask {
                board_id: board.id.clone(),
                title: "Local task".into(),
                ..Default::default()
            })
            .unwrap();
        let synced = db.mark_synced(&local.id, "PVTI_999", Some(99)).unwrap();
        assert_eq!(synced.gh_item_id.as_deref(), Some("PVTI_999"));
        assert_eq!(synced.gh_issue_number, Some(99));
    }
}
