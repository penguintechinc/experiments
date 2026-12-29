//! Embedded SQLite implementation of core Kanban (`boards`, `tasks`, `task_notes`),
//! `handoffs`, `doc_watches`, and `arch_rules` operations for zero-Docker local mode.

use std::collections::BTreeSet;

use aa_protocol::enums::{
    DomainCode, HarnessKind, NoteKindCode, PriorityCode, RecordStatus, ScopeCode, SeverityCode,
    TaskStatusCode,
};
use sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, QueryResult, Statement};
use uuid::Uuid;

use crate::error::{DbError, DbResult};
use crate::models::{
    ArchRuleRecord, BoardRecord, CreateBoardInput, CreateHandoffInput, CreateTaskInput,
    CreateTaskNoteInput, DocWatchRecord, HandoffRecord, TaskFilter, TaskNoteRecord, TaskRecord,
    UpdateTaskInput, UpsertDocWatchInput,
};
use crate::scope::ScopedDb;
use crate::sqlite_vec::{
    decode_string_array, encode_string_array, parse_sqlite_ts, parse_sqlite_uuid,
    sqlite_now_rfc3339,
};

fn opt_uuid(row: &QueryResult, col: &str) -> DbResult<Option<Uuid>> {
    let raw: Option<String> = row.try_get("", col)?;
    match raw.filter(|s| !s.trim().is_empty()) {
        Some(s) => Ok(Some(parse_sqlite_uuid(&s)?)),
        None => Ok(None),
    }
}

fn sqlite_row_to_board(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<BoardRecord> {
    let pid: String = row.try_get("", "public_id")?;
    let cr: String = row.try_get("", "created_at")?;
    let up: String = row.try_get("", "updated_at")?;
    Ok(BoardRecord {
        public_id: parse_sqlite_uuid(&pid)?,
        tenant_public_id,
        workspace_path: row.try_get("", "workspace_path")?,
        name: row.try_get("", "name")?,
        repo: row.try_get("", "repo")?,
        gh_org: row.try_get("", "gh_org")?,
        gh_project_number: row.try_get("", "gh_project_number")?,
        created_at: parse_sqlite_ts(&cr),
        updated_at: parse_sqlite_ts(&up),
    })
}

fn sqlite_row_to_task(
    row: &QueryResult,
    tenant_public_id: Uuid,
    board_public_id: Uuid,
) -> DbResult<TaskRecord> {
    let pid: String = row.try_get("", "public_id")?;
    let st: i16 = row.try_get("", "status_code")?;
    let pr: i16 = row.try_get("", "priority_code")?;
    let dom: i16 = row.try_get("", "domain_code")?;
    let tp: String = row.try_get("", "touched_paths")?;
    let cr: String = row.try_get("", "created_at")?;
    let up: String = row.try_get("", "updated_at")?;
    Ok(TaskRecord {
        public_id: parse_sqlite_uuid(&pid)?,
        tenant_public_id,
        board_public_id,
        title: row.try_get("", "title")?,
        description: row.try_get("", "description")?,
        plan: row.try_get("", "plan")?,
        status_code: TaskStatusCode::try_from(st)?,
        priority_code: PriorityCode::try_from(pr)?,
        domain_code: DomainCode::try_from(dom)?,
        assigned_to: row.try_get("", "assigned_to")?,
        branch: row.try_get("", "branch")?,
        touched_paths: decode_string_array(&tp),
        gh_item_id: row.try_get("", "gh_item_id")?,
        gh_issue_number: row.try_get("", "gh_issue_number")?,
        created_at: parse_sqlite_ts(&cr),
        updated_at: parse_sqlite_ts(&up),
    })
}

/// Creates a Kanban board in SQLite.
pub(crate) async fn create_board(db: &ScopedDb, input: CreateBoardInput) -> DbResult<BoardRecord> {
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err(DbError::InvalidInput(
            "board name cannot be empty".to_string(),
        ));
    }
    let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let pid = Uuid::new_v4();
    let now = sqlite_now_rfc3339();

    db.with_tx(|tx| {
        Box::pin(async move {
            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO boards (
                        public_id, tenant_id, workspace_path, name, repo, gh_org, gh_project_number,
                        created_at, updated_at
                    ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)
                    RETURNING public_id, workspace_path, name, repo, gh_org,
                              gh_project_number, created_at, updated_at",
                    [
                        pid.to_string().into(),
                        tenant_id.into(),
                        workspace_path.into(),
                        name.into(),
                        input.repo.into(),
                        input.gh_org.into(),
                        input.gh_project_number.into(),
                        now.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound("failed to insert board".to_string()))?;
            sqlite_row_to_board(&row, tenant_public_id)
        })
    })
    .await
}

