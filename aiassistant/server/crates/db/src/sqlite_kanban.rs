//! Embedded SQLite implementation of core Kanban (`boards`, `tasks`, `task_notes`),
//! `handoffs`, `doc_watches`, `arch_rules`, `packages`, and `rule_proposals`
//! operations for zero-Docker local mode.

use std::collections::BTreeSet;

use aa_protocol::enums::{
    DomainCode, HarnessKind, LessonKindCode, NoteKindCode, PackageStatusCode, PriorityCode,
    ProposalStatusCode, RecordStatus, ScopeCode, SeverityCode, TaskStatusCode,
};
use sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, QueryResult, Statement};
use uuid::Uuid;

use crate::error::{DbError, DbResult};
use crate::memory::validate_embedding;
use crate::models::{
    ArchRuleRecord, BoardRecord, CreateArchRuleInput, CreateBoardInput, CreateHandoffInput,
    CreatePackageInput, CreateRuleProposalInput, CreateTaskInput, CreateTaskNoteInput,
    DocWatchRecord, GithubTaskUpsert, GithubUpsertOutcome, HandoffRecord, PackageRecord,
    RuleProposalRecord, TaskFilter, TaskNoteRecord, TaskRecord, UpdateArchRuleInput,
    UpdateTaskInput, UpsertDocWatchInput,
};
use crate::scope::ScopedDb;
use crate::sqlite_vec::{
    decode_string_array, encode_embedding_blob, encode_string_array, parse_sqlite_ts,
    parse_sqlite_uuid, sqlite_now_rfc3339,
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

fn sqlite_row_to_task_note(
    row: &QueryResult,
    tenant_public_id: Uuid,
    task_public_id: Uuid,
) -> DbResult<TaskNoteRecord> {
    let pid: String = row.try_get("", "public_id")?;
    let kind_i16: i16 = row.try_get("", "kind_code")?;
    let cr: String = row.try_get("", "created_at")?;
    Ok(TaskNoteRecord {
        public_id: parse_sqlite_uuid(&pid)?,
        tenant_public_id,
        task_public_id,
        author: row.try_get("", "author")?,
        kind_code: NoteKindCode::try_from(kind_i16)?,
        content: row.try_get("", "content")?,
        created_at: parse_sqlite_ts(&cr),
    })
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

fn sqlite_row_to_arch_rule_base(
    row: &QueryResult,
    tenant_public_id: Uuid,
) -> DbResult<ArchRuleRecord> {
    let pid: String = row.try_get("", "public_id")?;
    let sc: i16 = row.try_get("", "scope_code")?;
    let dom: i16 = row.try_get("", "domain_code")?;
    let sev: i16 = row.try_get("", "severity_code")?;
    let st: i16 = row.try_get("", "status_code")?;
    let blk: i32 = row.try_get("", "blocking")?;
    let tags_s: String = row.try_get("", "tags")?;
    let cr: String = row.try_get("", "created_at")?;
    let up: String = row.try_get("", "updated_at")?;
    Ok(ArchRuleRecord {
        public_id: parse_sqlite_uuid(&pid)?,
        tenant_public_id,
        team_public_id: None,
        owner_user_public_id: None,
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
    })
}

fn sqlite_row_to_handoff_base(
    row: &QueryResult,
    tenant_public_id: Uuid,
) -> DbResult<HandoffRecord> {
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
        team_public_id: None,
        owner_user_public_id: None,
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

fn sqlite_row_to_package_base(
    row: &QueryResult,
    tenant_public_id: Uuid,
) -> DbResult<PackageRecord> {
    let pid: String = row.try_get("", "public_id")?;
    let sc: i16 = row.try_get("", "scope_code")?;
    let dom: i16 = row.try_get("", "domain_code")?;
    let st: i16 = row.try_get("", "package_status")?;
    let globs_s: String = row.try_get("", "trigger_globs")?;
    let src_s: String = row.try_get("", "source_memory_ids")?;
    let rules_s: String = row.try_get("", "rule_ids")?;
    let cr: String = row.try_get("", "created_at")?;
    let up: String = row.try_get("", "updated_at")?;
    Ok(PackageRecord {
        public_id: parse_sqlite_uuid(&pid)?,
        tenant_public_id,
        team_public_id: None,
        owner_user_public_id: None,
        workspace_path: row.try_get("", "workspace_path")?,
        slug: row.try_get("", "slug")?,
        name: row.try_get("", "name")?,
        version: row.try_get("", "version")?,
        summary: row.try_get("", "summary")?,
        instructions_markdown: row.try_get("", "instructions_markdown")?,
        scope_code: ScopeCode::try_from(sc)?,
        domain_code: DomainCode::try_from(dom)?,
        package_status: PackageStatusCode::try_from(st)?,
        trigger_globs: decode_string_array(&globs_s),
        source_memory_ids: decode_string_array(&src_s),
        rule_ids: decode_string_array(&rules_s),
        created_at: parse_sqlite_ts(&cr),
        updated_at: parse_sqlite_ts(&up),
    })
}

fn sqlite_row_to_rule_proposal_base(
    row: &QueryResult,
    tenant_public_id: Uuid,
) -> DbResult<RuleProposalRecord> {
    let pid: String = row.try_get("", "public_id")?;
    let sc: i16 = row.try_get("", "scope_code")?;
    let lk: i16 = row.try_get("", "lesson_kind")?;
    let sev: i16 = row.try_get("", "severity_code")?;
    let st: i16 = row.try_get("", "proposal_status")?;
    let src_s: String = row.try_get("", "source_memory_ids")?;
    let cr: String = row.try_get("", "created_at")?;
    Ok(RuleProposalRecord {
        public_id: parse_sqlite_uuid(&pid)?,
        tenant_public_id,
        team_public_id: None,
        owner_user_public_id: None,
        scope_code: ScopeCode::try_from(sc)?,
        workspace_path: row.try_get("", "workspace_path")?,
        title: row.try_get("", "title")?,
        rationale: row.try_get("", "rationale")?,
        proposed_rule_code: row.try_get("", "proposed_rule_code")?,
        proposed_pattern_glob: row.try_get("", "proposed_pattern_glob")?,
        proposed_match_expression: row.try_get("", "proposed_match_expression")?,
        lesson_kind: LessonKindCode::try_from(lk)?,
        severity_code: SeverityCode::try_from(sev)?,
        proposal_status: ProposalStatusCode::try_from(st)?,
        source_memory_ids: decode_string_array(&src_s),
        confidence: row.try_get("", "confidence")?,
        created_at: parse_sqlite_ts(&cr),
    })
}

async fn resolve_scope_owners(
    tx: &DatabaseTransaction,
    tenant_id: i64,
    user_id: i64,
    default_team_ids: &[i64],
    scope_code: ScopeCode,
    team_public_id: Option<Uuid>,
    kind_label: &str,
) -> DbResult<(Option<i64>, Option<i64>)> {
    let team_id = match scope_code {
        ScopeCode::Team => Some(
            ScopedDb::resolve_team_internal_id(tx, tenant_id, default_team_ids, team_public_id)
                .await?
                .ok_or_else(|| {
                    DbError::InvalidInput(format!(
                        "Team-scoped {kind_label} requires team membership"
                    ))
                })?,
        ),
        ScopeCode::Workspace => {
            ScopedDb::resolve_team_internal_id(tx, tenant_id, default_team_ids, team_public_id)
                .await?
        }
        _ => None,
    };
    let owner_id = matches!(scope_code, ScopeCode::User | ScopeCode::Session).then_some(user_id);
    Ok((team_id, owner_id))
}

/// Links a board to an organization-level GitHub Projects v2 board in SQLite.
pub(crate) async fn set_board_github_project(
    db: &ScopedDb,
    board_public_id: Uuid,
    gh_org: &str,
    gh_project_number: i64,
) -> DbResult<BoardRecord> {
    let org = gh_org.trim().to_string();
    if org.is_empty() {
        return Err(DbError::InvalidInput("gh_org cannot be empty".to_string()));
    }
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let now = sqlite_now_rfc3339();
    db.with_tx(|tx| {
        Box::pin(async move {
            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE boards
                     SET gh_org = $1, gh_project_number = $2, updated_at = $3
                     WHERE tenant_id = $4 AND public_id = $5
                     RETURNING public_id, workspace_path, name, repo, gh_org,
                               gh_project_number, created_at, updated_at",
                    [
                        org.into(),
                        gh_project_number.into(),
                        now.into(),
                        tenant_id.into(),
                        board_public_id.to_string().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("board {board_public_id}")))?;
            sqlite_row_to_board(&row, tenant_public_id)
        })
    })
    .await
}

/// Deletes a Kanban board and cascades to its tasks and notes in SQLite.
pub(crate) async fn delete_board(db: &ScopedDb, board_public_id: Uuid) -> DbResult<()> {
    let tenant_id = db.scope.tenant_id;
    db.with_tx(|tx| {
        Box::pin(async move {
            let res = tx
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "DELETE FROM boards WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), board_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;
            if res.rows_affected() == 0 {
                return Err(DbError::NotFound(format!("board {board_public_id}")));
            }
            Ok(())
        })
    })
    .await
}

/// Deletes a Kanban task and cascades to its task notes in SQLite.
pub(crate) async fn delete_task(db: &ScopedDb, task_public_id: Uuid) -> DbResult<()> {
    let tenant_id = db.scope.tenant_id;
    db.with_tx(|tx| {
        Box::pin(async move {
            let res = tx
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "DELETE FROM tasks WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), task_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;
            if res.rows_affected() == 0 {
                return Err(DbError::NotFound(format!("task {task_public_id}")));
            }
            Ok(())
        })
    })
    .await
}

/// Upserts a remote GitHub Projects v2 item into `tasks` in SQLite.
pub(crate) async fn upsert_task_from_github(
    db: &ScopedDb,
    input: GithubTaskUpsert,
) -> DbResult<GithubUpsertOutcome> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let title = input.title.trim().to_string();
    if title.is_empty() {
        return Err(DbError::InvalidInput(
            "github task title cannot be empty".to_string(),
        ));
    }
    let now = sqlite_now_rfc3339();

    db.with_tx(|tx| {
        Box::pin(async move {
            let board_row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT id FROM boards WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), input.board_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("board {}", input.board_public_id)))?;
            let board_id: i64 = board_row.try_get("", "id")?;

            let existing_row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT public_id, title, description, plan, status_code, priority_code,
                            domain_code, assigned_to, branch, touched_paths, gh_item_id,
                            gh_issue_number, created_at, updated_at
                     FROM tasks
                     WHERE tenant_id = $1 AND board_id = $2 AND gh_item_id = $3
                     LIMIT 1",
                    [
                        tenant_id.into(),
                        board_id.into(),
                        input.gh_item_id.clone().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?;

            if let Some(existing) = existing_row {
                let prev = sqlite_row_to_task(&existing, tenant_public_id, input.board_public_id)?;
                let next_priority = input.priority_code.unwrap_or(prev.priority_code);
                let next_assignee = input
                    .assigned_to
                    .clone()
                    .unwrap_or_else(|| prev.assigned_to.clone());
                let next_issue = input.gh_issue_number.or(prev.gh_issue_number);

                let changed = prev.title != title
                    || prev.description != input.description
                    || prev.status_code != input.status_code
                    || prev.priority_code != next_priority
                    || prev.assigned_to != next_assignee
                    || prev.gh_issue_number != next_issue;

                if !changed {
                    return Ok(GithubUpsertOutcome {
                        task: prev,
                        changed: false,
                    });
                }

                let updated = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "UPDATE tasks
                         SET title = $1,
                             description = $2,
                             status_code = $3,
                             priority_code = $4,
                             assigned_to = $5,
                             gh_issue_number = $6,
                             updated_at = $7
                         WHERE tenant_id = $8 AND public_id = $9
                         RETURNING public_id, title, description, plan, status_code,
                                   priority_code, domain_code, assigned_to, branch,
                                   touched_paths, gh_item_id, gh_issue_number,
                                   created_at, updated_at",
                        [
                            title.into(),
                            input.description.into(),
                            input.status_code.as_i16().into(),
                            next_priority.as_i16().into(),
                            next_assignee.into(),
                            next_issue.into(),
                            now.into(),
                            tenant_id.into(),
                            prev.public_id.to_string().into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("task {}", prev.public_id)))?;
                let task = sqlite_row_to_task(&updated, tenant_public_id, input.board_public_id)?;
                return Ok(GithubUpsertOutcome {
                    task,
                    changed: true,
                });
            }

            let pid = Uuid::new_v4();
            let priority = input.priority_code.unwrap_or(PriorityCode::Medium);
            let assignee = input
                .assigned_to
                .unwrap_or_else(|| "unassigned".to_string());
            let inserted = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO tasks (
                        public_id, tenant_id, board_id, title, description, plan, status_code,
                        priority_code, domain_code, assigned_to, touched_paths, gh_item_id,
                        gh_issue_number, created_at, updated_at
                    ) VALUES ($1, $2, $3, $4, $5, '', $6, $7, $8, $9, '[]', $10, $11, $12, $12)
                    RETURNING public_id, title, description, plan, status_code,
                              priority_code, domain_code, assigned_to, branch,
                              touched_paths, gh_item_id, gh_issue_number,
                              created_at, updated_at",
                    [
                        pid.to_string().into(),
                        tenant_id.into(),
                        board_id.into(),
                        title.into(),
                        input.description.into(),
                        input.status_code.as_i16().into(),
                        priority.as_i16().into(),
                        DomainCode::Ea.as_i16().into(),
                        assignee.into(),
                        input.gh_item_id.into(),
                        input.gh_issue_number.into(),
                        now.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound("failed to upsert task".to_string()))?;
            let task = sqlite_row_to_task(&inserted, tenant_public_id, input.board_public_id)?;
            Ok(GithubUpsertOutcome {
                task,
                changed: true,
            })
        })
    })
    .await
}

