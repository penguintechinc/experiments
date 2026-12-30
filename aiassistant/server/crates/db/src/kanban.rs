//! Kanban (`boards`, `tasks`, `task_notes`), `handoffs`, `doc_watches`,
//! `arch_rules`, `packages`, and `rule_proposals` CRUD operations under `ScopedDb`.

use aa_protocol::enums::{
    DomainCode, HarnessKind, LessonKindCode, NoteKindCode, PackageStatusCode, PriorityCode,
    ProposalStatusCode, RecordStatus, ScopeCode, SeverityCode, TaskStatusCode,
};
use metrics::counter;
use sea_orm::{ConnectionTrait, DbBackend, QueryResult, Statement};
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

impl ScopedDb {
    // ---- Boards ----

    /// Creates a new Kanban board inside the active tenant.
    #[tracing::instrument(name = "aa_db.create_board", skip(self, input))]
    pub async fn create_board(&self, input: CreateBoardInput) -> DbResult<BoardRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::create_board(self, input).await;
        }
        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err(DbError::InvalidInput(
                "board name cannot be empty".to_string(),
            ));
        }
        let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
        let tenant_id = self.scope.tenant_id;
        let tenant_public_id = self.scope.tenant_public_id;

        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO boards (
                            tenant_id, workspace_path, name, repo, gh_org, gh_project_number
                        ) VALUES ($1, $2, $3, $4, $5, $6)
                        RETURNING public_id, workspace_path, name, repo, gh_org,
                                  gh_project_number, created_at, updated_at",
                        [
                            tenant_id.into(),
                            workspace_path.into(),
                            name.into(),
                            input.repo.into(),
                            input.gh_org.into(),
                            input.gh_project_number.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to insert board".to_string()))?;

                row_to_board(&row, tenant_public_id)
            })
        })
        .await
    }

    /// Lists all Kanban boards visible to the active tenant ordered by creation time.
    #[tracing::instrument(name = "aa_db.list_boards", skip(self))]
    pub async fn list_boards(&self) -> DbResult<Vec<BoardRecord>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::list_boards(self).await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        self.with_tx(|tx| {
            Box::pin(async move {
                let rows = tx
                    .query_all_raw(Statement::from_string(
                        DbBackend::Postgres,
                        "SELECT public_id, workspace_path, name, repo, gh_org,
                                gh_project_number, created_at, updated_at
                         FROM boards
                         ORDER BY created_at ASC, id ASC",
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                let mut boards = Vec::with_capacity(rows.len());
                for row in rows {
                    boards.push(row_to_board(&row, tenant_public_id)?);
                }
                Ok(boards)
            })
        })
        .await
    }

    /// Fetches a single Kanban board by its external UUID `public_id`.
    #[tracing::instrument(name = "aa_db.get_board", skip(self))]
    pub async fn get_board(&self, board_public_id: Uuid) -> DbResult<BoardRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::get_board(self, board_public_id).await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT public_id, workspace_path, name, repo, gh_org,
                                gh_project_number, created_at, updated_at
                         FROM boards
                         WHERE public_id = $1",
                        [board_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("board {board_public_id}")))?;
                row_to_board(&row, tenant_public_id)
            })
        })
        .await
    }

    /// Links a board to an organization-level GitHub Projects v2 board.
    #[tracing::instrument(name = "aa_db.set_board_github_project", skip(self))]
    pub async fn set_board_github_project(
        &self,
        board_public_id: Uuid,
        gh_org: &str,
        gh_project_number: i64,
    ) -> DbResult<BoardRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::set_board_github_project(
                self,
                board_public_id,
                gh_org,
                gh_project_number,
            )
            .await;
        }
        let org = gh_org.trim().to_string();
        if org.is_empty() {
            return Err(DbError::InvalidInput("gh_org cannot be empty".to_string()));
        }
        let tenant_public_id = self.scope.tenant_public_id;
        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE boards
                         SET gh_org = $1, gh_project_number = $2, updated_at = NOW()
                         WHERE public_id = $3
                         RETURNING public_id, workspace_path, name, repo, gh_org,
                                   gh_project_number, created_at, updated_at",
                        [org.into(), gh_project_number.into(), board_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("board {board_public_id}")))?;
                row_to_board(&row, tenant_public_id)
            })
        })
        .await
    }

    /// Deletes a Kanban board and cascades to its tasks and notes.
    #[tracing::instrument(name = "aa_db.delete_board", skip(self))]
    pub async fn delete_board(&self, board_public_id: Uuid) -> DbResult<()> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::delete_board(self, board_public_id).await;
        }
        self.with_tx(|tx| {
            Box::pin(async move {
                let res = tx
                    .execute_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "DELETE FROM boards WHERE public_id = $1",
                        [board_public_id.into()],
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

    // ---- Tasks ----

    /// Creates a new Kanban task on an existing board inside the active tenant.
    #[tracing::instrument(name = "aa_db.create_task", skip(self, input))]
    pub async fn create_task(&self, input: CreateTaskInput) -> DbResult<TaskRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::create_task(self, input).await;
        }
        let title = input.title.trim().to_string();
        if title.is_empty() {
            return Err(DbError::InvalidInput(
                "task title cannot be empty".to_string(),
            ));
        }
        let status_code = input.status_code.unwrap_or(TaskStatusCode::Todo);
        let priority_code = input.priority_code.unwrap_or(PriorityCode::Medium);
        let domain_code = input.domain_code.unwrap_or(DomainCode::Ea);
        let assigned_to = input
            .assigned_to
            .unwrap_or_else(|| "unassigned".to_string());
        let description = input.description.unwrap_or_default();
        let plan = input.plan.unwrap_or_default();
        let tenant_id = self.scope.tenant_id;
        let tenant_public_id = self.scope.tenant_public_id;

        self.with_tx(|tx| {
            Box::pin(async move {
                let board_row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT id FROM boards WHERE public_id = $1",
                        [input.board_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("board {}", input.board_public_id)))?;
                let board_id: i64 = board_row.try_get("", "id")?;

                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO tasks (
                            tenant_id, board_id, title, description, plan, status_code,
                            priority_code, domain_code, assigned_to, branch, touched_paths,
                            gh_item_id, gh_issue_number
                        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                        RETURNING public_id, title, description, plan, status_code,
                                  priority_code, domain_code, assigned_to, branch,
                                  touched_paths, gh_item_id, gh_issue_number,
                                  created_at, updated_at",
                        [
                            tenant_id.into(),
                            board_id.into(),
                            title.into(),
                            description.into(),
                            plan.into(),
                            status_code.as_i16().into(),
                            priority_code.as_i16().into(),
                            domain_code.as_i16().into(),
                            assigned_to.into(),
                            input.branch.into(),
                            input.touched_paths.into(),
                            input.gh_item_id.into(),
                            input.gh_issue_number.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to insert task".to_string()))?;

                counter!("aa_db_tasks_created_total").increment(1);
                row_to_task(&row, tenant_public_id, input.board_public_id)
            })
        })
        .await
    }

    /// Lists Kanban tasks matching optional board, status, assignee, and domain filters.
    #[tracing::instrument(name = "aa_db.list_tasks", skip(self, filter))]
    pub async fn list_tasks(&self, filter: TaskFilter) -> DbResult<Vec<TaskRecord>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::list_tasks(self, filter).await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        let status_code = filter.status_code.map(TaskStatusCode::as_i16);
        let domain_code = filter.domain_code.map(DomainCode::as_i16);

        self.with_tx(|tx| {
            Box::pin(async move {
                let rows = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT t.public_id, b.public_id AS board_public_id, t.title, t.description,
                                t.plan, t.status_code, t.priority_code, t.domain_code,
                                t.assigned_to, t.branch, t.touched_paths, t.gh_item_id,
                                t.gh_issue_number, t.created_at, t.updated_at
                         FROM tasks t
                         JOIN boards b ON b.id = t.board_id
                         WHERE ($1::uuid IS NULL OR b.public_id = $1)
                           AND ($2::smallint IS NULL OR t.status_code = $2)
                           AND ($3::text IS NULL OR t.assigned_to = $3)
                           AND ($4::smallint IS NULL OR t.domain_code = $4)
                         ORDER BY t.created_at ASC, t.id ASC",
                        [
                            filter.board_public_id.into(),
                            status_code.into(),
                            filter.assigned_to.into(),
                            domain_code.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                fetch_tasks_with_tx(rows, tenant_public_id)
            })
        })
        .await
    }

    /// Fetches a single Kanban task by its external UUID `public_id`.
    #[tracing::instrument(name = "aa_db.get_task", skip(self))]
    pub async fn get_task(&self, task_public_id: Uuid) -> DbResult<TaskRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::get_task(self, task_public_id).await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT t.public_id, b.public_id AS board_public_id, t.title, t.description,
                                t.plan, t.status_code, t.priority_code, t.domain_code,
                                t.assigned_to, t.branch, t.touched_paths, t.gh_item_id,
                                t.gh_issue_number, t.created_at, t.updated_at
                         FROM tasks t
                         JOIN boards b ON b.id = t.board_id
                         WHERE t.public_id = $1",
                        [task_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("task {task_public_id}")))?;
                row_to_task_joined(&row, tenant_public_id)
            })
        })
        .await
    }

    /// Applies partial updates to an existing Kanban task and returns the updated record.
    #[tracing::instrument(name = "aa_db.update_task", skip(self, input))]
    pub async fn update_task(
        &self,
        task_public_id: Uuid,
        input: UpdateTaskInput,
    ) -> DbResult<TaskRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::update_task(self, task_public_id, input).await;
        }
        if let Some(ref title) = input.title
            && title.trim().is_empty()
        {
            return Err(DbError::InvalidInput(
                "task title cannot be empty".to_string(),
            ));
        }
        let tenant_public_id = self.scope.tenant_public_id;
        let status_i16 = input.status_code.map(TaskStatusCode::as_i16);
        let priority_i16 = input.priority_code.map(PriorityCode::as_i16);
        let domain_i16 = input.domain_code.map(DomainCode::as_i16);

        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE tasks t
                         SET title = COALESCE($1, t.title),
                             description = COALESCE($2, t.description),
                             plan = COALESCE($3, t.plan),
                             status_code = COALESCE($4, t.status_code),
                             priority_code = COALESCE($5, t.priority_code),
                             domain_code = COALESCE($6, t.domain_code),
                             assigned_to = COALESCE($7, t.assigned_to),
                             branch = COALESCE($8, t.branch),
                             touched_paths = COALESCE($9, t.touched_paths),
                             updated_at = NOW()
                         FROM boards b
                         WHERE t.board_id = b.id
                           AND t.public_id = $10
                         RETURNING t.public_id, b.public_id AS board_public_id, t.title,
                                   t.description, t.plan, t.status_code, t.priority_code,
                                   t.domain_code, t.assigned_to, t.branch, t.touched_paths,
                                   t.gh_item_id, t.gh_issue_number, t.created_at, t.updated_at",
                        [
                            input.title.map(|s| s.trim().to_string()).into(),
                            input.description.into(),
                            input.plan.into(),
                            status_i16.into(),
                            priority_i16.into(),
                            domain_i16.into(),
                            input.assigned_to.into(),
                            input.branch.into(),
                            input.touched_paths.into(),
                            task_public_id.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("task {task_public_id}")))?;
                row_to_task_joined(&row, tenant_public_id)
            })
        })
        .await
    }

    /// Deletes a Kanban task and cascades to its task notes.
    #[tracing::instrument(name = "aa_db.delete_task", skip(self))]
    pub async fn delete_task(&self, task_public_id: Uuid) -> DbResult<()> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::delete_task(self, task_public_id).await;
        }
        self.with_tx(|tx| {
            Box::pin(async move {
                let res = tx
                    .execute_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "DELETE FROM tasks WHERE public_id = $1",
                        [task_public_id.into()],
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

    /// Upserts a remote GitHub Projects v2 item into `tasks` matched on
    /// `(board_id, gh_item_id)` and reports whether the local row changed.
    #[tracing::instrument(name = "aa_db.upsert_task_from_github", skip(self, input))]
    pub async fn upsert_task_from_github(
        &self,
        input: GithubTaskUpsert,
    ) -> DbResult<GithubUpsertOutcome> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::upsert_task_from_github(self, input).await;
        }
        let tenant_id = self.scope.tenant_id;
        let tenant_public_id = self.scope.tenant_public_id;
        let title = input.title.trim().to_string();
        if title.is_empty() {
            return Err(DbError::InvalidInput(
                "github task title cannot be empty".to_string(),
            ));
        }

        self.with_tx(|tx| {
            Box::pin(async move {
                let board_row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT id FROM boards WHERE public_id = $1",
                        [input.board_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("board {}", input.board_public_id)))?;
                let board_id: i64 = board_row.try_get("", "id")?;

                let existing_row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT public_id, title, description, plan, status_code, priority_code,
                                domain_code, assigned_to, branch, touched_paths, gh_item_id,
                                gh_issue_number, created_at, updated_at
                         FROM tasks
                         WHERE board_id = $1 AND gh_item_id = $2
                         LIMIT 1",
                        [board_id.into(), input.gh_item_id.clone().into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                if let Some(existing) = existing_row {
                    let prev = row_to_task(&existing, tenant_public_id, input.board_public_id)?;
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
                            DbBackend::Postgres,
                            "UPDATE tasks
                             SET title = $1,
                                 description = $2,
                                 status_code = $3,
                                 priority_code = $4,
                                 assigned_to = $5,
                                 gh_issue_number = $6,
                                 updated_at = NOW()
                             WHERE public_id = $7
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
                                prev.public_id.into(),
                            ],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?
                        .ok_or_else(|| DbError::NotFound(format!("task {}", prev.public_id)))?;
                    let task = row_to_task(&updated, tenant_public_id, input.board_public_id)?;
                    return Ok(GithubUpsertOutcome {
                        task,
                        changed: true,
                    });
                }

                let priority = input.priority_code.unwrap_or(PriorityCode::Medium);
                let assignee = input
                    .assigned_to
                    .unwrap_or_else(|| "unassigned".to_string());
                let inserted = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO tasks (
                            tenant_id, board_id, title, description, plan, status_code,
                            priority_code, domain_code, assigned_to, gh_item_id, gh_issue_number
                        ) VALUES ($1, $2, $3, $4, '', $5, $6, $7, $8, $9, $10)
                        RETURNING public_id, title, description, plan, status_code,
                                  priority_code, domain_code, assigned_to, branch,
                                  touched_paths, gh_item_id, gh_issue_number,
                                  created_at, updated_at",
                        [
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
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to upsert task".to_string()))?;
                let task = row_to_task(&inserted, tenant_public_id, input.board_public_id)?;
                Ok(GithubUpsertOutcome {
                    task,
                    changed: true,
                })
            })
        })
        .await
    }

    /// Associates an existing local task with its remote GitHub Projects v2 item ID.
    #[tracing::instrument(name = "aa_db.mark_task_synced", skip(self))]
    pub async fn mark_task_synced(
        &self,
        task_public_id: Uuid,
        gh_item_id: &str,
        gh_issue_number: Option<i64>,
    ) -> DbResult<TaskRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::mark_task_synced(
                self,
                task_public_id,
                gh_item_id,
                gh_issue_number,
            )
            .await;
        }
        let item_id = gh_item_id.trim().to_string();
        if item_id.is_empty() {
            return Err(DbError::InvalidInput(
                "gh_item_id cannot be empty".to_string(),
            ));
        }
        let tenant_public_id = self.scope.tenant_public_id;
        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE tasks t
                         SET gh_item_id = $1,
                             gh_issue_number = COALESCE($2, t.gh_issue_number),
                             updated_at = NOW()
                         FROM boards b
                         WHERE t.board_id = b.id
                           AND t.public_id = $3
                         RETURNING t.public_id, b.public_id AS board_public_id, t.title,
                                   t.description, t.plan, t.status_code, t.priority_code,
                                   t.domain_code, t.assigned_to, t.branch, t.touched_paths,
                                   t.gh_item_id, t.gh_issue_number, t.created_at, t.updated_at",
                        [
                            item_id.into(),
                            gh_issue_number.into(),
                            task_public_id.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("task {task_public_id}")))?;
                row_to_task_joined(&row, tenant_public_id)
            })
        })
        .await
    }

    // ---- Task Notes ----

    /// Appends a structured note (`handoff`, `decision`, `context`, etc.) to a task.
    #[tracing::instrument(name = "aa_db.create_task_note", skip(self, input))]
    pub async fn create_task_note(&self, input: CreateTaskNoteInput) -> DbResult<TaskNoteRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::create_task_note(self, input).await;
        }
        let author = input.author.trim().to_string();
        let content = input.content.trim().to_string();
        if author.is_empty() || content.is_empty() {
            return Err(DbError::InvalidInput(
                "task note author and content cannot be empty".to_string(),
            ));
        }
        let kind_code = input.kind_code.unwrap_or(NoteKindCode::Handoff);
        let tenant_id = self.scope.tenant_id;
        let tenant_public_id = self.scope.tenant_public_id;

        self.with_tx(|tx| {
            Box::pin(async move {
                let task_row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT id FROM tasks WHERE public_id = $1",
                        [input.task_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("task {}", input.task_public_id)))?;
                let task_id: i64 = task_row.try_get("", "id")?;

                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO task_notes (tenant_id, task_id, author, kind_code, content)
                         VALUES ($1, $2, $3, $4, $5)
                         RETURNING public_id, author, kind_code, content, created_at",
                        [
                            tenant_id.into(),
                            task_id.into(),
                            author.into(),
                            kind_code.as_i16().into(),
                            content.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to insert task note".to_string()))?;

                let kind_i16: i16 = row.try_get("", "kind_code")?;
                Ok(TaskNoteRecord {
                    public_id: row.try_get("", "public_id")?,
                    tenant_public_id,
                    task_public_id: input.task_public_id,
                    author: row.try_get("", "author")?,
                    kind_code: NoteKindCode::try_from(kind_i16)?,
                    content: row.try_get("", "content")?,
                    created_at: row.try_get("", "created_at")?,
                })
            })
        })
        .await
    }

    /// Lists all notes attached to `task_public_id` ordered chronologically.
    #[tracing::instrument(name = "aa_db.list_task_notes", skip(self))]
    pub async fn list_task_notes(&self, task_public_id: Uuid) -> DbResult<Vec<TaskNoteRecord>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::list_task_notes(self, task_public_id).await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        self.with_tx(|tx| {
            Box::pin(async move {
                let task_row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT id FROM tasks WHERE public_id = $1",
                        [task_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("task {task_public_id}")))?;
                let task_id: i64 = task_row.try_get("", "id")?;

                let rows = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT public_id, author, kind_code, content, created_at
                         FROM task_notes
                         WHERE task_id = $1
                         ORDER BY created_at ASC, id ASC",
                        [task_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                let mut notes = Vec::with_capacity(rows.len());
                for row in rows {
                    let kind_i16: i16 = row.try_get("", "kind_code")?;
                    notes.push(TaskNoteRecord {
                        public_id: row.try_get("", "public_id")?,
                        tenant_public_id,
                        task_public_id,
                        author: row.try_get("", "author")?,
                        kind_code: NoteKindCode::try_from(kind_i16)?,
                        content: row.try_get("", "content")?,
                        created_at: row.try_get("", "created_at")?,
                    });
                }
                Ok(notes)
            })
        })
        .await
    }

    // ---- Handoffs ----

    /// Creates an inter-agent handoff package persisted under RLS scope.
    #[tracing::instrument(name = "aa_db.create_handoff", skip(self, input))]
    pub async fn create_handoff(&self, input: CreateHandoffInput) -> DbResult<HandoffRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::create_handoff(self, input).await;
        }
        if input.title.trim().is_empty() || input.summary.trim().is_empty() {
            return Err(DbError::InvalidInput(
                "handoff title and summary cannot be empty".to_string(),
            ));
        }
        if input.from_session_id.trim().is_empty() {
            return Err(DbError::InvalidInput(
                "handoff from_session_id cannot be empty".to_string(),
            ));
        }
        let scope_code = input.scope_code.unwrap_or(ScopeCode::Workspace);
        let from_harness = input.from_harness.unwrap_or(HarnessKind::GenericMcp);
        let to_harness = input.to_harness.unwrap_or(HarnessKind::GenericMcp);
        let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
        let to_session_id = input.to_session_id.unwrap_or_default();
        let from_pane_id = input.from_pane_id.unwrap_or_default();
        let to_pane_id = input.to_pane_id.unwrap_or_default();
        let tenant_id = self.scope.tenant_id;
        let user_id = self.scope.user_id;
        let default_team_ids = self.scope.team_ids.clone();
        let tenant_public_id = self.scope.tenant_public_id;
        let user_public_id = self.scope.user_public_id;
        let team_public_id = input.team_public_id;

        self.with_tx(|tx| {
            Box::pin(async move {
                let team_id = match scope_code {
                    ScopeCode::Team => Some(
                        Self::resolve_team_internal_id(
                            tx,
                            tenant_id,
                            &default_team_ids,
                            team_public_id,
                        )
                        .await?
                        .ok_or_else(|| {
                            DbError::InvalidInput(
                                "Team-scoped handoff requires team membership".to_string(),
                            )
                        })?,
                    ),
                    ScopeCode::Workspace => {
                        Self::resolve_team_internal_id(
                            tx,
                            tenant_id,
                            &default_team_ids,
                            team_public_id,
                        )
                        .await?
                    }
                    _ => None,
                };
                let owner_id =
                    matches!(scope_code, ScopeCode::User | ScopeCode::Session).then_some(user_id);

                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO handoffs (
                            tenant_id, team_id, owner_user_id, scope_code, workspace_path,
                            from_session_id, to_session_id, from_pane_id, to_pane_id,
                            from_harness, to_harness, status_code, title, summary,
                            open_files, next_steps, blocker_notes, task_ids, memory_ids, expires_at
                        ) VALUES (
                            $1, $2, $3, $4, $5,
                            $6, $7, $8, $9,
                            $10, $11, $12, $13, $14,
                            $15, $16, $17, $18, $19, $20
                        )
                        RETURNING public_id, scope_code, workspace_path, from_session_id,
                                  to_session_id, from_pane_id, to_pane_id, from_harness,
                                  to_harness, status_code, title, summary, open_files,
                                  next_steps, blocker_notes, task_ids, memory_ids,
                                  created_at, expires_at",
                        [
                            tenant_id.into(),
                            team_id.into(),
                            owner_id.into(),
                            scope_code.as_i16().into(),
                            workspace_path.into(),
                            input.from_session_id.into(),
                            to_session_id.into(),
                            from_pane_id.into(),
                            to_pane_id.into(),
                            from_harness.as_i16().into(),
                            to_harness.as_i16().into(),
                            RecordStatus::Active.as_i16().into(),
                            input.title.trim().to_string().into(),
                            input.summary.trim().to_string().into(),
                            input.open_files.into(),
                            input.next_steps.into(),
                            input.blocker_notes.into(),
                            input.task_ids.into(),
                            input.memory_ids.into(),
                            input.expires_at.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to insert handoff".to_string()))?;

                let mut rec = row_to_handoff_base(&row, tenant_public_id)?;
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

    /// Lists handoffs visible in the current scope, optionally filtering to active only.
    #[tracing::instrument(name = "aa_db.list_handoffs", skip(self))]
    pub async fn list_handoffs(
        &self,
        workspace_path: Option<&str>,
        active_only: bool,
    ) -> DbResult<Vec<HandoffRecord>> {
        self.list_handoffs_scoped(workspace_path, None, None, !active_only)
            .await
    }

    /// Lists handoffs with strict cross-repo isolation: unaddressed handoffs must match
    /// `workspace_path`, while explicitly addressed unicast handoffs may cross repos.
    #[tracing::instrument(name = "aa_db.list_handoffs_scoped", skip(self))]
    pub async fn list_handoffs_scoped(
        &self,
        workspace_path: Option<&str>,
        session_id: Option<&str>,
        pane_id: Option<&str>,
        include_expired: bool,
    ) -> DbResult<Vec<HandoffRecord>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::list_handoffs_scoped(
                self,
                workspace_path,
                session_id,
                pane_id,
                include_expired,
            )
            .await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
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
        self.with_tx(|tx| {
            Box::pin(async move {
                let rows = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT h.public_id, tm.public_id AS team_public_id,
                                u.public_id AS owner_user_public_id,
                                h.scope_code, h.workspace_path, h.from_session_id, h.to_session_id,
                                h.from_pane_id, h.to_pane_id, h.from_harness, h.to_harness,
                                h.status_code, h.title, h.summary, h.open_files, h.next_steps,
                                h.blocker_notes, h.task_ids, h.memory_ids, h.created_at, h.expires_at
                         FROM handoffs h
                         LEFT JOIN teams tm ON tm.id = h.team_id
                         LEFT JOIN users u ON u.id = h.owner_user_id
                         WHERE ($1::boolean = true OR (h.status_code = $2 AND (h.expires_at IS NULL OR h.expires_at > NOW())))
                           AND (
                               ($3::text IS NULL)
                               OR (h.to_session_id = '' AND h.to_pane_id = '' AND h.workspace_path = $3)
                               OR ($4::text IS NOT NULL AND h.to_session_id = $4)
                               OR ($5::text IS NOT NULL AND h.to_pane_id = $5)
                           )
                         ORDER BY h.created_at DESC, h.id DESC",
                        [
                            include_expired.into(),
                            RecordStatus::Active.as_i16().into(),
                            ws.into(),
                            sid.into(),
                            pid.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    out.push(row_to_handoff(&row, tenant_public_id)?);
                }
                Ok(out)
            })
        })
        .await
    }

    /// Updates a handoff's lifecycle status (for instance marking it `Archived`).
    #[tracing::instrument(name = "aa_db.update_handoff_status", skip(self))]
    pub async fn update_handoff_status(
        &self,
        handoff_public_id: Uuid,
        status_code: RecordStatus,
    ) -> DbResult<HandoffRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::update_handoff_status(
                self,
                handoff_public_id,
                status_code,
            )
            .await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE handoffs
                         SET status_code = $1
                         WHERE public_id = $2
                         RETURNING public_id, scope_code, workspace_path, from_session_id,
                                   to_session_id, from_pane_id, to_pane_id, from_harness,
                                   to_harness, status_code, title, summary, open_files,
                                   next_steps, blocker_notes, task_ids, memory_ids,
                                   created_at, expires_at",
                        [status_code.as_i16().into(), handoff_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("handoff {handoff_public_id}")))?;
                row_to_handoff_base(&row, tenant_public_id)
            })
        })
        .await
    }

    // ---- Doc Watches ----

    /// Creates or updates a documentation staleness watch keyed on `(tenant, workspace_path, doc_path)`.
    #[tracing::instrument(name = "aa_db.upsert_doc_watch", skip(self, input))]
    pub async fn upsert_doc_watch(&self, input: UpsertDocWatchInput) -> DbResult<DocWatchRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::upsert_doc_watch(self, input).await;
        }
        let doc_path = input.doc_path.trim().to_string();
        if input.title.trim().is_empty() || doc_path.is_empty() {
            return Err(DbError::InvalidInput(
                "doc watch title and doc_path cannot be empty".to_string(),
            ));
        }
        let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
        let severity = input.severity_code.unwrap_or(SeverityCode::Warning);
        let tenant_id = self.scope.tenant_id;
        let tenant_public_id = self.scope.tenant_public_id;

        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO doc_watches (
                            tenant_id, workspace_path, title, doc_path, watched_code_globs,
                            expected_section, severity_code, status_code
                        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                        ON CONFLICT (tenant_id, workspace_path, doc_path) DO UPDATE
                           SET title = EXCLUDED.title,
                               watched_code_globs = EXCLUDED.watched_code_globs,
                               expected_section = EXCLUDED.expected_section,
                               severity_code = EXCLUDED.severity_code,
                               status_code = $8,
                               updated_at = NOW()
                        RETURNING public_id, workspace_path, title, doc_path,
                                  watched_code_globs, expected_section, severity_code,
                                  status_code, dirty_touches, last_doc_hash, last_code_hash,
                                  last_verified_at, updated_at",
                        [
                            tenant_id.into(),
                            workspace_path.into(),
                            input.title.trim().to_string().into(),
                            doc_path.into(),
                            input.watched_code_globs.into(),
                            input.expected_section.into(),
                            severity.as_i16().into(),
                            RecordStatus::Active.as_i16().into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to upsert doc watch".to_string()))?;

                row_to_doc_watch(&row, tenant_public_id)
            })
        })
        .await
    }

    /// Lists documentation watches for the active tenant, optionally filtered by workspace.
    #[tracing::instrument(name = "aa_db.list_doc_watches", skip(self))]
    pub async fn list_doc_watches(
        &self,
        workspace_path: Option<&str>,
    ) -> DbResult<Vec<DocWatchRecord>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::list_doc_watches(self, workspace_path).await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        let ws = workspace_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        self.with_tx(|tx| {
            Box::pin(async move {
                let rows = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT public_id, workspace_path, title, doc_path, watched_code_globs,
                                expected_section, severity_code, status_code, dirty_touches,
                                last_doc_hash, last_code_hash, last_verified_at, updated_at
                         FROM doc_watches
                         WHERE status_code = $1
                           AND ($2::text IS NULL OR workspace_path = '' OR workspace_path = $2)
                         ORDER BY id ASC",
                        [RecordStatus::Active.as_i16().into(), ws.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    out.push(row_to_doc_watch(&row, tenant_public_id)?);
                }
                Ok(out)
            })
        })
        .await
    }

    /// Increments `dirty_touches` and records `last_code_hash` when watched code changes.
    #[tracing::instrument(name = "aa_db.touch_doc_watch", skip(self))]
    pub async fn touch_doc_watch(
        &self,
        watch_public_id: Uuid,
        code_hash: &str,
    ) -> DbResult<DocWatchRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::touch_doc_watch(self, watch_public_id, code_hash).await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        let code_hash = code_hash.to_string();
        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE doc_watches
                         SET dirty_touches = dirty_touches + 1,
                             last_code_hash = $1,
                             updated_at = NOW()
                         WHERE public_id = $2
                         RETURNING public_id, workspace_path, title, doc_path,
                                   watched_code_globs, expected_section, severity_code,
                                   status_code, dirty_touches, last_doc_hash, last_code_hash,
                                   last_verified_at, updated_at",
                        [code_hash.into(), watch_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("doc_watch {watch_public_id}")))?;
                row_to_doc_watch(&row, tenant_public_id)
            })
        })
        .await
    }

    /// Marks a documentation watch verified (resetting `dirty_touches` to zero).
    #[tracing::instrument(name = "aa_db.mark_doc_watch_verified", skip(self))]
    pub async fn mark_doc_watch_verified(
        &self,
        watch_public_id: Uuid,
        doc_hash: &str,
        code_hash: Option<&str>,
    ) -> DbResult<DocWatchRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::mark_doc_watch_verified(
                self,
                watch_public_id,
                doc_hash,
                code_hash,
            )
            .await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        let doc_hash = doc_hash.to_string();
        let code_hash = code_hash.map(ToString::to_string);
        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE doc_watches
                         SET dirty_touches = 0,
                             last_doc_hash = $1,
                             last_code_hash = COALESCE($2, last_code_hash),
                             last_verified_at = NOW(),
                             updated_at = NOW()
                         WHERE public_id = $3
                         RETURNING public_id, workspace_path, title, doc_path,
                                   watched_code_globs, expected_section, severity_code,
                                   status_code, dirty_touches, last_doc_hash, last_code_hash,
                                   last_verified_at, updated_at",
                        [doc_hash.into(), code_hash.into(), watch_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("doc_watch {watch_public_id}")))?;
                row_to_doc_watch(&row, tenant_public_id)
            })
        })
        .await
    }

    /// Deletes a documentation watch by UUID.
    #[tracing::instrument(name = "aa_db.delete_doc_watch", skip(self))]
    pub async fn delete_doc_watch(&self, watch_public_id: Uuid) -> DbResult<()> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::delete_doc_watch(self, watch_public_id).await;
        }
        self.with_tx(|tx| {
            Box::pin(async move {
                let res = tx
                    .execute_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "DELETE FROM doc_watches WHERE public_id = $1",
                        [watch_public_id.into()],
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

    // ---- Architectural Rules ----

    /// Creates a new architectural rule; Tenant-scoped writes require `rules:admin`.
    #[tracing::instrument(name = "aa_db.create_arch_rule", skip(self, input))]
    pub async fn create_arch_rule(&self, input: CreateArchRuleInput) -> DbResult<ArchRuleRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::create_arch_rule(self, input).await;
        }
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
        let domain_code = input.domain_code.unwrap_or(DomainCode::Architecture);
        let severity_code = input.severity_code.unwrap_or(SeverityCode::Error);
        let embedding = validate_embedding(input.embedding.as_ref())?;
        let workspace_id = input.workspace_id.unwrap_or_default().trim().to_string();
        let tenant_id = self.scope.tenant_id;
        let user_id = self.scope.user_id;
        let default_team_ids = self.scope.team_ids.clone();
        let tenant_public_id = self.scope.tenant_public_id;
        let user_public_id = self.scope.user_public_id;
        let team_public_id = input.team_public_id;

        self.with_tx(|tx| {
            Box::pin(async move {
                let team_id = match scope_code {
                    ScopeCode::Team => Some(
                        Self::resolve_team_internal_id(
                            tx,
                            tenant_id,
                            &default_team_ids,
                            team_public_id,
                        )
                        .await?
                        .ok_or_else(|| {
                            DbError::InvalidInput(
                                "Team-scoped rule requires team membership".to_string(),
                            )
                        })?,
                    ),
                    ScopeCode::Workspace => {
                        Self::resolve_team_internal_id(
                            tx,
                            tenant_id,
                            &default_team_ids,
                            team_public_id,
                        )
                        .await?
                    }
                    _ => None,
                };
                let owner_id =
                    matches!(scope_code, ScopeCode::User | ScopeCode::Session).then_some(user_id);

                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO arch_rules (
                            tenant_id, team_id, owner_user_id, workspace_id, scope_code,
                            domain_code, severity_code, status_code, code, title, description,
                            pattern_glob, match_expression, blocking, tags, embedding
                        ) VALUES (
                            $1, $2, $3, $4, $5,
                            $6, $7, $8, $9, $10, $11,
                            $12, $13, $14, $15, $16
                        )
                        RETURNING public_id, workspace_id, scope_code, domain_code, severity_code,
                                  status_code, code, title, description, pattern_glob,
                                  match_expression, blocking, tags, created_at, updated_at",
                        [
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
                            input.blocking.into(),
                            input.tags.into(),
                            embedding.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to insert arch rule".to_string()))?;

                let mut rec = row_to_arch_rule_base(&row, tenant_public_id)?;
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

    /// Lists architectural rules visible in the current scope, optionally filtered by workspace.
    #[tracing::instrument(name = "aa_db.list_arch_rules", skip(self))]
    pub async fn list_arch_rules(
        &self,
        workspace_id: Option<&str>,
        active_only: bool,
    ) -> DbResult<Vec<ArchRuleRecord>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::list_arch_rules(self, workspace_id, !active_only).await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        let ws = workspace_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        self.with_tx(|tx| {
            Box::pin(async move {
                let rows = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT r.public_id, tm.public_id AS team_public_id,
                                u.public_id AS owner_user_public_id,
                                r.workspace_id, r.scope_code, r.domain_code, r.severity_code,
                                r.status_code, r.code, r.title, r.description, r.pattern_glob,
                                r.match_expression, r.blocking, r.tags, r.created_at, r.updated_at
                         FROM arch_rules r
                         LEFT JOIN teams tm ON tm.id = r.team_id
                         LEFT JOIN users u ON u.id = r.owner_user_id
                         WHERE ($1::text IS NULL OR r.workspace_id = $1 OR (r.scope_code = $4 AND r.workspace_id = ''))
                           AND ($2::boolean = false OR r.status_code = $3)
                         ORDER BY r.severity_code DESC, r.code ASC",
                        [
                            ws.into(),
                            active_only.into(),
                            RecordStatus::Active.as_i16().into(),
                            ScopeCode::Tenant.as_i16().into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    out.push(row_to_arch_rule(&row, tenant_public_id)?);
                }
                Ok(out)
            })
        })
        .await
    }

    /// Updates an architectural rule by UUID (subject to scope RLS write policies).
    #[tracing::instrument(name = "aa_db.update_arch_rule", skip(self, input))]
    pub async fn update_arch_rule(
        &self,
        rule_public_id: Uuid,
        input: UpdateArchRuleInput,
    ) -> DbResult<ArchRuleRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::update_arch_rule(self, rule_public_id, input).await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        let sev_i16 = input.severity_code.map(SeverityCode::as_i16);
        let status_i16 = input.status_code.map(RecordStatus::as_i16);

        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE arch_rules
                         SET title = COALESCE($1, title),
                             description = COALESCE($2, description),
                             pattern_glob = COALESCE($3, pattern_glob),
                             match_expression = COALESCE($4, match_expression),
                             severity_code = COALESCE($5, severity_code),
                             status_code = COALESCE($6, status_code),
                             blocking = COALESCE($7, blocking),
                             tags = COALESCE($8, tags),
                             updated_at = NOW()
                         WHERE public_id = $9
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
                            input.blocking.into(),
                            input.tags.into(),
                            rule_public_id.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("arch_rule {rule_public_id}")))?;
                row_to_arch_rule_base(&row, tenant_public_id)
            })
        })
        .await
    }

    /// Deletes an architectural rule by UUID (subject to scope RLS delete policies).
    #[tracing::instrument(name = "aa_db.delete_arch_rule", skip(self))]
    pub async fn delete_arch_rule(&self, rule_public_id: Uuid) -> DbResult<()> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::delete_arch_rule(self, rule_public_id).await;
        }
        self.with_tx(|tx| {
            Box::pin(async move {
                let res = tx
                    .execute_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "DELETE FROM arch_rules WHERE public_id = $1",
                        [rule_public_id.into()],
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

    // ---- Skill Packages ----

    /// Creates a distilled `SKILL.md` package record in PostgreSQL.
    #[tracing::instrument(name = "aa_db.create_package", skip(self, input))]
    pub async fn create_package(&self, input: CreatePackageInput) -> DbResult<PackageRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::create_package(self, input).await;
        }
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
        let tenant_id = self.scope.tenant_id;
        let user_id = self.scope.user_id;
        let default_team_ids = self.scope.team_ids.clone();
        let tenant_public_id = self.scope.tenant_public_id;
        let user_public_id = self.scope.user_public_id;
        let team_public_id = input.team_public_id;

        self.with_tx(|tx| {
            Box::pin(async move {
                let team_id = match scope_code {
                    ScopeCode::Team => Some(
                        Self::resolve_team_internal_id(
                            tx,
                            tenant_id,
                            &default_team_ids,
                            team_public_id,
                        )
                        .await?
                        .ok_or_else(|| {
                            DbError::InvalidInput(
                                "Team-scoped package requires team membership".to_string(),
                            )
                        })?,
                    ),
                    ScopeCode::Workspace => {
                        Self::resolve_team_internal_id(
                            tx,
                            tenant_id,
                            &default_team_ids,
                            team_public_id,
                        )
                        .await?
                    }
                    _ => None,
                };
                let owner_id =
                    matches!(scope_code, ScopeCode::User | ScopeCode::Session).then_some(user_id);

                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO packages (
                            tenant_id, team_id, owner_user_id, workspace_path, slug, name,
                            version, summary, instructions_markdown, scope_code, domain_code,
                            package_status, trigger_globs, source_memory_ids, rule_ids
                        ) VALUES (
                            $1, $2, $3, $4, $5, $6,
                            $7, $8, $9, $10, $11,
                            $12, $13, $14, $15
                        )
                        RETURNING public_id, workspace_path, slug, name, version, summary,
                                  instructions_markdown, scope_code, domain_code,
                                  package_status, trigger_globs, source_memory_ids, rule_ids,
                                  created_at, updated_at",
                        [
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
                            input.trigger_globs.into(),
                            input.source_memory_ids.into(),
                            input.rule_ids.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to insert package".to_string()))?;

                let mut rec = row_to_package_base(&row, tenant_public_id)?;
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

    /// Lists skill packages visible in the current scope, optionally filtered by status.
    #[tracing::instrument(name = "aa_db.list_packages", skip(self))]
    pub async fn list_packages(
        &self,
        workspace_path: Option<&str>,
        status: Option<PackageStatusCode>,
    ) -> DbResult<Vec<PackageRecord>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::list_packages(self, workspace_path, status).await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        let ws = workspace_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let status_i16 = status.map(PackageStatusCode::as_i16);

        self.with_tx(|tx| {
            Box::pin(async move {
                let rows = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT p.public_id, tm.public_id AS team_public_id,
                                u.public_id AS owner_user_public_id,
                                p.workspace_path, p.slug, p.name, p.version, p.summary,
                                p.instructions_markdown, p.scope_code, p.domain_code,
                                p.package_status, p.trigger_globs, p.source_memory_ids,
                                p.rule_ids, p.created_at, p.updated_at
                         FROM packages p
                         LEFT JOIN teams tm ON tm.id = p.team_id
                         LEFT JOIN users u ON u.id = p.owner_user_id
                         WHERE ($1::text IS NULL OR p.workspace_path = '' OR p.workspace_path = $1)
                           AND ($2::smallint IS NULL OR p.package_status = $2)
                         ORDER BY p.updated_at DESC, p.id DESC",
                        [ws.into(), status_i16.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    out.push(row_to_package(&row, tenant_public_id)?);
                }
                Ok(out)
            })
        })
        .await
    }

    /// Transitions a skill package's lifecycle status (`Candidate`, `Staging`, `Published`, ...).
    #[tracing::instrument(name = "aa_db.update_package_status", skip(self))]
    pub async fn update_package_status(
        &self,
        package_public_id: Uuid,
        status: PackageStatusCode,
    ) -> DbResult<PackageRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::update_package_status(self, package_public_id, status)
                .await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE packages
                         SET package_status = $1,
                             updated_at = NOW()
                         WHERE public_id = $2
                         RETURNING public_id, workspace_path, slug, name, version, summary,
                                   instructions_markdown, scope_code, domain_code,
                                   package_status, trigger_globs, source_memory_ids, rule_ids,
                                   created_at, updated_at",
                        [status.as_i16().into(), package_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("package {package_public_id}")))?;
                row_to_package_base(&row, tenant_public_id)
            })
        })
        .await
    }

    // ---- Rule Proposals ----

    /// Creates a candidate architectural rule proposal awaiting review.
    #[tracing::instrument(name = "aa_db.create_rule_proposal", skip(self, input))]
    pub async fn create_rule_proposal(
        &self,
        input: CreateRuleProposalInput,
    ) -> DbResult<RuleProposalRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::create_rule_proposal(self, input).await;
        }
        if input.title.trim().is_empty() || input.proposed_rule_code.trim().is_empty() {
            return Err(DbError::InvalidInput(
                "rule proposal title and proposed_rule_code cannot be empty".to_string(),
            ));
        }
        let scope_code = input.scope_code.unwrap_or(ScopeCode::Workspace);
        let lesson_kind = input.lesson_kind.unwrap_or(LessonKindCode::Architecture);
        let severity_code = input.severity_code.unwrap_or(SeverityCode::Warning);
        let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
        let tenant_id = self.scope.tenant_id;
        let user_id = self.scope.user_id;
        let default_team_ids = self.scope.team_ids.clone();
        let tenant_public_id = self.scope.tenant_public_id;
        let user_public_id = self.scope.user_public_id;
        let team_public_id = input.team_public_id;

        self.with_tx(|tx| {
            Box::pin(async move {
                let team_id = match scope_code {
                    ScopeCode::Team => Some(
                        Self::resolve_team_internal_id(
                            tx,
                            tenant_id,
                            &default_team_ids,
                            team_public_id,
                        )
                        .await?
                        .ok_or_else(|| {
                            DbError::InvalidInput(
                                "Team-scoped proposal requires team membership".to_string(),
                            )
                        })?,
                    ),
                    ScopeCode::Workspace => {
                        Self::resolve_team_internal_id(
                            tx,
                            tenant_id,
                            &default_team_ids,
                            team_public_id,
                        )
                        .await?
                    }
                    _ => None,
                };
                let owner_id =
                    matches!(scope_code, ScopeCode::User | ScopeCode::Session).then_some(user_id);

                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO rule_proposals (
                            tenant_id, team_id, owner_user_id, scope_code, workspace_path,
                            title, rationale, proposed_rule_code, proposed_pattern_glob,
                            proposed_match_expression, lesson_kind, severity_code,
                            proposal_status, source_memory_ids, confidence
                        ) VALUES (
                            $1, $2, $3, $4, $5,
                            $6, $7, $8, $9,
                            $10, $11, $12,
                            $13, $14, $15
                        )
                        RETURNING public_id, scope_code, workspace_path, title, rationale,
                                  proposed_rule_code, proposed_pattern_glob,
                                  proposed_match_expression, lesson_kind, severity_code,
                                  proposal_status, source_memory_ids, confidence, created_at",
                        [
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
                            input.source_memory_ids.into(),
                            input.confidence.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| {
                        DbError::NotFound("failed to insert rule proposal".to_string())
                    })?;

                let mut rec = row_to_rule_proposal_base(&row, tenant_public_id)?;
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

    /// Lists candidate rule proposals matching optional workspace and review status filters.
    #[tracing::instrument(name = "aa_db.list_rule_proposals", skip(self))]
    pub async fn list_rule_proposals(
        &self,
        workspace_path: Option<&str>,
        status: Option<ProposalStatusCode>,
    ) -> DbResult<Vec<RuleProposalRecord>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::list_rule_proposals(self, workspace_path, status).await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        let ws = workspace_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let status_i16 = status.map(ProposalStatusCode::as_i16);

        self.with_tx(|tx| {
            Box::pin(async move {
                let rows = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT p.public_id, tm.public_id AS team_public_id,
                                u.public_id AS owner_user_public_id,
                                p.scope_code, p.workspace_path, p.title, p.rationale,
                                p.proposed_rule_code, p.proposed_pattern_glob,
                                p.proposed_match_expression, p.lesson_kind, p.severity_code,
                                p.proposal_status, p.source_memory_ids, p.confidence, p.created_at
                         FROM rule_proposals p
                         LEFT JOIN teams tm ON tm.id = p.team_id
                         LEFT JOIN users u ON u.id = p.owner_user_id
                         WHERE ($1::text IS NULL OR p.workspace_path = '' OR p.workspace_path = $1)
                           AND ($2::smallint IS NULL OR p.proposal_status = $2)
                         ORDER BY p.confidence DESC, p.created_at DESC",
                        [ws.into(), status_i16.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    out.push(row_to_rule_proposal(&row, tenant_public_id)?);
                }
                Ok(out)
            })
        })
        .await
    }

    /// Updates the review status of a candidate rule proposal.
    #[tracing::instrument(name = "aa_db.update_rule_proposal_status", skip(self))]
    pub async fn update_rule_proposal_status(
        &self,
        proposal_public_id: Uuid,
        status: ProposalStatusCode,
    ) -> DbResult<RuleProposalRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_kanban::update_rule_proposal_status(
                self,
                proposal_public_id,
                status,
            )
            .await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        self.with_tx(|tx| {
            Box::pin(async move {
                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE rule_proposals
                         SET proposal_status = $1
                         WHERE public_id = $2
                         RETURNING public_id, scope_code, workspace_path, title, rationale,
                                   proposed_rule_code, proposed_pattern_glob,
                                   proposed_match_expression, lesson_kind, severity_code,
                                   proposal_status, source_memory_ids, confidence, created_at",
                        [status.as_i16().into(), proposal_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| {
                        DbError::NotFound(format!("rule_proposal {proposal_public_id}"))
                    })?;
                row_to_rule_proposal_base(&row, tenant_public_id)
            })
        })
        .await
    }
}

pub(crate) fn fetch_tasks_with_tx(
    rows: Vec<QueryResult>,
    tenant_public_id: Uuid,
) -> DbResult<Vec<TaskRecord>> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(row_to_task_joined(&row, tenant_public_id)?);
    }
    Ok(out)
}