/// Lists all Kanban boards in SQLite.
pub(crate) async fn list_boards(db: &ScopedDb) -> DbResult<Vec<BoardRecord>> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    db.with_tx(|tx| {
        Box::pin(async move {
            let rows = tx
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT public_id, workspace_path, name, repo, gh_org,
                            gh_project_number, created_at, updated_at
                     FROM boards
                     WHERE tenant_id = $1
                     ORDER BY created_at ASC, id ASC",
                    [tenant_id.into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                out.push(sqlite_row_to_board(&row, tenant_public_id)?);
            }
            Ok(out)
        })
    })
    .await
}

/// Fetches a single Kanban board by UUID in SQLite.
pub(crate) async fn get_board(db: &ScopedDb, board_public_id: Uuid) -> DbResult<BoardRecord> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    db.with_tx(|tx| {
        Box::pin(async move {
            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT public_id, workspace_path, name, repo, gh_org,
                            gh_project_number, created_at, updated_at
                     FROM boards
                     WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), board_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("board {board_public_id}")))?;
            sqlite_row_to_board(&row, tenant_public_id)
        })
    })
    .await
}

/// Creates a Kanban task in SQLite.
pub(crate) async fn create_task(db: &ScopedDb, input: CreateTaskInput) -> DbResult<TaskRecord> {
    let title = input.title.trim().to_string();
    if title.is_empty() {
        return Err(DbError::InvalidInput(
            "task title cannot be empty".to_string(),
        ));
    }
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let board_public_id = input.board_public_id;
    let status = input.status_code.unwrap_or(TaskStatusCode::Todo);
    let priority = input.priority_code.unwrap_or(PriorityCode::Medium);
    let domain = input.domain_code.unwrap_or(DomainCode::Tpm);
    let assigned_to = input
        .assigned_to
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "unassigned".to_string());
    let touched_json = encode_string_array(&input.touched_paths);
    let pid = Uuid::new_v4();
    let now = sqlite_now_rfc3339();

    db.with_tx(|tx| {
        Box::pin(async move {
            let b_row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT id FROM boards WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), board_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("board {board_public_id}")))?;
            let board_id: i64 = b_row.try_get("", "id")?;

            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO tasks (
                        public_id, tenant_id, board_id, title, description, plan,
                        status_code, priority_code, domain_code, assigned_to, branch,
                        touched_paths, gh_item_id, gh_issue_number, created_at, updated_at
                    ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $15)
                    RETURNING public_id, title, description, plan, status_code, priority_code,
                              domain_code, assigned_to, branch, touched_paths, gh_item_id,
                              gh_issue_number, created_at, updated_at",
                    [
                        pid.to_string().into(),
                        tenant_id.into(),
                        board_id.into(),
                        title.into(),
                        input.description.unwrap_or_default().into(),
                        input.plan.unwrap_or_default().into(),
                        status.as_i16().into(),
                        priority.as_i16().into(),
                        domain.as_i16().into(),
                        assigned_to.into(),
                        input.branch.into(),
                        touched_json.into(),
                        input.gh_item_id.into(),
                        input.gh_issue_number.into(),
                        now.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound("failed to insert task".to_string()))?;

            sqlite_row_to_task(&row, tenant_public_id, board_public_id)
        })
    })
    .await
}

/// Lists Kanban tasks matching `filter` in SQLite.
pub(crate) async fn list_tasks(db: &ScopedDb, filter: TaskFilter) -> DbResult<Vec<TaskRecord>> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let board_pid = filter.board_public_id.map(|u| u.to_string());
    let status = filter.status_code.map(TaskStatusCode::as_i16);
    let domain = filter.domain_code.map(DomainCode::as_i16);
    let assigned = filter
        .assigned_to
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    db.with_tx(|tx| {
        Box::pin(async move {
            let rows = tx
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT t.public_id, b.public_id AS board_public_id, t.title, t.description,
                            t.plan, t.status_code, t.priority_code, t.domain_code, t.assigned_to,
                            t.branch, t.touched_paths, t.gh_item_id, t.gh_issue_number,
                            t.created_at, t.updated_at
                     FROM tasks t
                     JOIN boards b ON b.id = t.board_id
                     WHERE t.tenant_id = $1
                       AND ($2 IS NULL OR b.public_id = $2)
                       AND ($3 IS NULL OR t.status_code = $3)
                       AND ($4 IS NULL OR t.domain_code = $4)
                       AND ($5 IS NULL OR t.assigned_to = $5)
                     ORDER BY t.priority_code DESC, t.updated_at DESC",
                    [
                        tenant_id.into(),
                        board_pid.into(),
                        status.into(),
                        domain.into(),
                        assigned.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let bpid_str: String = row.try_get("", "board_public_id")?;
                let bpid = parse_sqlite_uuid(&bpid_str)?;
                out.push(sqlite_row_to_task(&row, tenant_public_id, bpid)?);
            }
            Ok(out)
        })
    })
    .await
}