/// Associates an existing local task with its remote GitHub Projects v2 item ID in SQLite.
pub(crate) async fn mark_task_synced(
    db: &ScopedDb,
    task_public_id: Uuid,
    gh_item_id: &str,
    gh_issue_number: Option<i64>,
) -> DbResult<TaskRecord> {
    let item_id = gh_item_id.trim().to_string();
    if item_id.is_empty() {
        return Err(DbError::InvalidInput(
            "gh_item_id cannot be empty".to_string(),
        ));
    }
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let now = sqlite_now_rfc3339();
    db.with_tx(|tx| {
        Box::pin(async move {
            let meta = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT t.id, b.public_id AS board_public_id
                     FROM tasks t
                     JOIN boards b ON b.id = t.board_id
                     WHERE t.tenant_id = $1 AND t.public_id = $2",
                    [tenant_id.into(), task_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("task {task_public_id}")))?;
            let task_id: i64 = meta.try_get("", "id")?;
            let bpid_str: String = meta.try_get("", "board_public_id")?;
            let board_public_id = parse_sqlite_uuid(&bpid_str)?;

            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE tasks
                     SET gh_item_id = $1,
                         gh_issue_number = COALESCE($2, gh_issue_number),
                         updated_at = $3
                     WHERE id = $4
                     RETURNING public_id, title, description, plan, status_code, priority_code,
                               domain_code, assigned_to, branch, touched_paths, gh_item_id,
                               gh_issue_number, created_at, updated_at",
                    [
                        item_id.into(),
                        gh_issue_number.into(),
                        now.into(),
                        task_id.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("task {task_public_id}")))?;
            sqlite_row_to_task(&row, tenant_public_id, board_public_id)
        })
    })
    .await
}

