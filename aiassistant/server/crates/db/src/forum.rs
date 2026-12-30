//! Intra-repo Forum (`forum_topics`, `forum_posts`) and unicast Direct Message
//! (`direct_messages`) persistence with strict repo isolation and cross-repo PII sanitization.

use aa_protocol::enums::{AuthorKindCode, ForumPostKindCode, HarnessKind, RecordStatus};
use aa_protocol::sanitize::PiiSanitizer;
use metrics::counter;
use sea_orm::{ConnectionTrait, DbBackend, QueryResult, Statement};
use uuid::Uuid;

use crate::error::{DbError, DbResult};
use crate::models::{
    CreateForumPostInput, DirectMessageRecord, ForumPostRecord, ForumTopicRecord,
    SendDirectMessageInput, UpsertForumTopicInput,
};
use crate::scope::ScopedDb;
use crate::sqlite_vec::{
    decode_string_array, encode_string_array, parse_sqlite_ts, parse_sqlite_uuid,
    sqlite_now_rfc3339,
};

fn opt_uuid_pg(row: &QueryResult, col: &str) -> DbResult<Option<Uuid>> {
    Ok(row.try_get("", col)?)
}

fn opt_uuid_sqlite(row: &QueryResult, col: &str) -> DbResult<Option<Uuid>> {
    let raw: Option<String> = row.try_get("", col)?;
    match raw.filter(|s| !s.trim().is_empty()) {
        Some(s) => Ok(Some(parse_sqlite_uuid(&s)?)),
        None => Ok(None),
    }
}

fn row_to_forum_topic_pg(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<ForumTopicRecord> {
    let status_i16: i16 = row.try_get("", "status_code")?;
    Ok(ForumTopicRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        board_public_id: opt_uuid_pg(row, "board_public_id")?,
        workspace_path: row.try_get("", "workspace_path")?,
        slug: row.try_get("", "slug")?,
        title: row.try_get("", "title")?,
        description: row.try_get("", "description")?,
        status_code: RecordStatus::try_from(status_i16)?,
        pinned: row.try_get("", "pinned")?,
        created_by: row.try_get("", "created_by")?,
        linked_task_ids: row.try_get("", "linked_task_ids")?,
        linked_memory_ids: row.try_get("", "linked_memory_ids")?,
        created_at: row.try_get("", "created_at")?,
        updated_at: row.try_get("", "updated_at")?,
    })
}

fn row_to_forum_topic_sqlite(
    row: &QueryResult,
    tenant_public_id: Uuid,
) -> DbResult<ForumTopicRecord> {
    let pid: String = row.try_get("", "public_id")?;
    let status_i16: i16 = row.try_get("", "status_code")?;
    let pinned_i32: i32 = row.try_get("", "pinned")?;
    let tasks_s: String = row.try_get("", "linked_task_ids")?;
    let mems_s: String = row.try_get("", "linked_memory_ids")?;
    let cr: String = row.try_get("", "created_at")?;
    let up: String = row.try_get("", "updated_at")?;
    Ok(ForumTopicRecord {
        public_id: parse_sqlite_uuid(&pid)?,
        tenant_public_id,
        board_public_id: opt_uuid_sqlite(row, "board_public_id")?,
        workspace_path: row.try_get("", "workspace_path")?,
        slug: row.try_get("", "slug")?,
        title: row.try_get("", "title")?,
        description: row.try_get("", "description")?,
        status_code: RecordStatus::try_from(status_i16)?,
        pinned: pinned_i32 != 0,
        created_by: row.try_get("", "created_by")?,
        linked_task_ids: decode_string_array(&tasks_s),
        linked_memory_ids: decode_string_array(&mems_s),
        created_at: parse_sqlite_ts(&cr),
        updated_at: parse_sqlite_ts(&up),
    })
}

fn row_to_forum_post_pg(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<ForumPostRecord> {
    let author_i16: i16 = row.try_get("", "author_kind")?;
    let harness_i16: i16 = row.try_get("", "harness_kind")?;
    let post_i16: i16 = row.try_get("", "post_kind")?;
    Ok(ForumPostRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        topic_public_id: row.try_get("", "topic_public_id")?,
        topic_slug: row.try_get("", "topic_slug")?,
        topic_title: row.try_get("", "topic_title")?,
        workspace_path: row.try_get("", "workspace_path")?,
        author_kind: AuthorKindCode::try_from(author_i16)?,
        author_id: row.try_get("", "author_id")?,
        harness_kind: HarnessKind::try_from(harness_i16)?,
        post_kind: ForumPostKindCode::try_from(post_i16)?,
        body: row.try_get("", "body")?,
        file_refs: row.try_get("", "file_refs")?,
        task_ids: row.try_get("", "task_ids")?,
        memory_ids: row.try_get("", "memory_ids")?,
        pinned: row.try_get("", "pinned")?,
        created_at: row.try_get("", "created_at")?,
    })
}