/// Fetches a single Kanban task by UUID in SQLite.
pub(crate) async fn get_task(db: &ScopedDb, task_public_id: Uuid) -> DbResult<TaskRecord> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    db.with_tx(|tx| {
        Box::pin(async move {
            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT t.public_id, b.public_id AS board_public_id, t.title, t.description,
                            t.plan, t.status_code, t.priority_code, t.domain_code, t.assigned_to,
                            t.branch, t.touched_paths, t.gh_item_id, t.gh_issue_number,
                            t.created_at, t.updated_at
                     FROM tasks t
                     JOIN boards b ON b.id = t.board_id
                     WHERE t.tenant_id = $1 AND t.public_id = $2",
                    [tenant_id.into(), task_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("task {task_public_id}")))?;
            let bpid_str: String = row.try_get("", "board_public_id")?;
            let bpid = parse_sqlite_uuid(&bpid_str)?;
            sqlite_row_to_task(&row, tenant_public_id, bpid)
        })
    })
    .await
}

/// Updates a Kanban task in SQLite.
pub(crate) async fn update_task(
    db: &ScopedDb,
    task_public_id: Uuid,
    input: UpdateTaskInput,
) -> DbResult<TaskRecord> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let now = sqlite_now_rfc3339();
    let touched_json = input.touched_paths.as_deref().map(encode_string_array);

    db.with_tx(|tx| {
        Box::pin(async move {
            let existing = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT t.id, b.public_id AS board_public_id, t.title, t.description, t.plan,
                            t.status_code, t.priority_code, t.domain_code, t.assigned_to, t.branch,
                            t.touched_paths
                     FROM tasks t
                     JOIN boards b ON b.id = t.board_id
                     WHERE t.tenant_id = $1 AND t.public_id = $2",
                    [tenant_id.into(), task_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("task {task_public_id}")))?;

            let task_id: i64 = existing.try_get("", "id")?;
            let bpid_str: String = existing.try_get("", "board_public_id")?;
            let bpid = parse_sqlite_uuid(&bpid_str)?;
            let title: String = input.title.unwrap_or(existing.try_get("", "title")?);
            let description: String = input
                .description
                .unwrap_or(existing.try_get("", "description")?);
            let plan: String = input.plan.unwrap_or(existing.try_get("", "plan")?);
            let status_code: i16 = input
                .status_code
                .map(TaskStatusCode::as_i16)
                .unwrap_or(existing.try_get("", "status_code")?);
            let priority_code: i16 = input
                .priority_code
                .map(PriorityCode::as_i16)
                .unwrap_or(existing.try_get("", "priority_code")?);
            let domain_code: i16 = input
                .domain_code
                .map(DomainCode::as_i16)
                .unwrap_or(existing.try_get("", "domain_code")?);
            let assigned_to: String = input
                .assigned_to
                .unwrap_or(existing.try_get("", "assigned_to")?);
            let branch: Option<String> = input.branch.or(existing.try_get("", "branch")?);
            let touched: String = touched_json.unwrap_or(existing.try_get("", "touched_paths")?);

            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE tasks
                     SET title = $1, description = $2, plan = $3, status_code = $4,
                         priority_code = $5, domain_code = $6, assigned_to = $7,
                         branch = $8, touched_paths = $9, updated_at = $10
                     WHERE id = $11
                     RETURNING public_id, title, description, plan, status_code, priority_code,
                               domain_code, assigned_to, branch, touched_paths, gh_item_id,
                               gh_issue_number, created_at, updated_at",
                    [
                        title.into(),
                        description.into(),
                        plan.into(),
                        status_code.into(),
                        priority_code.into(),
                        domain_code.into(),
                        assigned_to.into(),
                        branch.into(),
                        touched.into(),
                        now.into(),
                        task_id.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("task {task_public_id}")))?;

            sqlite_row_to_task(&row, tenant_public_id, bpid)
        })
    })
    .await
}