/// Lists all notes attached to `task_public_id` ordered chronologically in SQLite.
pub(crate) async fn list_task_notes(
    db: &ScopedDb,
    task_public_id: Uuid,
) -> DbResult<Vec<TaskNoteRecord>> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    db.with_tx(|tx| {
        Box::pin(async move {
            let task_row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT id FROM tasks WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), task_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("task {task_public_id}")))?;
            let task_id: i64 = task_row.try_get("", "id")?;

            let rows = tx
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT public_id, author, kind_code, content, created_at
                     FROM task_notes
                     WHERE tenant_id = $1 AND task_id = $2
                     ORDER BY created_at ASC, id ASC",
                    [tenant_id.into(), task_id.into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;

            let mut notes = Vec::with_capacity(rows.len());
            for row in rows {
                notes.push(sqlite_row_to_task_note(
                    &row,
                    tenant_public_id,
                    task_public_id,
                )?);
            }
            Ok(notes)
        })
    })
    .await
}

/// Updates a handoff's lifecycle status in SQLite.
pub(crate) async fn update_handoff_status(
    db: &ScopedDb,
    handoff_public_id: Uuid,
    status_code: RecordStatus,
) -> DbResult<HandoffRecord> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    db.with_tx(|tx| {
        Box::pin(async move {
            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE handoffs
                     SET status_code = $1
                     WHERE tenant_id = $2 AND public_id = $3
                     RETURNING public_id, scope_code, workspace_path, from_session_id,
                               to_session_id, from_pane_id, to_pane_id, from_harness,
                               to_harness, status_code, title, summary, open_files,
                               next_steps, blocker_notes, task_ids, memory_ids,
                               created_at, expires_at",
                    [
                        status_code.as_i16().into(),
                        tenant_id.into(),
                        handoff_public_id.to_string().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("handoff {handoff_public_id}")))?;
            sqlite_row_to_handoff_base(&row, tenant_public_id)
        })
    })
    .await
}