fn row_to_board(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<BoardRecord> {
    Ok(BoardRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        workspace_path: row.try_get("", "workspace_path")?,
        name: row.try_get("", "name")?,
        repo: row.try_get("", "repo")?,
        gh_org: row.try_get("", "gh_org")?,
        gh_project_number: row.try_get("", "gh_project_number")?,
        created_at: row.try_get("", "created_at")?,
        updated_at: row.try_get("", "updated_at")?,
    })
}

fn row_to_task(
    row: &QueryResult,
    tenant_public_id: Uuid,
    board_public_id: Uuid,
) -> DbResult<TaskRecord> {
    let status_i16: i16 = row.try_get("", "status_code")?;
    let priority_i16: i16 = row.try_get("", "priority_code")?;
    let domain_i16: i16 = row.try_get("", "domain_code")?;
    Ok(TaskRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        board_public_id,
        title: row.try_get("", "title")?,
        description: row.try_get("", "description")?,
        plan: row.try_get("", "plan")?,
        status_code: TaskStatusCode::try_from(status_i16)?,
        priority_code: PriorityCode::try_from(priority_i16)?,
        domain_code: DomainCode::try_from(domain_i16)?,
        assigned_to: row.try_get("", "assigned_to")?,
        branch: row.try_get("", "branch")?,
        touched_paths: row.try_get("", "touched_paths")?,
        gh_item_id: row.try_get("", "gh_item_id")?,
        gh_issue_number: row.try_get("", "gh_issue_number")?,
        created_at: row.try_get("", "created_at")?,
        updated_at: row.try_get("", "updated_at")?,
    })
}