/// Creates a task note in SQLite.
pub(crate) async fn create_task_note(
    db: &ScopedDb,
    input: CreateTaskNoteInput,
) -> DbResult<TaskNoteRecord> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let task_public_id = input.task_public_id;
    let kind = input.kind_code.unwrap_or(NoteKindCode::Context);
    let pid = Uuid::new_v4();
    let now = sqlite_now_rfc3339();

    db.with_tx(|tx| {
        Box::pin(async move {
            let t_row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT id FROM tasks WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), task_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("task {task_public_id}")))?;
            let task_id: i64 = t_row.try_get("", "id")?;

            tx.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO task_notes (public_id, tenant_id, task_id, author, kind_code, content, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
                [
                    pid.to_string().into(),
                    tenant_id.into(),
                    task_id.into(),
                    input.author.clone().into(),
                    kind.as_i16().into(),
                    input.content.clone().into(),
                    now.clone().into(),
                ],
            ))
            .await
            .map_err(DbError::from_db_err)?;

            Ok(TaskNoteRecord {
                public_id: pid,
                tenant_public_id,
                task_public_id,
                author: input.author,
                kind_code: kind,
                content: input.content,
                created_at: parse_sqlite_ts(&now),
            })
        })
    })
    .await
}

/// Lists active architectural rules in SQLite.
pub(crate) async fn list_arch_rules(
    db: &ScopedDb,
    workspace_id: Option<&str>,
    include_deprecated: bool,
) -> DbResult<Vec<ArchRuleRecord>> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let ws = workspace_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let active = RecordStatus::Active.as_i16();

    db.with_tx(|tx| {
        Box::pin(async move {
            let rows = tx
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT r.public_id, tm.public_id AS team_public_id, u.public_id AS owner_user_public_id,
                            r.workspace_id, r.scope_code, r.domain_code, r.severity_code, r.status_code,
                            r.code, r.title, r.description, r.pattern_glob, r.match_expression,
                            r.blocking, r.tags, r.created_at, r.updated_at
                     FROM arch_rules r
                     LEFT JOIN teams tm ON tm.id = r.team_id
                     LEFT JOIN users u ON u.id = r.owner_user_id
                     WHERE r.tenant_id = $1
                       AND ($2 = 1 OR r.status_code = $3)
                       AND ($4 IS NULL OR r.workspace_id = $4 OR (r.scope_code = $5 AND r.workspace_id = ''))
                     ORDER BY r.severity_code DESC, r.code ASC",
                    [
                        tenant_id.into(),
                        i32::from(include_deprecated).into(),
                        active.into(),
                        ws.into(),
                        ScopeCode::Tenant.as_i16().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let pid: String = row.try_get("", "public_id")?;
                let sc: i16 = row.try_get("", "scope_code")?;
                let dom: i16 = row.try_get("", "domain_code")?;
                let sev: i16 = row.try_get("", "severity_code")?;
                let st: i16 = row.try_get("", "status_code")?;
                let blk: i32 = row.try_get("", "blocking")?;
                let tags_s: String = row.try_get("", "tags")?;
                let cr: String = row.try_get("", "created_at")?;
                let up: String = row.try_get("", "updated_at")?;
                out.push(ArchRuleRecord {
                    public_id: parse_sqlite_uuid(&pid)?,
                    tenant_public_id,
                    team_public_id: opt_uuid(&row, "team_public_id")?,
                    owner_user_public_id: opt_uuid(&row, "owner_user_public_id")?,
                    workspace_id: row.try_get("", "workspace_id")?,
                    scope_code: ScopeCode::try_from(sc)?,
                    domain_code: DomainCode::try_from(dom)?,
                    severity_code: SeverityCode::try_from(sev)?,
                    status_code: RecordStatus::try_from(st)?,
                    code: row.try_get("", "code")?,
                    title: row.try_get("", "title")?,
                    description: row.try_get("", "description")?,
                    pattern_glob: row.try_get("", "pattern_glob")?,
                    match_expression: row.try_get("", "match_expression")?,
                    blocking: blk != 0,
                    tags: decode_string_array(&tags_s),
                    created_at: parse_sqlite_ts(&cr),
                    updated_at: parse_sqlite_ts(&up),
                });
            }
            Ok(out)
        })
    })
    .await
}