/// Creates or updates a documentation staleness watch in SQLite.
pub(crate) async fn upsert_doc_watch(
    db: &ScopedDb,
    input: UpsertDocWatchInput,
) -> DbResult<DocWatchRecord> {
    let doc_path = input.doc_path.trim().to_string();
    if input.title.trim().is_empty() || doc_path.is_empty() {
        return Err(DbError::InvalidInput(
            "doc watch title and doc_path cannot be empty".to_string(),
        ));
    }
    let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
    let severity = input.severity_code.unwrap_or(SeverityCode::Warning);
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let pid = Uuid::new_v4();
    let now = sqlite_now_rfc3339();
    let globs_json = encode_string_array(&input.watched_code_globs);

    db.with_tx(|tx| {
        Box::pin(async move {
            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO doc_watches (
                        public_id, tenant_id, workspace_path, title, doc_path, watched_code_globs,
                        expected_section, severity_code, status_code, updated_at
                    ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                    ON CONFLICT (tenant_id, workspace_path, doc_path) DO UPDATE
                       SET title = excluded.title,
                           watched_code_globs = excluded.watched_code_globs,
                           expected_section = excluded.expected_section,
                           severity_code = excluded.severity_code,
                           status_code = $9,
                           updated_at = $10
                    RETURNING public_id, workspace_path, title, doc_path,
                              watched_code_globs, expected_section, severity_code,
                              status_code, dirty_touches, last_doc_hash, last_code_hash,
                              last_verified_at, updated_at",
                    [
                        pid.to_string().into(),
                        tenant_id.into(),
                        workspace_path.into(),
                        input.title.trim().to_string().into(),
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

/// Increments `dirty_touches` and records `last_code_hash` in SQLite.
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
                     RETURNING public_id, workspace_path, title, doc_path,
                               watched_code_globs, expected_section, severity_code,
                               status_code, dirty_touches, last_doc_hash, last_code_hash,
                               last_verified_at, updated_at",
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

/// Marks a documentation watch verified in SQLite.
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
                     RETURNING public_id, workspace_path, title, doc_path,
                               watched_code_globs, expected_section, severity_code,
                               status_code, dirty_touches, last_doc_hash, last_code_hash,
                               last_verified_at, updated_at",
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

/// Deletes a documentation watch by UUID in SQLite.
pub(crate) async fn delete_doc_watch(db: &ScopedDb, watch_public_id: Uuid) -> DbResult<()> {
    let tenant_id = db.scope.tenant_id;
    db.with_tx(|tx| {
        Box::pin(async move {
            let res = tx
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "DELETE FROM doc_watches WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), watch_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;
            if res.rows_affected() == 0 {
                return Err(DbError::NotFound(format!("doc_watch {watch_public_id}")));
            }
            Ok(())
        })
    })
    .await
}

/// Creates an architectural rule in SQLite.
pub(crate) async fn create_arch_rule(
    db: &ScopedDb,
    input: CreateArchRuleInput,
) -> DbResult<ArchRuleRecord> {
    let code = input.code.trim().to_string();
    if code.is_empty() || input.title.trim().is_empty() {
        return Err(DbError::InvalidInput(
            "arch rule code and title cannot be empty".to_string(),
        ));
    }
    if input.pattern_glob.trim().is_empty() || input.match_expression.trim().is_empty() {
        return Err(DbError::InvalidInput(
            "arch rule pattern_glob and match_expression cannot be empty".to_string(),
        ));
    }
    let scope_code = input.scope_code.unwrap_or(ScopeCode::Workspace);
    if scope_code == ScopeCode::Tenant && !db.scope.can_admin_rules {
        return Err(DbError::PermissionDenied(
            "Tenant-scoped arch rule write requires rules:admin".to_string(),
        ));
    }
    let domain_code = input.domain_code.unwrap_or(DomainCode::Architecture);
    let severity_code = input.severity_code.unwrap_or(SeverityCode::Error);
    let _ = validate_embedding(input.embedding.as_ref())?;
    let embedding_blob: Option<Vec<u8>> = input.embedding.as_deref().map(encode_embedding_blob);
    let workspace_id = input.workspace_id.unwrap_or_default().trim().to_string();
    let tenant_id = db.scope.tenant_id;
    let user_id = db.scope.user_id;
    let default_team_ids = db.scope.team_ids.clone();
    let tenant_public_id = db.scope.tenant_public_id;
    let user_public_id = db.scope.user_public_id;
    let team_public_id = input.team_public_id;
    let pid = Uuid::new_v4();
    let now = sqlite_now_rfc3339();
    let tags_json = encode_string_array(&input.tags);

    db.with_tx(|tx| {
        Box::pin(async move {
            let (team_id, owner_id) = resolve_scope_owners(
                tx,
                tenant_id,
                user_id,
                &default_team_ids,
                scope_code,
                team_public_id,
                "rule",
            )
            .await?;

            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO arch_rules (
                        public_id, tenant_id, team_id, owner_user_id, workspace_id, scope_code,
                        domain_code, severity_code, status_code, code, title, description,
                        pattern_glob, match_expression, blocking, tags, embedding, created_at, updated_at
                    ) VALUES (
                        $1, $2, $3, $4, $5, $6,
                        $7, $8, $9, $10, $11, $12,
                        $13, $14, $15, $16, $17, $18, $18
                    )
                    RETURNING public_id, workspace_id, scope_code, domain_code, severity_code,
                              status_code, code, title, description, pattern_glob,
                              match_expression, blocking, tags, created_at, updated_at",
                    [
                        pid.to_string().into(),
                        tenant_id.into(),
                        team_id.into(),
                        owner_id.into(),
                        workspace_id.into(),
                        scope_code.as_i16().into(),
                        domain_code.as_i16().into(),
                        severity_code.as_i16().into(),
                        RecordStatus::Active.as_i16().into(),
                        code.into(),
                        input.title.trim().to_string().into(),
                        input.description.trim().to_string().into(),
                        input.pattern_glob.trim().to_string().into(),
                        input.match_expression.into(),
                        i32::from(input.blocking).into(),
                        tags_json.into(),
                        embedding_blob.into(),
                        now.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound("failed to insert arch rule".to_string()))?;

            let mut rec = sqlite_row_to_arch_rule_base(&row, tenant_public_id)?;
            rec.team_public_id = if team_id.is_some() {
                team_public_id
            } else {
                None
            };
            rec.owner_user_public_id = owner_id.map(|_| user_public_id);
            Ok(rec)
        })
    })
    .await
}

/// Updates an architectural rule by UUID in SQLite.
pub(crate) async fn update_arch_rule(
    db: &ScopedDb,
    rule_public_id: Uuid,
    input: UpdateArchRuleInput,
) -> DbResult<ArchRuleRecord> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let can_admin_rules = db.scope.can_admin_rules;
    let sev_i16 = input.severity_code.map(SeverityCode::as_i16);
    let status_i16 = input.status_code.map(RecordStatus::as_i16);
    let blocking_i32 = input.blocking.map(i32::from);
    let tags_json = input.tags.as_deref().map(encode_string_array);
    let now = sqlite_now_rfc3339();

    db.with_tx(|tx| {
        Box::pin(async move {
            let scope_row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT scope_code FROM arch_rules WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), rule_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("arch_rule {rule_public_id}")))?;
            let existing_scope = ScopeCode::try_from(scope_row.try_get::<i16>("", "scope_code")?)?;
            if existing_scope == ScopeCode::Tenant && !can_admin_rules {
                return Err(DbError::PermissionDenied(
                    "Tenant-scoped arch rule write requires rules:admin".to_string(),
                ));
            }

            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE arch_rules
                     SET title = COALESCE($1, title),
                         description = COALESCE($2, description),
                         pattern_glob = COALESCE($3, pattern_glob),
                         match_expression = COALESCE($4, match_expression),
                         severity_code = COALESCE($5, severity_code),
                         status_code = COALESCE($6, status_code),
                         blocking = COALESCE($7, blocking),
                         tags = COALESCE($8, tags),
                         updated_at = $9
                     WHERE tenant_id = $10 AND public_id = $11
                     RETURNING public_id, workspace_id, scope_code, domain_code, severity_code,
                               status_code, code, title, description, pattern_glob,
                               match_expression, blocking, tags, created_at, updated_at",
                    [
                        input.title.into(),
                        input.description.into(),
                        input.pattern_glob.into(),
                        input.match_expression.into(),
                        sev_i16.into(),
                        status_i16.into(),
                        blocking_i32.into(),
                        tags_json.into(),
                        now.into(),
                        tenant_id.into(),
                        rule_public_id.to_string().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("arch_rule {rule_public_id}")))?;
            sqlite_row_to_arch_rule_base(&row, tenant_public_id)
        })
    })
    .await
}

/// Deletes an architectural rule by UUID in SQLite.
pub(crate) async fn delete_arch_rule(db: &ScopedDb, rule_public_id: Uuid) -> DbResult<()> {
    let tenant_id = db.scope.tenant_id;
    let can_admin_rules = db.scope.can_admin_rules;
    db.with_tx(|tx| {
        Box::pin(async move {
            let scope_row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT scope_code FROM arch_rules WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), rule_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("arch_rule {rule_public_id}")))?;
            let existing_scope = ScopeCode::try_from(scope_row.try_get::<i16>("", "scope_code")?)?;
            if existing_scope == ScopeCode::Tenant && !can_admin_rules {
                return Err(DbError::PermissionDenied(
                    "Tenant-scoped arch rule delete requires rules:admin".to_string(),
                ));
            }

            let res = tx
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "DELETE FROM arch_rules WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), rule_public_id.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;
            if res.rows_affected() == 0 {
                return Err(DbError::NotFound(format!("arch_rule {rule_public_id}")));
            }
            Ok(())
        })
    })
    .await
}