fn row_to_forum_post_sqlite(
    row: &QueryResult,
    tenant_public_id: Uuid,
) -> DbResult<ForumPostRecord> {
    let pid: String = row.try_get("", "public_id")?;
    let topic_pid: String = row.try_get("", "topic_public_id")?;
    let author_i16: i16 = row.try_get("", "author_kind")?;
    let harness_i16: i16 = row.try_get("", "harness_kind")?;
    let post_i16: i16 = row.try_get("", "post_kind")?;
    let refs_s: String = row.try_get("", "file_refs")?;
    let tasks_s: String = row.try_get("", "task_ids")?;
    let mems_s: String = row.try_get("", "memory_ids")?;
    let pinned_i32: i32 = row.try_get("", "pinned")?;
    let cr: String = row.try_get("", "created_at")?;
    Ok(ForumPostRecord {
        public_id: parse_sqlite_uuid(&pid)?,
        tenant_public_id,
        topic_public_id: parse_sqlite_uuid(&topic_pid)?,
        topic_slug: row.try_get("", "topic_slug")?,
        topic_title: row.try_get("", "topic_title")?,
        workspace_path: row.try_get("", "workspace_path")?,
        author_kind: AuthorKindCode::try_from(author_i16)?,
        author_id: row.try_get("", "author_id")?,
        harness_kind: HarnessKind::try_from(harness_i16)?,
        post_kind: ForumPostKindCode::try_from(post_i16)?,
        body: row.try_get("", "body")?,
        file_refs: decode_string_array(&refs_s),
        task_ids: decode_string_array(&tasks_s),
        memory_ids: decode_string_array(&mems_s),
        pinned: pinned_i32 != 0,
        created_at: parse_sqlite_ts(&cr),
    })
}

fn row_to_dm_pg(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<DirectMessageRecord> {
    let harness_i16: i16 = row.try_get("", "from_harness")?;
    let author_i16: i16 = row.try_get("", "author_kind")?;
    let status_i16: i16 = row.try_get("", "status_code")?;
    Ok(DirectMessageRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        from_session_id: row.try_get("", "from_session_id")?,
        from_pane_id: row.try_get("", "from_pane_id")?,
        from_workspace_path: row.try_get("", "from_workspace_path")?,
        from_harness: HarnessKind::try_from(harness_i16)?,
        author_kind: AuthorKindCode::try_from(author_i16)?,
        to_session_id: row.try_get("", "to_session_id")?,
        to_pane_id: row.try_get("", "to_pane_id")?,
        to_workspace_path: row.try_get("", "to_workspace_path")?,
        subject: row.try_get("", "subject")?,
        body: row.try_get("", "body")?,
        status_code: RecordStatus::try_from(status_i16)?,
        cross_repo: row.try_get("", "cross_repo")?,
        created_at: row.try_get("", "created_at")?,
        read_at: row.try_get("", "read_at")?,
    })
}