fn sqlite_row_to_doc_watch(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<DocWatchRecord> {
    let pid: String = row.try_get("", "public_id")?;
    let sev: i16 = row.try_get("", "severity_code")?;
    let st: i16 = row.try_get("", "status_code")?;
    let globs_s: String = row.try_get("", "watched_code_globs")?;
    let ver_s: Option<String> = row.try_get("", "last_verified_at")?;
    let up: String = row.try_get("", "updated_at")?;
    Ok(DocWatchRecord {
        public_id: parse_sqlite_uuid(&pid)?,
        tenant_public_id,
        workspace_path: row.try_get("", "workspace_path")?,
        title: row.try_get("", "title")?,
        doc_path: row.try_get("", "doc_path")?,
        watched_code_globs: decode_string_array(&globs_s),
        expected_section: row.try_get("", "expected_section")?,
        severity_code: SeverityCode::try_from(sev)?,
        status_code: RecordStatus::try_from(st)?,
        dirty_touches: row.try_get("", "dirty_touches")?,
        last_doc_hash: row.try_get("", "last_doc_hash")?,
        last_code_hash: row.try_get("", "last_code_hash")?,
        last_verified_at: ver_s.as_deref().map(parse_sqlite_ts),
        updated_at: parse_sqlite_ts(&up),
    })
}

/// Upserts a documentation staleness watch in SQLite keyed on `(tenant_id, workspace_path, doc_path)`.
pub(crate) async fn upsert_doc_watch(
    db: &ScopedDb,
    input: UpsertDocWatchInput,
) -> DbResult<DocWatchRecord> {
    let doc_path = input.doc_path.trim().to_string();
    let title = input.title.trim().to_string();
    if title.is_empty() || doc_path.is_empty() {
        return Err(DbError::InvalidInput(
            "doc watch title and doc_path cannot be empty".to_string(),
        ));
    }
    let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
    let severity = input.severity_code.unwrap_or(SeverityCode::Warning);
    let globs_json = encode_string_array(&input.watched_code_globs);
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let pid = Uuid::new_v4();
    let now = sqlite_now_rfc3339();

    db.with_tx(|tx| {
        Box::pin(async move {
            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO doc_watches (
                        public_id, tenant_id, workspace_path, title, doc_path,
                        watched_code_globs, expected_section, severity_code, status_code, updated_at
                    ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                    ON CONFLICT (tenant_id, workspace_path, doc_path) DO UPDATE
                       SET title = excluded.title,
                           watched_code_globs = excluded.watched_code_globs,
                           expected_section = excluded.expected_section,
                           severity_code = excluded.severity_code,
                           status_code = excluded.status_code,
                           updated_at = excluded.updated_at
                    RETURNING public_id, workspace_path, title, doc_path, watched_code_globs,
                              expected_section, severity_code, status_code, dirty_touches,
                              last_doc_hash, last_code_hash, last_verified_at, updated_at",
                    [
                        pid.to_string().into(),
                        tenant_id.into(),
                        workspace_path.into(),
                        title.into(),
                        doc_path.into(),
                        globs_json.into(),
                        input.expected_section.into(),
                        severity.as_i16().into(),
                        RecordStatus::Active.as_i16().into(),
                        now.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound("failed to upsert doc watch".to_string()))?;
            sqlite_row_to_doc_watch(&row, tenant_public_id)
        })
    })
    .await
}

/// Increments `dirty_touches` and records `last_code_hash` on a SQLite doc watch.
pub(crate) async fn touch_doc_watch(
    db: &ScopedDb,
    watch_public_id: Uuid,
    code_hash: &str,
) -> DbResult<DocWatchRecord> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let code_hash = code_hash.to_string();
    let now = sqlite_now_rfc3339();
    db.with_tx(|tx| {
        Box::pin(async move {
            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE doc_watches
                     SET dirty_touches = dirty_touches + 1,
                         last_code_hash = $1,
                         updated_at = $2
                     WHERE tenant_id = $3 AND public_id = $4
                     RETURNING public_id, workspace_path, title, doc_path, watched_code_globs,
                               expected_section, severity_code, status_code, dirty_touches,
                               last_doc_hash, last_code_hash, last_verified_at, updated_at",
                    [
                        code_hash.into(),
                        now.into(),
                        tenant_id.into(),
                        watch_public_id.to_string().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("doc_watch {watch_public_id}")))?;
            sqlite_row_to_doc_watch(&row, tenant_public_id)
        })
    })
    .await
}