/// Creates a distilled `SKILL.md` package record in SQLite.
pub(crate) async fn create_package(
    db: &ScopedDb,
    input: CreatePackageInput,
) -> DbResult<PackageRecord> {
    let slug = input.slug.trim().to_string();
    let name = input.name.trim().to_string();
    if slug.is_empty() || name.is_empty() {
        return Err(DbError::InvalidInput(
            "package slug and name cannot be empty".to_string(),
        ));
    }
    let scope_code = input.scope_code.unwrap_or(ScopeCode::Team);
    let domain_code = input.domain_code.unwrap_or(DomainCode::General);
    let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
    let version = input
        .version
        .unwrap_or_else(|| "0.1.0".to_string())
        .trim()
        .to_string();
    let tenant_id = db.scope.tenant_id;
    let user_id = db.scope.user_id;
    let default_team_ids = db.scope.team_ids.clone();
    let tenant_public_id = db.scope.tenant_public_id;
    let user_public_id = db.scope.user_public_id;
    let team_public_id = input.team_public_id;
    let pid = Uuid::new_v4();
    let now = sqlite_now_rfc3339();
    let globs_json = encode_string_array(&input.trigger_globs);
    let src_json = encode_string_array(&input.source_memory_ids);
    let rules_json = encode_string_array(&input.rule_ids);

    db.with_tx(|tx| {
        Box::pin(async move {
            let (team_id, owner_id) = resolve_scope_owners(
                tx,
                tenant_id,
                user_id,
                &default_team_ids,
                scope_code,
                team_public_id,
                "package",
            )
            .await?;

            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO packages (
                        public_id, tenant_id, team_id, owner_user_id, workspace_path, slug, name,
                        version, summary, instructions_markdown, scope_code, domain_code,
                        package_status, trigger_globs, source_memory_ids, rule_ids,
                        created_at, updated_at
                    ) VALUES (
                        $1, $2, $3, $4, $5, $6, $7,
                        $8, $9, $10, $11, $12,
                        $13, $14, $15, $16,
                        $17, $17
                    )
                    RETURNING public_id, workspace_path, slug, name, version, summary,
                              instructions_markdown, scope_code, domain_code,
                              package_status, trigger_globs, source_memory_ids, rule_ids,
                              created_at, updated_at",
                    [
                        pid.to_string().into(),
                        tenant_id.into(),
                        team_id.into(),
                        owner_id.into(),
                        workspace_path.into(),
                        slug.into(),
                        name.into(),
                        version.into(),
                        input.summary.into(),
                        input.instructions_markdown.into(),
                        scope_code.as_i16().into(),
                        domain_code.as_i16().into(),
                        PackageStatusCode::Candidate.as_i16().into(),
                        globs_json.into(),
                        src_json.into(),
                        rules_json.into(),
                        now.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound("failed to insert package".to_string()))?;

            let mut rec = sqlite_row_to_package_base(&row, tenant_public_id)?;
            rec.team_public_id = if team_id.is_some() {
                team_public_id
            } else {
                None
            };
            rec.owner_user_public_id = owner_id.map(|_| user_public_id);
            Ok(rec)
        })
    })
    .await
}