fn row_to_task_joined(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<TaskRecord> {
    let board_public_id: Uuid = row.try_get("", "board_public_id")?;
    row_to_task(row, tenant_public_id, board_public_id)
}

fn row_to_doc_watch(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<DocWatchRecord> {
    let severity_i16: i16 = row.try_get("", "severity_code")?;
    let status_i16: i16 = row.try_get("", "status_code")?;
    Ok(DocWatchRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        workspace_path: row.try_get("", "workspace_path")?,
        title: row.try_get("", "title")?,
        doc_path: row.try_get("", "doc_path")?,
        watched_code_globs: row.try_get("", "watched_code_globs")?,
        expected_section: row.try_get("", "expected_section")?,
        severity_code: SeverityCode::try_from(severity_i16)?,
        status_code: RecordStatus::try_from(status_i16)?,
        dirty_touches: row.try_get("", "dirty_touches")?,
        last_doc_hash: row.try_get("", "last_doc_hash")?,
        last_code_hash: row.try_get("", "last_code_hash")?,
        last_verified_at: row.try_get("", "last_verified_at")?,
        updated_at: row.try_get("", "updated_at")?,
    })
}

fn row_to_arch_rule_base(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<ArchRuleRecord> {
    let scope_i16: i16 = row.try_get("", "scope_code")?;
    let domain_i16: i16 = row.try_get("", "domain_code")?;
    let severity_i16: i16 = row.try_get("", "severity_code")?;
    let status_i16: i16 = row.try_get("", "status_code")?;
    Ok(ArchRuleRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        team_public_id: None,
        owner_user_public_id: None,
        workspace_id: row.try_get("", "workspace_id")?,
        scope_code: ScopeCode::try_from(scope_i16)?,
        domain_code: DomainCode::try_from(domain_i16)?,
        severity_code: SeverityCode::try_from(severity_i16)?,
        status_code: RecordStatus::try_from(status_i16)?,
        code: row.try_get("", "code")?,
        title: row.try_get("", "title")?,
        description: row.try_get("", "description")?,
        pattern_glob: row.try_get("", "pattern_glob")?,
        match_expression: row.try_get("", "match_expression")?,
        blocking: row.try_get("", "blocking")?,
        tags: row.try_get("", "tags")?,
        created_at: row.try_get("", "created_at")?,
        updated_at: row.try_get("", "updated_at")?,
    })
}

pub(crate) fn row_to_arch_rule(
    row: &QueryResult,
    tenant_public_id: Uuid,
) -> DbResult<ArchRuleRecord> {
    let mut rec = row_to_arch_rule_base(row, tenant_public_id)?;
    rec.team_public_id = row.try_get("", "team_public_id")?;
    rec.owner_user_public_id = row.try_get("", "owner_user_public_id")?;
    Ok(rec)
}

fn row_to_handoff_base(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<HandoffRecord> {
    let scope_i16: i16 = row.try_get("", "scope_code")?;
    let from_h: i16 = row.try_get("", "from_harness")?;
    let to_h: i16 = row.try_get("", "to_harness")?;
    let status_i16: i16 = row.try_get("", "status_code")?;
    Ok(HandoffRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        team_public_id: None,
        owner_user_public_id: None,
        scope_code: ScopeCode::try_from(scope_i16)?,
        workspace_path: row.try_get("", "workspace_path")?,
        from_session_id: row.try_get("", "from_session_id")?,
        to_session_id: row.try_get("", "to_session_id")?,
        from_pane_id: row.try_get("", "from_pane_id")?,
        to_pane_id: row.try_get("", "to_pane_id")?,
        from_harness: HarnessKind::try_from(from_h)?,
        to_harness: HarnessKind::try_from(to_h)?,
        status_code: RecordStatus::try_from(status_i16)?,
        title: row.try_get("", "title")?,
        summary: row.try_get("", "summary")?,
        open_files: row.try_get("", "open_files")?,
        next_steps: row.try_get("", "next_steps")?,
        blocker_notes: row.try_get("", "blocker_notes")?,
        task_ids: row.try_get("", "task_ids")?,
        memory_ids: row.try_get("", "memory_ids")?,
        created_at: row.try_get("", "created_at")?,
        expires_at: row.try_get("", "expires_at")?,
    })
}

pub(crate) fn row_to_handoff(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<HandoffRecord> {
    let mut rec = row_to_handoff_base(row, tenant_public_id)?;
    rec.team_public_id = row.try_get("", "team_public_id")?;
    rec.owner_user_public_id = row.try_get("", "owner_user_public_id")?;
    Ok(rec)
}

fn row_to_package_base(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<PackageRecord> {
    let scope_i16: i16 = row.try_get("", "scope_code")?;
    let domain_i16: i16 = row.try_get("", "domain_code")?;
    let status_i16: i16 = row.try_get("", "package_status")?;
    Ok(PackageRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        team_public_id: None,
        owner_user_public_id: None,
        workspace_path: row.try_get("", "workspace_path")?,
        slug: row.try_get("", "slug")?,
        name: row.try_get("", "name")?,
        version: row.try_get("", "version")?,
        summary: row.try_get("", "summary")?,
        instructions_markdown: row.try_get("", "instructions_markdown")?,
        scope_code: ScopeCode::try_from(scope_i16)?,
        domain_code: DomainCode::try_from(domain_i16)?,
        package_status: PackageStatusCode::try_from(status_i16)?,
        trigger_globs: row.try_get("", "trigger_globs")?,
        source_memory_ids: row.try_get("", "source_memory_ids")?,
        rule_ids: row.try_get("", "rule_ids")?,
        created_at: row.try_get("", "created_at")?,
        updated_at: row.try_get("", "updated_at")?,
    })
}

fn row_to_package(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<PackageRecord> {
    let mut rec = row_to_package_base(row, tenant_public_id)?;
    rec.team_public_id = row.try_get("", "team_public_id")?;
    rec.owner_user_public_id = row.try_get("", "owner_user_public_id")?;
    Ok(rec)
}

fn row_to_rule_proposal_base(
    row: &QueryResult,
    tenant_public_id: Uuid,
) -> DbResult<RuleProposalRecord> {
    let scope_i16: i16 = row.try_get("", "scope_code")?;
    let lesson_i16: i16 = row.try_get("", "lesson_kind")?;
    let severity_i16: i16 = row.try_get("", "severity_code")?;
    let status_i16: i16 = row.try_get("", "proposal_status")?;
    Ok(RuleProposalRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        team_public_id: None,
        owner_user_public_id: None,
        scope_code: ScopeCode::try_from(scope_i16)?,
        workspace_path: row.try_get("", "workspace_path")?,
        title: row.try_get("", "title")?,
        rationale: row.try_get("", "rationale")?,
        proposed_rule_code: row.try_get("", "proposed_rule_code")?,
        proposed_pattern_glob: row.try_get("", "proposed_pattern_glob")?,
        proposed_match_expression: row.try_get("", "proposed_match_expression")?,
        lesson_kind: LessonKindCode::try_from(lesson_i16)?,
        severity_code: SeverityCode::try_from(severity_i16)?,
        proposal_status: ProposalStatusCode::try_from(status_i16)?,
        source_memory_ids: row.try_get("", "source_memory_ids")?,
        confidence: row.try_get("", "confidence")?,
        created_at: row.try_get("", "created_at")?,
    })
}

fn row_to_rule_proposal(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<RuleProposalRecord> {
    let mut rec = row_to_rule_proposal_base(row, tenant_public_id)?;
    rec.team_public_id = row.try_get("", "team_public_id")?;
    rec.owner_user_public_id = row.try_get("", "owner_user_public_id")?;
    Ok(rec)
}