/// Resets `dirty_touches` and stamps `last_verified_at` on a SQLite doc watch.
pub(crate) async fn mark_doc_watch_verified(
    db: &ScopedDb,
    watch_public_id: Uuid,
    doc_hash: &str,
    code_hash: Option<&str>,
) -> DbResult<DocWatchRecord> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let doc_hash = doc_hash.to_string();
    let code_hash = code_hash.map(ToString::to_string);
    let now = sqlite_now_rfc3339();
    db.with_tx(|tx| {
        Box::pin(async move {
            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE doc_watches
                     SET dirty_touches = 0,
                         last_doc_hash = $1,
                         last_code_hash = COALESCE($2, last_code_hash),
                         last_verified_at = $3,
                         updated_at = $3
                     WHERE tenant_id = $4 AND public_id = $5
                     RETURNING public_id, workspace_path, title, doc_path, watched_code_globs,
                               expected_section, severity_code, status_code, dirty_touches,
                               last_doc_hash, last_code_hash, last_verified_at, updated_at",
                    [
                        doc_hash.into(),
                        code_hash.into(),
                        now.into(),
                        tenant_id.into(),
                        watch_public_id.to_string().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("doc_watch {watch_public_id}")))?;
            sqlite_row_to_doc_watch(&row, tenant_public_id)
        })
    })
    .await
}

/// Lists doc watches in SQLite.
pub(crate) async fn list_doc_watches(
    db: &ScopedDb,
    workspace_path: Option<&str>,
) -> DbResult<Vec<DocWatchRecord>> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let ws = workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    db.with_tx(|tx| {
        Box::pin(async move {
            let rows = tx
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT public_id, workspace_path, title, doc_path, watched_code_globs,
                            expected_section, severity_code, status_code, dirty_touches,
                            last_doc_hash, last_code_hash, last_verified_at, updated_at
                     FROM doc_watches
                     WHERE tenant_id = $1
                       AND ($2 IS NULL OR workspace_path = '' OR workspace_path = $2)
                     ORDER BY updated_at DESC",
                    [tenant_id.into(), ws.into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                out.push(sqlite_row_to_doc_watch(&row, tenant_public_id)?);
            }
            Ok(out)
        })
    })
    .await
}

/// Creates a handoff in SQLite.
pub(crate) async fn create_handoff(
    db: &ScopedDb,
    input: CreateHandoffInput,
) -> DbResult<HandoffRecord> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let user_id = db.scope.user_id;
    let user_public_id = db.scope.user_public_id;
    let scope_code = input.scope_code.unwrap_or(ScopeCode::Team);
    let from_harness = input.from_harness.unwrap_or(HarnessKind::GenericMcp);
    let to_harness = input.to_harness.unwrap_or(HarnessKind::GenericMcp);
    let pid = Uuid::new_v4();
    let now = sqlite_now_rfc3339();
    let expires_str = input.expires_at.and_then(|ts| {
        ts.format(&time::format_description::well_known::Rfc3339)
            .ok()
    });
    let ws = input.workspace_path.unwrap_or_default();

    let to_session_id = input.to_session_id.unwrap_or_default();
    let from_pane_id = input.from_pane_id.unwrap_or_default();
    let to_pane_id = input.to_pane_id.unwrap_or_default();

    db.with_tx(|tx| {
        Box::pin(async move {
            tx.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO handoffs (
                    public_id, tenant_id, owner_user_id, scope_code, workspace_path,
                    from_session_id, to_session_id, from_pane_id, to_pane_id,
                    from_harness, to_harness, status_code, title, summary,
                    open_files, next_steps, blocker_notes, task_ids, memory_ids,
                    created_at, expires_at
                ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21)",
                [
                    pid.to_string().into(),
                    tenant_id.into(),
                    Some(user_id).into(),
                    scope_code.as_i16().into(),
                    ws.clone().into(),
                    input.from_session_id.clone().into(),
                    to_session_id.clone().into(),
                    from_pane_id.clone().into(),
                    to_pane_id.clone().into(),
                    from_harness.as_i16().into(),
                    to_harness.as_i16().into(),
                    RecordStatus::Active.as_i16().into(),
                    input.title.clone().into(),
                    input.summary.clone().into(),
                    encode_string_array(&input.open_files).into(),
                    encode_string_array(&input.next_steps).into(),
                    encode_string_array(&input.blocker_notes).into(),
                    encode_string_array(&input.task_ids).into(),
                    encode_string_array(&input.memory_ids).into(),
                    now.clone().into(),
                    expires_str.into(),
                ],
            ))
            .await
            .map_err(DbError::from_db_err)?;

            Ok(HandoffRecord {
                public_id: pid,
                tenant_public_id,
                team_public_id: input.team_public_id,
                owner_user_public_id: Some(user_public_id),
                scope_code,
                workspace_path: ws,
                from_session_id: input.from_session_id,
                to_session_id,
                from_pane_id,
                to_pane_id,
                from_harness,
                to_harness,
                status_code: RecordStatus::Active,
                title: input.title,
                summary: input.summary,
                open_files: input.open_files,
                next_steps: input.next_steps,
                blocker_notes: input.blocker_notes,
                task_ids: input.task_ids,
                memory_ids: input.memory_ids,
                created_at: parse_sqlite_ts(&now),
                expires_at: input.expires_at,
            })
        })
    })
    .await
}