/// Lists skill packages in SQLite.
pub(crate) async fn list_packages(
    db: &ScopedDb,
    workspace_path: Option<&str>,
    status: Option<PackageStatusCode>,
) -> DbResult<Vec<PackageRecord>> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let ws = workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let status_i16 = status.map(PackageStatusCode::as_i16);

    db.with_tx(|tx| {
        Box::pin(async move {
            let rows = tx
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT p.public_id, tm.public_id AS team_public_id,
                            u.public_id AS owner_user_public_id,
                            p.workspace_path, p.slug, p.name, p.version, p.summary,
                            p.instructions_markdown, p.scope_code, p.domain_code,
                            p.package_status, p.trigger_globs, p.source_memory_ids,
                            p.rule_ids, p.created_at, p.updated_at
                     FROM packages p
                     LEFT JOIN teams tm ON tm.id = p.team_id
                     LEFT JOIN users u ON u.id = p.owner_user_id
                     WHERE p.tenant_id = $1
                       AND ($2 IS NULL OR p.workspace_path = '' OR p.workspace_path = $2)
                       AND ($3 IS NULL OR p.package_status = $3)
                     ORDER BY p.updated_at DESC, p.id DESC",
                    [tenant_id.into(), ws.into(), status_i16.into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let mut rec = sqlite_row_to_package_base(&row, tenant_public_id)?;
                rec.team_public_id = opt_uuid(&row, "team_public_id")?;
                rec.owner_user_public_id = opt_uuid(&row, "owner_user_public_id")?;
                out.push(rec);
            }
            Ok(out)
        })
    })
    .await
}