fn row_to_dm_sqlite(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<DirectMessageRecord> {
    let pid: String = row.try_get("", "public_id")?;
    let harness_i16: i16 = row.try_get("", "from_harness")?;
    let author_i16: i16 = row.try_get("", "author_kind")?;
    let status_i16: i16 = row.try_get("", "status_code")?;
    let cross_i32: i32 = row.try_get("", "cross_repo")?;
    let cr: String = row.try_get("", "created_at")?;
    let rd: Option<String> = row.try_get("", "read_at")?;
    Ok(DirectMessageRecord {
        public_id: parse_sqlite_uuid(&pid)?,
        tenant_public_id,
        from_session_id: row.try_get("", "from_session_id")?,
        from_pane_id: row.try_get("", "from_pane_id")?,
        from_workspace_path: row.try_get("", "from_workspace_path")?,
        from_harness: HarnessKind::try_from(harness_i16)?,
        author_kind: AuthorKindCode::try_from(author_i16)?,
        to_session_id: row.try_get("", "to_session_id")?,
        to_pane_id: row.try_get("", "to_pane_id")?,
        to_workspace_path: row.try_get("", "to_workspace_path")?,
        subject: row.try_get("", "subject")?,
        body: row.try_get("", "body")?,
        status_code: RecordStatus::try_from(status_i16)?,
        cross_repo: cross_i32 != 0,
        created_at: parse_sqlite_ts(&cr),
        read_at: rd.as_deref().map(parse_sqlite_ts),
    })
}

fn normalize_slug(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

fn default_topic_title(slug: &str) -> String {
    slug.split(['-', '_'])
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl ScopedDb {
    /// Creates or updates an intra-repo forum topic scoped strictly by `workspace_path`.
    #[tracing::instrument(name = "aa_db.upsert_forum_topic", skip(self, input))]
    pub async fn upsert_forum_topic(
        &self,
        input: UpsertForumTopicInput,
    ) -> DbResult<ForumTopicRecord> {
        let workspace_path = input.workspace_path.trim().to_string();
        if workspace_path.is_empty() {
            return Err(DbError::InvalidInput(
                "forum topic workspace_path cannot be empty".to_string(),
            ));
        }
        let slug = normalize_slug(&input.slug);
        if slug.is_empty() {
            return Err(DbError::InvalidInput(
                "forum topic slug cannot be empty".to_string(),
            ));
        }
        let title = if input.title.trim().is_empty() {
            default_topic_title(&slug)
        } else {
            input.title.trim().to_string()
        };
        let description = input.description.trim().to_string();
        let created_by = if input.created_by.trim().is_empty() {
            "agent".to_string()
        } else {
            input.created_by.trim().to_string()
        };
        let tenant_id = self.scope.tenant_id;
        let tenant_public_id = self.scope.tenant_public_id;
        let board_public_id = input.board_public_id;
        let backend = self.pool().get_database_backend();

        if backend == DbBackend::Sqlite {
            let pid = Uuid::new_v4();
            let now = sqlite_now_rfc3339();
            let tasks_json = encode_string_array(&input.linked_task_ids);
            let mems_json = encode_string_array(&input.linked_memory_ids);
            return self
                .with_tx(|tx| {
                    Box::pin(async move {
                        let board_id: Option<i64> = if let Some(bpid) = board_public_id {
                            Some(
                                tx.query_one_raw(Statement::from_sql_and_values(
                                    DbBackend::Sqlite,
                                    "SELECT id FROM boards WHERE tenant_id = $1 AND public_id = $2",
                                    [tenant_id.into(), bpid.to_string().into()],
                                ))
                                .await
                                .map_err(DbError::from_db_err)?
                                .ok_or_else(|| DbError::NotFound(format!("board {bpid}")))?
                                .try_get("", "id")?,
                            )
                        } else {
                            None
                        };

                        let row = tx
                            .query_one_raw(Statement::from_sql_and_values(
                                DbBackend::Sqlite,
                                "INSERT INTO forum_topics (
                                    public_id, tenant_id, board_id, workspace_path, slug, title,
                                    description, status_code, pinned, created_by,
                                    linked_task_ids, linked_memory_ids, created_at, updated_at
                                ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13)
                                ON CONFLICT (tenant_id, workspace_path, slug) DO UPDATE
                                   SET title = excluded.title,
                                       description = CASE WHEN excluded.description <> '' THEN excluded.description ELSE forum_topics.description END,
                                       pinned = excluded.pinned OR forum_topics.pinned,
                                       board_id = COALESCE(excluded.board_id, forum_topics.board_id),
                                       updated_at = excluded.updated_at
                                RETURNING public_id, NULL AS board_public_id, workspace_path, slug, title,
                                          description, status_code, pinned, created_by,
                                          linked_task_ids, linked_memory_ids, created_at, updated_at",
                                [
                                    pid.to_string().into(),
                                    tenant_id.into(),
                                    board_id.into(),
                                    workspace_path.into(),
                                    slug.into(),
                                    title.into(),
                                    description.into(),
                                    RecordStatus::Active.as_i16().into(),
                                    i32::from(input.pinned).into(),
                                    created_by.into(),
                                    tasks_json.into(),
                                    mems_json.into(),
                                    now.into(),
                                ],
                            ))
                            .await
                            .map_err(DbError::from_db_err)?
                            .ok_or_else(|| DbError::NotFound("failed to upsert forum topic".to_string()))?;
                        let mut rec = row_to_forum_topic_sqlite(&row, tenant_public_id)?;
                        rec.board_public_id = board_public_id;
                        Ok(rec)
                    })
                })
                .await;
        }

        self.with_tx(|tx| {
            Box::pin(async move {
                let board_id: Option<i64> = if let Some(bpid) = board_public_id {
                    Some(
                        tx.query_one_raw(Statement::from_sql_and_values(
                            DbBackend::Postgres,
                            "SELECT id FROM boards WHERE public_id = $1",
                            [bpid.into()],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?
                        .ok_or_else(|| DbError::NotFound(format!("board {bpid}")))?
                        .try_get("", "id")?,
                    )
                } else {
                    None
                };

                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO forum_topics (
                            tenant_id, board_id, workspace_path, slug, title, description,
                            status_code, pinned, created_by, linked_task_ids, linked_memory_ids
                        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                        ON CONFLICT (tenant_id, workspace_path, slug) DO UPDATE
                           SET title = EXCLUDED.title,
                               description = CASE WHEN EXCLUDED.description <> '' THEN EXCLUDED.description ELSE forum_topics.description END,
                               pinned = EXCLUDED.pinned OR forum_topics.pinned,
                               board_id = COALESCE(EXCLUDED.board_id, forum_topics.board_id),
                               updated_at = NOW()
                        RETURNING public_id, NULL::uuid AS board_public_id, workspace_path, slug, title,
                                  description, status_code, pinned, created_by,
                                  linked_task_ids, linked_memory_ids, created_at, updated_at",
                        [
                            tenant_id.into(),
                            board_id.into(),
                            workspace_path.into(),
                            slug.into(),
                            title.into(),
                            description.into(),
                            RecordStatus::Active.as_i16().into(),
                            input.pinned.into(),
                            created_by.into(),
                            input.linked_task_ids.into(),
                            input.linked_memory_ids.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to upsert forum topic".to_string()))?;
                let mut rec = row_to_forum_topic_pg(&row, tenant_public_id)?;
                rec.board_public_id = board_public_id;
                Ok(rec)
            })
        })
        .await
    }

    /// Lists forum topics strictly scoped to `workspace_path`, pinned first.
    #[tracing::instrument(name = "aa_db.list_forum_topics", skip(self))]
    pub async fn list_forum_topics(
        &self,
        workspace_path: &str,
        limit: i64,
    ) -> DbResult<Vec<ForumTopicRecord>> {
        let ws = workspace_path.trim().to_string();
        if ws.is_empty() {
            return Err(DbError::InvalidInput(
                "forum workspace_path cannot be empty".to_string(),
            ));
        }
        let tenant_id = self.scope.tenant_id;
        let tenant_public_id = self.scope.tenant_public_id;
        let cap = limit.clamp(1, 200);
        let backend = self.pool().get_database_backend();

        self.with_tx(|tx| {
            Box::pin(async move {
                if backend == DbBackend::Sqlite {
                    let rows = tx
                        .query_all_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            "SELECT ft.public_id, b.public_id AS board_public_id, ft.workspace_path,
                                    ft.slug, ft.title, ft.description, ft.status_code, ft.pinned,
                                    ft.created_by, ft.linked_task_ids, ft.linked_memory_ids,
                                    ft.created_at, ft.updated_at
                             FROM forum_topics ft
                             LEFT JOIN boards b ON b.id = ft.board_id
                             WHERE ft.tenant_id = $1 AND ft.workspace_path = $2 AND ft.status_code = $3
                             ORDER BY ft.pinned DESC, ft.updated_at DESC
                             LIMIT $4",
                            [
                                tenant_id.into(),
                                ws.into(),
                                RecordStatus::Active.as_i16().into(),
                                cap.into(),
                            ],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?;
                    let mut out = Vec::with_capacity(rows.len());
                    for row in rows {
                        out.push(row_to_forum_topic_sqlite(&row, tenant_public_id)?);
                    }
                    return Ok(out);
                }

                let rows = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT ft.public_id, b.public_id AS board_public_id, ft.workspace_path,
                                ft.slug, ft.title, ft.description, ft.status_code, ft.pinned,
                                ft.created_by, ft.linked_task_ids, ft.linked_memory_ids,
                                ft.created_at, ft.updated_at
                         FROM forum_topics ft
                         LEFT JOIN boards b ON b.id = ft.board_id
                         WHERE ft.workspace_path = $1 AND ft.status_code = $2
                         ORDER BY ft.pinned DESC, ft.updated_at DESC
                         LIMIT $3",
                        [ws.into(), RecordStatus::Active.as_i16().into(), cap.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;
                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    out.push(row_to_forum_topic_pg(&row, tenant_public_id)?);
                }
                Ok(out)
            })
        })
        .await
    }

    /// Publishes a post to an intra-repo forum topic, enforcing topic/workspace match
    /// and sanitizing non-operator bodies via [`PiiSanitizer`].
    #[tracing::instrument(name = "aa_db.create_forum_post", skip(self, input))]
    pub async fn create_forum_post(
        &self,
        input: CreateForumPostInput,
    ) -> DbResult<ForumPostRecord> {
        let workspace_path = input.workspace_path.trim().to_string();
        if workspace_path.is_empty() {
            return Err(DbError::InvalidInput(
                "forum post workspace_path cannot be empty".to_string(),
            ));
        }
        let raw_body = input.body.trim();
        if raw_body.is_empty() {
            return Err(DbError::InvalidInput(
                "forum post body cannot be empty".to_string(),
            ));
        }
        let author_kind = input.author_kind.unwrap_or(AuthorKindCode::Agent);
        let harness_kind = input.harness_kind.unwrap_or(HarnessKind::GenericMcp);
        let post_kind = input.post_kind.unwrap_or(ForumPostKindCode::Update);
        let author_id = if input.author_id.trim().is_empty() {
            "agent".to_string()
        } else {
            input.author_id.trim().to_string()
        };
        let body = if author_kind == AuthorKindCode::Operator {
            raw_body.to_string()
        } else {
            PiiSanitizer::new().sanitize_text(raw_body).into_owned()
        };
        let topic_public_id = input.topic_public_id;
        let slug = input
            .topic_slug
            .as_deref()
            .map(normalize_slug)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "general".to_string());
        let topic_title = input
            .topic_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| default_topic_title(&slug));
        let tenant_id = self.scope.tenant_id;
        let tenant_public_id = self.scope.tenant_public_id;
        let backend = self.pool().get_database_backend();

        let rec = if backend == DbBackend::Sqlite {
            let pid = Uuid::new_v4();
            let now = sqlite_now_rfc3339();
            let refs_json = encode_string_array(&input.file_refs);
            let tasks_json = encode_string_array(&input.task_ids);
            let mems_json = encode_string_array(&input.memory_ids);
            self.with_tx(|tx| {
                Box::pin(async move {
                    let (topic_id, resolved_pid, resolved_slug, resolved_title) =
                        if let Some(tpid) = topic_public_id {
                            let trow = tx
                                .query_one_raw(Statement::from_sql_and_values(
                                    DbBackend::Sqlite,
                                    "SELECT id, public_id, workspace_path, slug, title
                                     FROM forum_topics
                                     WHERE tenant_id = $1 AND public_id = $2",
                                    [tenant_id.into(), tpid.to_string().into()],
                                ))
                                .await
                                .map_err(DbError::from_db_err)?
                                .ok_or_else(|| DbError::NotFound(format!("forum_topic {tpid}")))?;
                            let tws: String = trow.try_get("", "workspace_path")?;
                            if tws != workspace_path {
                                return Err(DbError::PermissionDenied(
                                    "forum topic belongs to a different repository".to_string(),
                                ));
                            }
                            (
                                trow.try_get::<i64>("", "id")?,
                                tpid,
                                trow.try_get::<String>("", "slug")?,
                                trow.try_get::<String>("", "title")?,
                            )
                        } else {
                            let new_tpid = Uuid::new_v4();
                            let trow = tx
                                .query_one_raw(Statement::from_sql_and_values(
                                    DbBackend::Sqlite,
                                    "INSERT INTO forum_topics (
                                        public_id, tenant_id, workspace_path, slug, title,
                                        description, status_code, pinned, created_by,
                                        linked_task_ids, linked_memory_ids, created_at, updated_at
                                    ) VALUES ($1, $2, $3, $4, $5, '', $6, 0, $7, '[]', '[]', $8, $8)
                                    ON CONFLICT (tenant_id, workspace_path, slug) DO UPDATE
                                       SET updated_at = excluded.updated_at
                                    RETURNING id, public_id, slug, title",
                                    [
                                        new_tpid.to_string().into(),
                                        tenant_id.into(),
                                        workspace_path.clone().into(),
                                        slug.clone().into(),
                                        topic_title.clone().into(),
                                        RecordStatus::Active.as_i16().into(),
                                        author_id.clone().into(),
                                        now.clone().into(),
                                    ],
                                ))
                                .await
                                .map_err(DbError::from_db_err)?
                                .ok_or_else(|| {
                                    DbError::NotFound("failed to upsert forum topic".to_string())
                                })?;
                            let rpid: String = trow.try_get("", "public_id")?;
                            (
                                trow.try_get::<i64>("", "id")?,
                                parse_sqlite_uuid(&rpid)?,
                                trow.try_get::<String>("", "slug")?,
                                trow.try_get::<String>("", "title")?,
                            )
                        };

                    tx.execute_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "INSERT INTO forum_posts (
                            public_id, tenant_id, topic_id, workspace_path, author_kind,
                            author_id, harness_kind, post_kind, body, file_refs, task_ids,
                            memory_ids, pinned, created_at
                        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
                        [
                            pid.to_string().into(),
                            tenant_id.into(),
                            topic_id.into(),
                            workspace_path.clone().into(),
                            author_kind.as_i16().into(),
                            author_id.clone().into(),
                            harness_kind.as_i16().into(),
                            post_kind.as_i16().into(),
                            body.clone().into(),
                            refs_json.into(),
                            tasks_json.into(),
                            mems_json.into(),
                            i32::from(input.pinned).into(),
                            now.clone().into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                    tx.execute_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "UPDATE forum_topics SET updated_at = $1 WHERE id = $2",
                        [now.clone().into(), topic_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                    Ok(ForumPostRecord {
                        public_id: pid,
                        tenant_public_id,
                        topic_public_id: resolved_pid,
                        topic_slug: resolved_slug,
                        topic_title: resolved_title,
                        workspace_path,
                        author_kind,
                        author_id,
                        harness_kind,
                        post_kind,
                        body,
                        file_refs: input.file_refs,
                        task_ids: input.task_ids,
                        memory_ids: input.memory_ids,
                        pinned: input.pinned,
                        created_at: parse_sqlite_ts(&now),
                    })
                })
            })
            .await?
        } else {
            self.with_tx(|tx| {
                Box::pin(async move {
                    let (topic_id, resolved_pid, resolved_slug, resolved_title) =
                        if let Some(tpid) = topic_public_id {
                            let trow = tx
                                .query_one_raw(Statement::from_sql_and_values(
                                    DbBackend::Postgres,
                                    "SELECT id, public_id, workspace_path, slug, title
                                     FROM forum_topics
                                     WHERE public_id = $1",
                                    [tpid.into()],
                                ))
                                .await
                                .map_err(DbError::from_db_err)?
                                .ok_or_else(|| DbError::NotFound(format!("forum_topic {tpid}")))?;
                            let tws: String = trow.try_get("", "workspace_path")?;
                            if tws != workspace_path {
                                return Err(DbError::PermissionDenied(
                                    "forum topic belongs to a different repository".to_string(),
                                ));
                            }
                            (
                                trow.try_get::<i64>("", "id")?,
                                tpid,
                                trow.try_get::<String>("", "slug")?,
                                trow.try_get::<String>("", "title")?,
                            )
                        } else {
                            let trow = tx
                                .query_one_raw(Statement::from_sql_and_values(
                                    DbBackend::Postgres,
                                    "INSERT INTO forum_topics (
                                        tenant_id, workspace_path, slug, title, description,
                                        status_code, pinned, created_by
                                    ) VALUES ($1, $2, $3, $4, '', $5, false, $6)
                                    ON CONFLICT (tenant_id, workspace_path, slug) DO UPDATE
                                       SET updated_at = NOW()
                                    RETURNING id, public_id, slug, title",
                                    [
                                        tenant_id.into(),
                                        workspace_path.clone().into(),
                                        slug.clone().into(),
                                        topic_title.clone().into(),
                                        RecordStatus::Active.as_i16().into(),
                                        author_id.clone().into(),
                                    ],
                                ))
                                .await
                                .map_err(DbError::from_db_err)?
                                .ok_or_else(|| {
                                    DbError::NotFound("failed to upsert forum topic".to_string())
                                })?;
                            (
                                trow.try_get::<i64>("", "id")?,
                                trow.try_get::<Uuid>("", "public_id")?,
                                trow.try_get::<String>("", "slug")?,
                                trow.try_get::<String>("", "title")?,
                            )
                        };

                    let row = tx
                        .query_one_raw(Statement::from_sql_and_values(
                            DbBackend::Postgres,
                            "INSERT INTO forum_posts (
                                tenant_id, topic_id, workspace_path, author_kind, author_id,
                                harness_kind, post_kind, body, file_refs, task_ids, memory_ids, pinned
                            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
                            RETURNING public_id, created_at",
                            [
                                tenant_id.into(),
                                topic_id.into(),
                                workspace_path.clone().into(),
                                author_kind.as_i16().into(),
                                author_id.clone().into(),
                                harness_kind.as_i16().into(),
                                post_kind.as_i16().into(),
                                body.clone().into(),
                                input.file_refs.clone().into(),
                                input.task_ids.clone().into(),
                                input.memory_ids.clone().into(),
                                input.pinned.into(),
                            ],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?
                        .ok_or_else(|| DbError::NotFound("failed to insert forum post".to_string()))?;

                    tx.execute_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE forum_topics SET updated_at = NOW() WHERE id = $1",
                        [topic_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                    Ok(ForumPostRecord {
                        public_id: row.try_get("", "public_id")?,
                        tenant_public_id,
                        topic_public_id: resolved_pid,
                        topic_slug: resolved_slug,
                        topic_title: resolved_title,
                        workspace_path,
                        author_kind,
                        author_id,
                        harness_kind,
                        post_kind,
                        body,
                        file_refs: input.file_refs,
                        task_ids: input.task_ids,
                        memory_ids: input.memory_ids,
                        pinned: input.pinned,
                        created_at: row.try_get("", "created_at")?,
                    })
                })
            })
            .await?
        };

        counter!("aa_db_forum_posts_created_total").increment(1);
        Ok(rec)
    }

    /// Lists forum posts strictly scoped to `workspace_path`, sorting pinned directives first.
    #[tracing::instrument(name = "aa_db.list_forum_posts", skip(self))]
    pub async fn list_forum_posts(
        &self,
        workspace_path: &str,
        topic_slug: Option<&str>,
        topic_public_id: Option<Uuid>,
        limit: i64,
    ) -> DbResult<Vec<ForumPostRecord>> {
        let ws = workspace_path.trim().to_string();
        if ws.is_empty() {
            return Err(DbError::InvalidInput(
                "forum workspace_path cannot be empty".to_string(),
            ));
        }
        let slug_opt = topic_slug.map(normalize_slug).filter(|s| !s.is_empty());
        let cap = limit.clamp(1, 200);
        let tenant_id = self.scope.tenant_id;
        let tenant_public_id = self.scope.tenant_public_id;
        let backend = self.pool().get_database_backend();

        self.with_tx(|tx| {
            Box::pin(async move {
                if backend == DbBackend::Sqlite {
                    let rows = tx
                        .query_all_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            "SELECT fp.public_id, ft.public_id AS topic_public_id,
                                    ft.slug AS topic_slug, ft.title AS topic_title,
                                    fp.workspace_path, fp.author_kind, fp.author_id,
                                    fp.harness_kind, fp.post_kind, fp.body, fp.file_refs,
                                    fp.task_ids, fp.memory_ids, fp.pinned, fp.created_at
                             FROM forum_posts fp
                             JOIN forum_topics ft ON ft.id = fp.topic_id
                             WHERE fp.tenant_id = $1
                               AND fp.workspace_path = $2
                               AND ft.workspace_path = $2
                               AND ($3 IS NULL OR ft.slug = $3)
                               AND ($4 IS NULL OR ft.public_id = $4)
                             ORDER BY fp.pinned DESC, fp.created_at DESC, fp.id DESC
                             LIMIT $5",
                            [
                                tenant_id.into(),
                                ws.into(),
                                slug_opt.into(),
                                topic_public_id.map(|u| u.to_string()).into(),
                                cap.into(),
                            ],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?;
                    let mut out = Vec::with_capacity(rows.len());
                    for row in rows {
                        out.push(row_to_forum_post_sqlite(&row, tenant_public_id)?);
                    }
                    return Ok(out);
                }

                let rows = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT fp.public_id, ft.public_id AS topic_public_id,
                                ft.slug AS topic_slug, ft.title AS topic_title,
                                fp.workspace_path, fp.author_kind, fp.author_id,
                                fp.harness_kind, fp.post_kind, fp.body, fp.file_refs,
                                fp.task_ids, fp.memory_ids, fp.pinned, fp.created_at
                         FROM forum_posts fp
                         JOIN forum_topics ft ON ft.id = fp.topic_id
                         WHERE fp.workspace_path = $1
                           AND ft.workspace_path = $1
                           AND ($2::text IS NULL OR ft.slug = $2)
                           AND ($3::uuid IS NULL OR ft.public_id = $3)
                         ORDER BY fp.pinned DESC, fp.created_at DESC, fp.id DESC
                         LIMIT $4",
                        [
                            ws.into(),
                            slug_opt.into(),
                            topic_public_id.into(),
                            cap.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;
                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    out.push(row_to_forum_post_pg(&row, tenant_public_id)?);
                }
                Ok(out)
            })
        })
        .await
    }

    /// Sends a unicast Direct Message (allowed intra-repo and inter-repo). Rejects broadcast DMs
    /// and sanitizes non-operator messages whose target repo differs or is unspecified.
    #[tracing::instrument(name = "aa_db.send_direct_message", skip(self, input))]
    pub async fn send_direct_message(
        &self,
        input: SendDirectMessageInput,
    ) -> DbResult<DirectMessageRecord> {
        let to_session_id = input.to_session_id.unwrap_or_default().trim().to_string();
        let to_pane_id = input.to_pane_id.unwrap_or_default().trim().to_string();
        if to_session_id.is_empty() && to_pane_id.is_empty() {
            return Err(DbError::InvalidInput(
                "direct message requires to_session_id or to_pane_id (broadcast DMs are forbidden; use an intra-repo forum instead)".to_string(),
            ));
        }
        let from_session_id = input.from_session_id.trim().to_string();
        if from_session_id.is_empty() {
            return Err(DbError::InvalidInput(
                "direct message from_session_id cannot be empty".to_string(),
            ));
        }
        let raw_body = input.body.trim();
        if raw_body.is_empty() {
            return Err(DbError::InvalidInput(
                "direct message body cannot be empty".to_string(),
            ));
        }
        let from_pane_id = input.from_pane_id.unwrap_or_default().trim().to_string();
        let from_workspace_path = input
            .from_workspace_path
            .unwrap_or_default()
            .trim()
            .to_string();
        let to_workspace_path = input
            .to_workspace_path
            .unwrap_or_default()
            .trim()
            .to_string();
        let from_harness = input.from_harness.unwrap_or(HarnessKind::GenericMcp);
        let author_kind = input.author_kind.unwrap_or(AuthorKindCode::Agent);
        let cross_repo = !from_workspace_path.is_empty()
            && !to_workspace_path.is_empty()
            && from_workspace_path != to_workspace_path;
        let must_sanitize =
            author_kind != AuthorKindCode::Operator && (cross_repo || to_workspace_path.is_empty());
        let (subject, body) = if must_sanitize {
            let san = PiiSanitizer::new();
            (
                san.sanitize_text(input.subject.trim()).into_owned(),
                san.sanitize_text(raw_body).into_owned(),
            )
        } else {
            (input.subject.trim().to_string(), raw_body.to_string())
        };
        let tenant_id = self.scope.tenant_id;
        let tenant_public_id = self.scope.tenant_public_id;
        let backend = self.pool().get_database_backend();

        let rec = if backend == DbBackend::Sqlite {
            let pid = Uuid::new_v4();
            let now = sqlite_now_rfc3339();
            self.with_tx(|tx| {
                Box::pin(async move {
                    tx.execute_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "INSERT INTO direct_messages (
                            public_id, tenant_id, from_session_id, from_pane_id,
                            from_workspace_path, from_harness, author_kind, to_session_id,
                            to_pane_id, to_workspace_path, subject, body, status_code,
                            cross_repo, created_at
                        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
                        [
                            pid.to_string().into(),
                            tenant_id.into(),
                            from_session_id.clone().into(),
                            from_pane_id.clone().into(),
                            from_workspace_path.clone().into(),
                            from_harness.as_i16().into(),
                            author_kind.as_i16().into(),
                            to_session_id.clone().into(),
                            to_pane_id.clone().into(),
                            to_workspace_path.clone().into(),
                            subject.clone().into(),
                            body.clone().into(),
                            RecordStatus::Active.as_i16().into(),
                            i32::from(cross_repo).into(),
                            now.clone().into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                    Ok(DirectMessageRecord {
                        public_id: pid,
                        tenant_public_id,
                        from_session_id,
                        from_pane_id,
                        from_workspace_path,
                        from_harness,
                        author_kind,
                        to_session_id,
                        to_pane_id,
                        to_workspace_path,
                        subject,
                        body,
                        status_code: RecordStatus::Active,
                        cross_repo,
                        created_at: parse_sqlite_ts(&now),
                        read_at: None,
                    })
                })
            })
            .await?
        } else {
            self.with_tx(|tx| {
                Box::pin(async move {
                    let row = tx
                        .query_one_raw(Statement::from_sql_and_values(
                            DbBackend::Postgres,
                            "INSERT INTO direct_messages (
                                tenant_id, from_session_id, from_pane_id, from_workspace_path,
                                from_harness, author_kind, to_session_id, to_pane_id,
                                to_workspace_path, subject, body, status_code, cross_repo
                            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                            RETURNING public_id, created_at",
                            [
                                tenant_id.into(),
                                from_session_id.clone().into(),
                                from_pane_id.clone().into(),
                                from_workspace_path.clone().into(),
                                from_harness.as_i16().into(),
                                author_kind.as_i16().into(),
                                to_session_id.clone().into(),
                                to_pane_id.clone().into(),
                                to_workspace_path.clone().into(),
                                subject.clone().into(),
                                body.clone().into(),
                                RecordStatus::Active.as_i16().into(),
                                cross_repo.into(),
                            ],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?
                        .ok_or_else(|| {
                            DbError::NotFound("failed to insert direct message".to_string())
                        })?;

                    Ok(DirectMessageRecord {
                        public_id: row.try_get("", "public_id")?,
                        tenant_public_id,
                        from_session_id,
                        from_pane_id,
                        from_workspace_path,
                        from_harness,
                        author_kind,
                        to_session_id,
                        to_pane_id,
                        to_workspace_path,
                        subject,
                        body,
                        status_code: RecordStatus::Active,
                        cross_repo,
                        created_at: row.try_get("", "created_at")?,
                        read_at: None,
                    })
                })
            })
            .await?
        };

        counter!("aa_db_dms_sent_total", "cross_repo" => cross_repo.to_string()).increment(1);
        Ok(rec)
    }

    /// Lists Direct Messages addressed to `(session_id, pane_id)`, or all DMs for operator audit
    /// when both recipient filters are omitted.
    #[tracing::instrument(name = "aa_db.list_direct_messages", skip(self))]
    pub async fn list_direct_messages(
        &self,
        to_session_id: Option<&str>,
        to_pane_id: Option<&str>,
        unread_only: bool,
        limit: i64,
    ) -> DbResult<Vec<DirectMessageRecord>> {
        let sid = to_session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let pid = to_pane_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let cap = limit.clamp(1, 200);
        let tenant_id = self.scope.tenant_id;
        let tenant_public_id = self.scope.tenant_public_id;
        let backend = self.pool().get_database_backend();

        self.with_tx(|tx| {
            Box::pin(async move {
                if backend == DbBackend::Sqlite {
                    let rows = tx
                        .query_all_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            "SELECT public_id, from_session_id, from_pane_id, from_workspace_path,
                                    from_harness, author_kind, to_session_id, to_pane_id,
                                    to_workspace_path, subject, body, status_code, cross_repo,
                                    created_at, read_at
                             FROM direct_messages
                             WHERE tenant_id = $1
                               AND ($2 = 0 OR status_code = $3)
                               AND (
                                   ($4 IS NULL AND $5 IS NULL)
                                   OR ($4 IS NOT NULL AND to_session_id = $4)
                                   OR ($5 IS NOT NULL AND to_pane_id = $5)
                               )
                             ORDER BY created_at DESC, id DESC
                             LIMIT $6",
                            [
                                tenant_id.into(),
                                i32::from(unread_only).into(),
                                RecordStatus::Active.as_i16().into(),
                                sid.into(),
                                pid.into(),
                                cap.into(),
                            ],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?;
                    let mut out = Vec::with_capacity(rows.len());
                    for row in rows {
                        out.push(row_to_dm_sqlite(&row, tenant_public_id)?);
                    }
                    return Ok(out);
                }

                let rows = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT public_id, from_session_id, from_pane_id, from_workspace_path,
                                from_harness, author_kind, to_session_id, to_pane_id,
                                to_workspace_path, subject, body, status_code, cross_repo,
                                created_at, read_at
                         FROM direct_messages
                         WHERE ($1::boolean = false OR status_code = $2)
                           AND (
                               ($3::text IS NULL AND $4::text IS NULL)
                               OR ($3::text IS NOT NULL AND to_session_id = $3)
                               OR ($4::text IS NOT NULL AND to_pane_id = $4)
                           )
                         ORDER BY created_at DESC, id DESC
                         LIMIT $5",
                        [
                            unread_only.into(),
                            RecordStatus::Active.as_i16().into(),
                            sid.into(),
                            pid.into(),
                            cap.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;
                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    out.push(row_to_dm_pg(&row, tenant_public_id)?);
                }
                Ok(out)
            })
        })
        .await
    }

    /// Marks a Direct Message acknowledged (`status_code = Archived`, `read_at = NOW()`).
    #[tracing::instrument(name = "aa_db.ack_direct_message", skip(self))]
    pub async fn ack_direct_message(
        &self,
        message_public_id: Uuid,
    ) -> DbResult<DirectMessageRecord> {
        let tenant_id = self.scope.tenant_id;
        let tenant_public_id = self.scope.tenant_public_id;
        let backend = self.pool().get_database_backend();

        self.with_tx(|tx| {
            Box::pin(async move {
                if backend == DbBackend::Sqlite {
                    let now = sqlite_now_rfc3339();
                    let row = tx
                        .query_one_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            "UPDATE direct_messages
                             SET status_code = $1, read_at = $2
                             WHERE tenant_id = $3 AND public_id = $4
                             RETURNING public_id, from_session_id, from_pane_id, from_workspace_path,
                                       from_harness, author_kind, to_session_id, to_pane_id,
                                       to_workspace_path, subject, body, status_code, cross_repo,
                                       created_at, read_at",
                            [
                                RecordStatus::Archived.as_i16().into(),
                                now.into(),
                                tenant_id.into(),
                                message_public_id.to_string().into(),
                            ],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?
                        .ok_or_else(|| DbError::NotFound(format!("direct_message {message_public_id}")))?;
                    return row_to_dm_sqlite(&row, tenant_public_id);
                }

                let row = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE direct_messages
                         SET status_code = $1, read_at = NOW()
                         WHERE public_id = $2
                         RETURNING public_id, from_session_id, from_pane_id, from_workspace_path,
                                   from_harness, author_kind, to_session_id, to_pane_id,
                                   to_workspace_path, subject, body, status_code, cross_repo,
                                   created_at, read_at",
                        [RecordStatus::Archived.as_i16().into(), message_public_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("direct_message {message_public_id}")))?;
                row_to_dm_pg(&row, tenant_public_id)
            })
        })
        .await
    }
}