fn sqlite_row_to_handoff(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<HandoffRecord> {
    let pid: String = row.try_get("", "public_id")?;
    let sc: i16 = row.try_get("", "scope_code")?;
    let fh: i16 = row.try_get("", "from_harness")?;
    let th: i16 = row.try_get("", "to_harness")?;
    let st: i16 = row.try_get("", "status_code")?;
    let of: String = row.try_get("", "open_files")?;
    let ns: String = row.try_get("", "next_steps")?;
    let bn: String = row.try_get("", "blocker_notes")?;
    let ti: String = row.try_get("", "task_ids")?;
    let mi: String = row.try_get("", "memory_ids")?;
    let cr: String = row.try_get("", "created_at")?;
    let ex: Option<String> = row.try_get("", "expires_at")?;
    Ok(HandoffRecord {
        public_id: parse_sqlite_uuid(&pid)?,
        tenant_public_id,
        team_public_id: opt_uuid(row, "team_public_id")?,
        owner_user_public_id: opt_uuid(row, "owner_user_public_id")?,
        scope_code: ScopeCode::try_from(sc)?,
        workspace_path: row.try_get("", "workspace_path")?,
        from_session_id: row.try_get("", "from_session_id")?,
        to_session_id: row.try_get("", "to_session_id")?,
        from_pane_id: row.try_get("", "from_pane_id")?,
        to_pane_id: row.try_get("", "to_pane_id")?,
        from_harness: HarnessKind::try_from(fh)?,
        to_harness: HarnessKind::try_from(th)?,
        status_code: RecordStatus::try_from(st)?,
        title: row.try_get("", "title")?,
        summary: row.try_get("", "summary")?,
        open_files: decode_string_array(&of),
        next_steps: decode_string_array(&ns),
        blocker_notes: decode_string_array(&bn),
        task_ids: decode_string_array(&ti),
        memory_ids: decode_string_array(&mi),
        created_at: parse_sqlite_ts(&cr),
        expires_at: ex.as_deref().map(parse_sqlite_ts),
    })
}

/// Fetches active non-expired handoffs scoped to `workspace_path` (unaddressed only)
/// OR explicitly addressed to `(session_id, pane_id)` (unicast allowed cross-repo).
pub(crate) async fn fetch_pending_handoffs_scoped(
    tx: &DatabaseTransaction,
    tenant_id: i64,
    tenant_public_id: Uuid,
    workspace_path: Option<&str>,
    session_id: Option<&str>,
    pane_id: Option<&str>,
    limit: i64,
) -> DbResult<Vec<HandoffRecord>> {
    let ws = workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let sid = session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let pid = pane_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let now = sqlite_now_rfc3339();
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT h.public_id, tm.public_id AS team_public_id, u.public_id AS owner_user_public_id,
                    h.scope_code, h.workspace_path, h.from_session_id, h.to_session_id,
                    h.from_pane_id, h.to_pane_id, h.from_harness, h.to_harness, h.status_code,
                    h.title, h.summary, h.open_files, h.next_steps, h.blocker_notes,
                    h.task_ids, h.memory_ids, h.created_at, h.expires_at
             FROM handoffs h
             LEFT JOIN teams tm ON tm.id = h.team_id
             LEFT JOIN users u ON u.id = h.owner_user_id
             WHERE h.tenant_id = $1
               AND h.status_code = $2
               AND (h.expires_at IS NULL OR h.expires_at > $3)
               AND (
                   ($4 IS NULL)
                   OR (h.to_session_id = '' AND h.to_pane_id = '' AND h.workspace_path = $4)
                   OR ($5 IS NOT NULL AND h.to_session_id = $5)
                   OR ($6 IS NOT NULL AND h.to_pane_id = $6)
               )
             ORDER BY h.created_at DESC
             LIMIT $7",
            [
                tenant_id.into(),
                RecordStatus::Active.as_i16().into(),
                now.into(),
                ws.into(),
                sid.into(),
                pid.into(),
                limit.clamp(1, 200).into(),
            ],
        ))
        .await
        .map_err(DbError::from_db_err)?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(sqlite_row_to_handoff(&row, tenant_public_id)?);
    }
    Ok(out)
}