/// Transitions a skill package's lifecycle status in SQLite.
pub(crate) async fn update_package_status(
    db: &ScopedDb,
    package_public_id: Uuid,
    status: PackageStatusCode,
) -> DbResult<PackageRecord> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let now = sqlite_now_rfc3339();
    db.with_tx(|tx| {
        Box::pin(async move {
            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE packages
                     SET package_status = $1,
                         updated_at = $2
                     WHERE tenant_id = $3 AND public_id = $4
                     RETURNING public_id, workspace_path, slug, name, version, summary,
                               instructions_markdown, scope_code, domain_code,
                               package_status, trigger_globs, source_memory_ids, rule_ids,
                               created_at, updated_at",
                    [
                        status.as_i16().into(),
                        now.into(),
                        tenant_id.into(),
                        package_public_id.to_string().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("package {package_public_id}")))?;
            sqlite_row_to_package_base(&row, tenant_public_id)
        })
    })
    .await
}

/// Creates a candidate architectural rule proposal in SQLite.
pub(crate) async fn create_rule_proposal(
    db: &ScopedDb,
    input: CreateRuleProposalInput,
) -> DbResult<RuleProposalRecord> {
    if input.title.trim().is_empty() || input.proposed_rule_code.trim().is_empty() {
        return Err(DbError::InvalidInput(
            "rule proposal title and proposed_rule_code cannot be empty".to_string(),
        ));
    }
    let scope_code = input.scope_code.unwrap_or(ScopeCode::Workspace);
    let lesson_kind = input.lesson_kind.unwrap_or(LessonKindCode::Architecture);
    let severity_code = input.severity_code.unwrap_or(SeverityCode::Warning);
    let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
    let tenant_id = db.scope.tenant_id;
    let user_id = db.scope.user_id;
    let default_team_ids = db.scope.team_ids.clone();
    let tenant_public_id = db.scope.tenant_public_id;
    let user_public_id = db.scope.user_public_id;
    let team_public_id = input.team_public_id;
    let pid = Uuid::new_v4();
    let now = sqlite_now_rfc3339();
    let src_json = encode_string_array(&input.source_memory_ids);

    db.with_tx(|tx| {
        Box::pin(async move {
            let (team_id, owner_id) = resolve_scope_owners(
                tx,
                tenant_id,
                user_id,
                &default_team_ids,
                scope_code,
                team_public_id,
                "proposal",
            )
            .await?;

            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO rule_proposals (
                        public_id, tenant_id, team_id, owner_user_id, scope_code, workspace_path,
                        title, rationale, proposed_rule_code, proposed_pattern_glob,
                        proposed_match_expression, lesson_kind, severity_code,
                        proposal_status, source_memory_ids, confidence, created_at
                    ) VALUES (
                        $1, $2, $3, $4, $5, $6,
                        $7, $8, $9, $10,
                        $11, $12, $13,
                        $14, $15, $16, $17
                    )
                    RETURNING public_id, scope_code, workspace_path, title, rationale,
                              proposed_rule_code, proposed_pattern_glob,
                              proposed_match_expression, lesson_kind, severity_code,
                              proposal_status, source_memory_ids, confidence, created_at",
                    [
                        pid.to_string().into(),
                        tenant_id.into(),
                        team_id.into(),
                        owner_id.into(),
                        scope_code.as_i16().into(),
                        workspace_path.into(),
                        input.title.trim().to_string().into(),
                        input.rationale.trim().to_string().into(),
                        input.proposed_rule_code.trim().to_string().into(),
                        input.proposed_pattern_glob.trim().to_string().into(),
                        input.proposed_match_expression.into(),
                        lesson_kind.as_i16().into(),
                        severity_code.as_i16().into(),
                        ProposalStatusCode::Pending.as_i16().into(),
                        src_json.into(),
                        input.confidence.into(),
                        now.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound("failed to insert rule proposal".to_string()))?;

            let mut rec = sqlite_row_to_rule_proposal_base(&row, tenant_public_id)?;
            rec.team_public_id = if team_id.is_some() {
                team_public_id
            } else {
                None
            };
            rec.owner_user_public_id = owner_id.map(|_| user_public_id);
            Ok(rec)
        })
    })
    .await
}

/// Lists candidate rule proposals in SQLite.
pub(crate) async fn list_rule_proposals(
    db: &ScopedDb,
    workspace_path: Option<&str>,
    status: Option<ProposalStatusCode>,
) -> DbResult<Vec<RuleProposalRecord>> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let ws = workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let status_i16 = status.map(ProposalStatusCode::as_i16);

    db.with_tx(|tx| {
        Box::pin(async move {
            let rows = tx
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT p.public_id, tm.public_id AS team_public_id,
                            u.public_id AS owner_user_public_id,
                            p.scope_code, p.workspace_path, p.title, p.rationale,
                            p.proposed_rule_code, p.proposed_pattern_glob,
                            p.proposed_match_expression, p.lesson_kind, p.severity_code,
                            p.proposal_status, p.source_memory_ids, p.confidence, p.created_at
                     FROM rule_proposals p
                     LEFT JOIN teams tm ON tm.id = p.team_id
                     LEFT JOIN users u ON u.id = p.owner_user_id
                     WHERE p.tenant_id = $1
                       AND ($2 IS NULL OR p.workspace_path = '' OR p.workspace_path = $2)
                       AND ($3 IS NULL OR p.proposal_status = $3)
                     ORDER BY p.confidence DESC, p.created_at DESC",
                    [tenant_id.into(), ws.into(), status_i16.into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let mut rec = sqlite_row_to_rule_proposal_base(&row, tenant_public_id)?;
                rec.team_public_id = opt_uuid(&row, "team_public_id")?;
                rec.owner_user_public_id = opt_uuid(&row, "owner_user_public_id")?;
                out.push(rec);
            }
            Ok(out)
        })
    })
    .await
}

/// Updates the review status of a candidate rule proposal in SQLite.
pub(crate) async fn update_rule_proposal_status(
    db: &ScopedDb,
    proposal_public_id: Uuid,
    status: ProposalStatusCode,
) -> DbResult<RuleProposalRecord> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    db.with_tx(|tx| {
        Box::pin(async move {
            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE rule_proposals
                     SET proposal_status = $1
                     WHERE tenant_id = $2 AND public_id = $3
                     RETURNING public_id, scope_code, workspace_path, title, rationale,
                               proposed_rule_code, proposed_pattern_glob,
                               proposed_match_expression, lesson_kind, severity_code,
                               proposal_status, source_memory_ids, confidence, created_at",
                    [
                        status.as_i16().into(),
                        tenant_id.into(),
                        proposal_public_id.to_string().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("rule_proposal {proposal_public_id}")))?;
            sqlite_row_to_rule_proposal_base(&row, tenant_public_id)
        })
    })
    .await
}