/// Fetches open Kanban tasks strictly scoped to `workspace_path` when `Some`.
pub(crate) async fn fetch_open_tasks_for_workspace(
    tx: &DatabaseTransaction,
    tenant_id: i64,
    tenant_public_id: Uuid,
    workspace_path: Option<&str>,
    allowed_domains: &BTreeSet<i16>,
    limit: i64,
) -> DbResult<Vec<TaskRecord>> {
    if allowed_domains.is_empty() {
        return Ok(Vec::new());
    }
    let ws = workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT t.public_id, b.public_id AS board_public_id, t.title, t.description,
                    t.plan, t.status_code, t.priority_code, t.domain_code, t.assigned_to,
                    t.branch, t.touched_paths, t.gh_item_id, t.gh_issue_number,
                    t.created_at, t.updated_at
             FROM tasks t
             JOIN boards b ON b.id = t.board_id
             WHERE t.tenant_id = $1
               AND t.status_code IN (1, 2, 3, 4, 5)
               AND ($2 IS NULL OR b.workspace_path = $2)
             ORDER BY t.priority_code DESC, t.updated_at DESC",
            [tenant_id.into(), ws.into()],
        ))
        .await
        .map_err(DbError::from_db_err)?;

    let cap = usize::try_from(limit.clamp(1, 200)).unwrap_or(20);
    let mut out = Vec::new();
    for row in rows {
        let dom: i16 = row.try_get("", "domain_code")?;
        if !allowed_domains.contains(&dom) {
            continue;
        }
        let bpid_str: String = row.try_get("", "board_public_id")?;
        let bpid = parse_sqlite_uuid(&bpid_str)?;
        out.push(sqlite_row_to_task(&row, tenant_public_id, bpid)?);
        if out.len() >= cap {
            break;
        }
    }
    Ok(out)
}

/// Lists handoffs in SQLite with strict cross-repo isolation except for explicitly addressed unicast handoffs.
pub(crate) async fn list_handoffs_scoped(
    db: &ScopedDb,
    workspace_path: Option<&str>,
    session_id: Option<&str>,
    pane_id: Option<&str>,
    include_expired: bool,
) -> DbResult<Vec<HandoffRecord>> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let ws = workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let sid = session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let pid = pane_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let now = sqlite_now_rfc3339();

    db.with_tx(|tx| {
        Box::pin(async move {
            let rows = tx
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT h.public_id, tm.public_id AS team_public_id, u.public_id AS owner_user_public_id,
                            h.scope_code, h.workspace_path, h.from_session_id, h.to_session_id,
                            h.from_pane_id, h.to_pane_id, h.from_harness, h.to_harness, h.status_code,
                            h.title, h.summary, h.open_files, h.next_steps, h.blocker_notes,
                            h.task_ids, h.memory_ids, h.created_at, h.expires_at
                     FROM handoffs h
                     LEFT JOIN teams tm ON tm.id = h.team_id
                     LEFT JOIN users u ON u.id = h.owner_user_id
                     WHERE h.tenant_id = $1
                       AND ($2 = 1 OR (h.status_code = $3 AND (h.expires_at IS NULL OR h.expires_at > $4)))
                       AND (
                           ($5 IS NULL)
                           OR (h.to_session_id = '' AND h.to_pane_id = '' AND h.workspace_path = $5)
                           OR ($6 IS NOT NULL AND h.to_session_id = $6)
                           OR ($7 IS NOT NULL AND h.to_pane_id = $7)
                       )
                     ORDER BY h.created_at DESC",
                    [
                        tenant_id.into(),
                        i32::from(include_expired).into(),
                        RecordStatus::Active.as_i16().into(),
                        now.into(),
                        ws.into(),
                        sid.into(),
                        pid.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                out.push(sqlite_row_to_handoff(&row, tenant_public_id)?);
            }
            Ok(out)
        })
    })
    .await
}
