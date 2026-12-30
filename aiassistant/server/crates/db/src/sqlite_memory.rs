//! Embedded SQLite implementation of memory persistence (`preferences`,
//! `facts`, `team_lessons`), knowledge-graph CRUD (`entities`, `relationships`),
//! pure-Rust cosine `>= 0.90` contradiction detection, and FTS5 + exact-cosine
//! RRF (`k = 60`) hybrid recall.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use aa_protocol::enums::{DomainCode, HarnessKind, LessonKindCode, RecordStatus, ScopeCode};
use sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, QueryResult, Statement};
use uuid::Uuid;

use crate::error::{DbError, DbResult};
use crate::memory::{
    allowed_memory_domains, compute_content_hash, sanitize_fields, validate_embedding,
};
use crate::models::{
    CreateEntityInput, CreateFactInput, CreateRelationshipInput, CreateTeamLessonInput,
    EntityRecord, FactRecord, GraphEdgeHit, HybridRecallQuery, HybridRecallResult, MemoryKind,
    PreferenceRecord, RecalledMemory, RelationshipRecord, TeamLessonRecord, UpsertMemoryOutcome,
    UpsertPreferenceInput,
};
use crate::scope::ScopedDb;
use crate::sqlite_vec::{
    build_fts5_query, cosine_similarity, decode_embedding_blob, decode_string_array,
    encode_embedding_blob, encode_string_array, parse_sqlite_ts, parse_sqlite_uuid,
    sqlite_now_rfc3339,
};

const RRF_K: f64 = 60.0;
const CONTRADICTION_COSINE_THRESHOLD: f64 = 0.90;

fn parse_opt_uuid(row: &QueryResult, col: &str) -> DbResult<Option<Uuid>> {
    let raw: Option<String> = row.try_get("", col)?;
    match raw.filter(|s| !s.trim().is_empty()) {
        Some(s) => Ok(Some(parse_sqlite_uuid(&s)?)),
        None => Ok(None),
    }
}

fn sqlite_row_to_preference(
    row: &QueryResult,
    tenant_public_id: Uuid,
    sanitized: bool,
) -> DbResult<PreferenceRecord> {
    let pid_str: String = row.try_get("", "public_id")?;
    let scope_i16: i16 = row.try_get("", "scope_code")?;
    let domain_i16: i16 = row.try_get("", "domain_code")?;
    let status_i16: i16 = row.try_get("", "status_code")?;
    let meta_str: String = row.try_get("", "metadata")?;
    let created_str: String = row.try_get("", "created_at")?;
    let updated_str: String = row.try_get("", "updated_at")?;
    Ok(PreferenceRecord {
        public_id: parse_sqlite_uuid(&pid_str)?,
        tenant_public_id,
        team_public_id: parse_opt_uuid(row, "team_public_id")?,
        owner_user_public_id: parse_opt_uuid(row, "owner_user_public_id")?,
        workspace_path: row.try_get("", "workspace_path").unwrap_or_default(),
        scope_code: ScopeCode::try_from(scope_i16)?,
        domain_code: DomainCode::try_from(domain_i16)?,
        status_code: RecordStatus::try_from(status_i16)?,
        key: row.try_get("", "key")?,
        title: row.try_get("", "title")?,
        content: row.try_get("", "content")?,
        recall_count: row.try_get("", "recall_count")?,
        session_count: row.try_get("", "session_count")?,
        superseded_by_public_id: parse_opt_uuid(row, "superseded_by_public_id")?,
        content_hash: row.try_get("", "content_hash")?,
        metadata: serde_json::from_str(&meta_str).unwrap_or_else(|_| serde_json::json!({})),
        sanitized,
        created_at: parse_sqlite_ts(&created_str),
        updated_at: parse_sqlite_ts(&updated_str),
    })
}

fn sqlite_row_to_fact(row: &QueryResult, tenant_public_id: Uuid) -> DbResult<FactRecord> {
    let pid_str: String = row.try_get("", "public_id")?;
    let scope_i16: i16 = row.try_get("", "scope_code")?;
    let domain_i16: i16 = row.try_get("", "domain_code")?;
    let status_i16: i16 = row.try_get("", "status_code")?;
    let harness_i16: i16 = row.try_get("", "source_harness")?;
    let tags_str: String = row.try_get("", "tags")?;
    let refs_str: String = row.try_get("", "file_refs")?;
    let meta_str: String = row.try_get("", "metadata")?;
    let created_str: String = row.try_get("", "created_at")?;
    let updated_str: String = row.try_get("", "updated_at")?;
    Ok(FactRecord {
        public_id: parse_sqlite_uuid(&pid_str)?,
        tenant_public_id,
        team_public_id: parse_opt_uuid(row, "team_public_id")?,
        owner_user_public_id: parse_opt_uuid(row, "owner_user_public_id")?,
        workspace_path: row.try_get("", "workspace_path").unwrap_or_default(),
        scope_code: ScopeCode::try_from(scope_i16)?,
        domain_code: DomainCode::try_from(domain_i16)?,
        status_code: RecordStatus::try_from(status_i16)?,
        source_harness: HarnessKind::try_from(harness_i16)?,
        key: row.try_get("", "key")?,
        title: row.try_get("", "title")?,
        content: row.try_get("", "content")?,
        tags: decode_string_array(&tags_str),
        file_refs: decode_string_array(&refs_str),
        recall_count: row.try_get("", "recall_count")?,
        session_count: row.try_get("", "session_count")?,
        superseded_by_public_id: parse_opt_uuid(row, "superseded_by_public_id")?,
        content_hash: row.try_get("", "content_hash")?,
        metadata: serde_json::from_str(&meta_str).unwrap_or_else(|_| serde_json::json!({})),
        created_at: parse_sqlite_ts(&created_str),
        updated_at: parse_sqlite_ts(&updated_str),
    })
}

fn sqlite_row_to_team_lesson(
    row: &QueryResult,
    tenant_public_id: Uuid,
) -> DbResult<TeamLessonRecord> {
    let pid_str: String = row.try_get("", "public_id")?;
    let scope_i16: i16 = row.try_get("", "scope_code")?;
    let domain_i16: i16 = row.try_get("", "domain_code")?;
    let lesson_i16: i16 = row.try_get("", "lesson_kind")?;
    let status_i16: i16 = row.try_get("", "status_code")?;
    let tags_str: String = row.try_get("", "tags")?;
    let refs_str: String = row.try_get("", "file_refs")?;
    let created_str: String = row.try_get("", "created_at")?;
    let updated_str: String = row.try_get("", "updated_at")?;
    Ok(TeamLessonRecord {
        public_id: parse_sqlite_uuid(&pid_str)?,
        tenant_public_id,
        team_public_id: parse_opt_uuid(row, "team_public_id")?,
        owner_user_public_id: parse_opt_uuid(row, "owner_user_public_id")?,
        workspace_path: row.try_get("", "workspace_path").unwrap_or_default(),
        scope_code: ScopeCode::try_from(scope_i16)?,
        domain_code: DomainCode::try_from(domain_i16)?,
        lesson_kind: LessonKindCode::try_from(lesson_i16)?,
        title: row.try_get("", "title")?,
        content: row.try_get("", "content")?,
        tags: decode_string_array(&tags_str),
        file_refs: decode_string_array(&refs_str),
        recall_count: row.try_get("", "recall_count")?,
        session_count: row.try_get("", "session_count")?,
        superseded_by_public_id: parse_opt_uuid(row, "superseded_by_public_id")?,
        status_code: RecordStatus::try_from(status_i16)?,
        created_at: parse_sqlite_ts(&created_str),
        updated_at: parse_sqlite_ts(&updated_str),
    })
}

/// Inserts or deduplicates a preference in SQLite with cosine `>= 0.90` contradiction superseding.
pub(crate) async fn upsert_preference(
    db: &ScopedDb,
    input: UpsertPreferenceInput,
) -> DbResult<UpsertMemoryOutcome<PreferenceRecord>> {
    let key = input.key.trim().to_string();
    if key.is_empty() || input.title.trim().is_empty() || input.content.trim().is_empty() {
        return Err(DbError::InvalidInput(
            "preference key, title, and content must not be empty".to_string(),
        ));
    }
    let scope_code = input.scope_code.unwrap_or(ScopeCode::User);
    let domain_code = input.domain_code.unwrap_or(DomainCode::Ea);
    let workspace_path = if scope_code == ScopeCode::User && domain_code == DomainCode::Ea {
        String::new()
    } else {
        input.workspace_path.unwrap_or_default().trim().to_string()
    };
    let _ = validate_embedding(input.embedding.as_ref())?;
    let embedding_vec = input.embedding.clone();
    let embedding_blob: Option<Vec<u8>> = embedding_vec.as_deref().map(encode_embedding_blob);
    let (title, content, metadata, sanitized) =
        sanitize_fields(scope_code, &input.title, &input.content, input.metadata);
    let content_hash = compute_content_hash(&title, &content);
    let metadata_json = metadata.to_string();

    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let user_id = db.scope.user_id;
    let user_public_id = db.scope.user_public_id;
    let default_team_ids = db.scope.team_ids.clone();
    let team_public_id = input.team_public_id;

    db.with_tx(|tx| {
        Box::pin(async move {
            let team_id = match scope_code {
                ScopeCode::Team | ScopeCode::Workspace => {
                    ScopedDb::resolve_team_internal_id(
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

            if let Some(existing_row) = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT p.id, p.public_id, t.public_id AS team_public_id,
                            u.public_id AS owner_user_public_id, p.scope_code, p.domain_code,
                            p.status_code, p.key, p.title, p.content, p.recall_count,
                            p.session_count, s.public_id AS superseded_by_public_id,
                            p.content_hash, p.metadata, p.created_at, p.updated_at
                     FROM preferences p
                     LEFT JOIN teams t ON t.id = p.team_id
                     LEFT JOIN users u ON u.id = p.owner_user_id
                     LEFT JOIN preferences s ON s.id = p.superseded_by_id
                     WHERE p.tenant_id = $1
                       AND p.scope_code = $2
                       AND p.workspace_path = $3
                       AND p.key = $4
                       AND p.content_hash = $5
                       AND p.status_code = $6
                     ORDER BY p.id DESC
                     LIMIT 1",
                    [
                        tenant_id.into(),
                        scope_code.as_i16().into(),
                        workspace_path.clone().into(),
                        key.clone().into(),
                        content_hash.clone().into(),
                        RecordStatus::Active.as_i16().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
            {
                let record = sqlite_row_to_preference(&existing_row, tenant_public_id, sanitized)?;
                return Ok(UpsertMemoryOutcome {
                    record,
                    deduplicated: true,
                    superseded_public_ids: Vec::new(),
                });
            }

            let new_pid = Uuid::new_v4();
            let now = sqlite_now_rfc3339();
            let inserted = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO preferences (
                        public_id, tenant_id, team_id, owner_user_id, workspace_path, scope_code, domain_code,
                        status_code, key, title, content, embedding, content_hash, metadata,
                        created_at, updated_at
                    ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $15)
                    RETURNING id, public_id, created_at, updated_at",
                    [
                        new_pid.to_string().into(),
                        tenant_id.into(),
                        team_id.into(),
                        owner_id.into(),
                        workspace_path.clone().into(),
                        scope_code.as_i16().into(),
                        domain_code.as_i16().into(),
                        RecordStatus::Active.as_i16().into(),
                        key.clone().into(),
                        title.clone().into(),
                        content.clone().into(),
                        embedding_blob.into(),
                        content_hash.clone().into(),
                        metadata_json.into(),
                        now.clone().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound("failed to insert preference".to_string()))?;

            let new_id: i64 = inserted.try_get("", "id")?;
            let created_str: String = inserted.try_get("", "created_at")?;
            let updated_str: String = inserted.try_get("", "updated_at")?;

            let mut superseded_public_ids = Vec::new();
            if let Some(ref qvec) = embedding_vec {
                let candidates = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "SELECT id, public_id, embedding
                         FROM preferences
                         WHERE tenant_id = $1
                           AND id <> $2
                           AND scope_code = $3
                           AND workspace_path = $7
                           AND key = $4
                           AND status_code = $5
                           AND content_hash <> $6
                           AND embedding IS NOT NULL",
                        [
                            tenant_id.into(),
                            new_id.into(),
                            scope_code.as_i16().into(),
                            key.clone().into(),
                            RecordStatus::Active.as_i16().into(),
                            content_hash.clone().into(),
                            workspace_path.clone().into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                for cand in candidates {
                    let cand_id: i64 = cand.try_get("", "id")?;
                    let cand_pid_str: String = cand.try_get("", "public_id")?;
                    let cand_blob: Vec<u8> = cand.try_get("", "embedding")?;
                    if let Some(cand_vec) = decode_embedding_blob(&cand_blob)
                        && cosine_similarity(qvec, &cand_vec) >= CONTRADICTION_COSINE_THRESHOLD
                    {
                        tx.execute_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            "UPDATE preferences
                             SET status_code = $1, superseded_by_id = $2, updated_at = $3
                             WHERE id = $4",
                            [
                                RecordStatus::Deprecated.as_i16().into(),
                                new_id.into(),
                                now.clone().into(),
                                cand_id.into(),
                            ],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?;
                        superseded_public_ids.push(parse_sqlite_uuid(&cand_pid_str)?);
                    }
                }
            }

            Ok(UpsertMemoryOutcome {
                record: PreferenceRecord {
                    public_id: new_pid,
                    tenant_public_id,
                    team_public_id,
                    owner_user_public_id: owner_id.map(|_| user_public_id),
                    workspace_path,
                    scope_code,
                    domain_code,
                    status_code: RecordStatus::Active,
                    key,
                    title,
                    content,
                    recall_count: 0,
                    session_count: 0,
                    superseded_by_public_id: None,
                    content_hash,
                    metadata,
                    sanitized,
                    created_at: parse_sqlite_ts(&created_str),
                    updated_at: parse_sqlite_ts(&updated_str),
                },
                deduplicated: false,
                superseded_public_ids,
            })
        })
    })
    .await
}

/// Inserts or deduplicates a fact in SQLite with cosine `>= 0.90` contradiction superseding.
pub(crate) async fn create_fact(
    db: &ScopedDb,
    input: CreateFactInput,
) -> DbResult<UpsertMemoryOutcome<FactRecord>> {
    if input.title.trim().is_empty() || input.content.trim().is_empty() {
        return Err(DbError::InvalidInput(
            "fact title and content must not be empty".to_string(),
        ));
    }
    let scope_code = input.scope_code.unwrap_or(ScopeCode::Workspace);
    let domain_code = input.domain_code.unwrap_or(DomainCode::General);
    let workspace_path = if scope_code == ScopeCode::User && domain_code == DomainCode::Ea {
        String::new()
    } else {
        input.workspace_path.unwrap_or_default().trim().to_string()
    };
    let source_harness = input.source_harness.unwrap_or(HarnessKind::GenericMcp);
    let _ = validate_embedding(input.embedding.as_ref())?;
    let embedding_vec = input.embedding.clone();
    let embedding_blob: Option<Vec<u8>> = embedding_vec.as_deref().map(encode_embedding_blob);
    let (title, content, metadata, _sanitized) =
        sanitize_fields(scope_code, &input.title, &input.content, input.metadata);
    let key = input.key.unwrap_or_default().trim().to_string();
    let topic_key = if key.is_empty() {
        title.clone()
    } else {
        key.clone()
    };
    let content_hash = compute_content_hash(&title, &content);
    let tags = input.tags;
    let file_refs = input.file_refs;
    let tags_json = encode_string_array(&tags);
    let refs_json = encode_string_array(&file_refs);
    let metadata_json = metadata.to_string();

    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let user_id = db.scope.user_id;
    let user_public_id = db.scope.user_public_id;
    let default_team_ids = db.scope.team_ids.clone();
    let team_public_id = input.team_public_id;

    db.with_tx(|tx| {
        Box::pin(async move {
            let team_id = match scope_code {
                ScopeCode::Team | ScopeCode::Workspace => {
                    ScopedDb::resolve_team_internal_id(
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

            if let Some(existing_row) = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT f.id, f.public_id, t.public_id AS team_public_id,
                            u.public_id AS owner_user_public_id, f.scope_code, f.domain_code,
                            f.status_code, f.source_harness, f.key, f.title, f.content,
                            f.tags, f.file_refs, f.recall_count, f.session_count,
                            s.public_id AS superseded_by_public_id, f.content_hash, f.metadata,
                            f.created_at, f.updated_at
                     FROM facts f
                     LEFT JOIN teams t ON t.id = f.team_id
                     LEFT JOIN users u ON u.id = f.owner_user_id
                     LEFT JOIN facts s ON s.id = f.superseded_by_id
                     WHERE f.tenant_id = $1
                       AND f.scope_code = $2
                       AND f.workspace_path = $3
                       AND f.content_hash = $4
                       AND f.status_code = $5
                     ORDER BY f.id DESC
                     LIMIT 1",
                    [
                        tenant_id.into(),
                        scope_code.as_i16().into(),
                        workspace_path.clone().into(),
                        content_hash.clone().into(),
                        RecordStatus::Active.as_i16().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
            {
                let record = sqlite_row_to_fact(&existing_row, tenant_public_id)?;
                return Ok(UpsertMemoryOutcome {
                    record,
                    deduplicated: true,
                    superseded_public_ids: Vec::new(),
                });
            }

            let new_pid = Uuid::new_v4();
            let now = sqlite_now_rfc3339();
            let inserted = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO facts (
                        public_id, tenant_id, team_id, owner_user_id, workspace_path, scope_code, domain_code,
                        status_code, source_harness, key, title, content, tags, file_refs,
                        embedding, content_hash, metadata, created_at, updated_at
                    ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $18)
                    RETURNING id, created_at, updated_at",
                    [
                        new_pid.to_string().into(),
                        tenant_id.into(),
                        team_id.into(),
                        owner_id.into(),
                        workspace_path.clone().into(),
                        scope_code.as_i16().into(),
                        domain_code.as_i16().into(),
                        RecordStatus::Active.as_i16().into(),
                        source_harness.as_i16().into(),
                        key.clone().into(),
                        title.clone().into(),
                        content.clone().into(),
                        tags_json.into(),
                        refs_json.into(),
                        embedding_blob.into(),
                        content_hash.clone().into(),
                        metadata_json.into(),
                        now.clone().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound("failed to insert fact".to_string()))?;

            let new_id: i64 = inserted.try_get("", "id")?;
            let created_str: String = inserted.try_get("", "created_at")?;
            let updated_str: String = inserted.try_get("", "updated_at")?;

            let mut superseded_public_ids = Vec::new();
            if let Some(ref qvec) = embedding_vec {
                let candidates = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "SELECT id, public_id, embedding
                         FROM facts
                         WHERE tenant_id = $1
                           AND id <> $2
                           AND scope_code = $3
                           AND workspace_path = $7
                           AND (key = $4 OR title = $4)
                           AND status_code = $5
                           AND content_hash <> $6
                           AND embedding IS NOT NULL",
                        [
                            tenant_id.into(),
                            new_id.into(),
                            scope_code.as_i16().into(),
                            topic_key.into(),
                            RecordStatus::Active.as_i16().into(),
                            content_hash.clone().into(),
                            workspace_path.clone().into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                for cand in candidates {
                    let cand_id: i64 = cand.try_get("", "id")?;
                    let cand_pid_str: String = cand.try_get("", "public_id")?;
                    let cand_blob: Vec<u8> = cand.try_get("", "embedding")?;
                    if let Some(cand_vec) = decode_embedding_blob(&cand_blob)
                        && cosine_similarity(qvec, &cand_vec) >= CONTRADICTION_COSINE_THRESHOLD
                    {
                        tx.execute_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            "UPDATE facts
                             SET status_code = $1, superseded_by_id = $2, updated_at = $3
                             WHERE id = $4",
                            [
                                RecordStatus::Deprecated.as_i16().into(),
                                new_id.into(),
                                now.clone().into(),
                                cand_id.into(),
                            ],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?;
                        superseded_public_ids.push(parse_sqlite_uuid(&cand_pid_str)?);
                    }
                }
            }

            Ok(UpsertMemoryOutcome {
                record: FactRecord {
                    public_id: new_pid,
                    tenant_public_id,
                    team_public_id,
                    owner_user_public_id: owner_id.map(|_| user_public_id),
                    workspace_path,
                    scope_code,
                    domain_code,
                    status_code: RecordStatus::Active,
                    source_harness,
                    key,
                    title,
                    content,
                    tags,
                    file_refs,
                    recall_count: 0,
                    session_count: 0,
                    superseded_by_public_id: None,
                    content_hash,
                    metadata,
                    created_at: parse_sqlite_ts(&created_str),
                    updated_at: parse_sqlite_ts(&updated_str),
                },
                deduplicated: false,
                superseded_public_ids,
            })
        })
    })
    .await
}

/// Inserts or deduplicates a team lesson in SQLite.
pub(crate) async fn create_team_lesson(
    db: &ScopedDb,
    input: CreateTeamLessonInput,
) -> DbResult<UpsertMemoryOutcome<TeamLessonRecord>> {
    if input.title.trim().is_empty() || input.content.trim().is_empty() {
        return Err(DbError::InvalidInput(
            "team lesson title and content must not be empty".to_string(),
        ));
    }
    let scope_code = input.scope_code.unwrap_or(ScopeCode::Team);
    let domain_code = input.domain_code.unwrap_or(DomainCode::Tpm);
    let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
    let lesson_kind = input.lesson_kind.unwrap_or(LessonKindCode::Convention);
    let _ = validate_embedding(input.embedding.as_ref())?;
    let embedding_vec = input.embedding.clone();
    let embedding_blob: Option<Vec<u8>> = embedding_vec.as_deref().map(encode_embedding_blob);
    let (title, content, _metadata, _sanitized) =
        sanitize_fields(scope_code, &input.title, &input.content, None);
    let content_hash = compute_content_hash(&title, &content);
    let tags = input.tags;
    let file_refs = input.file_refs;
    let tags_json = encode_string_array(&tags);
    let refs_json = encode_string_array(&file_refs);

    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let user_id = db.scope.user_id;
    let user_public_id = db.scope.user_public_id;
    let default_team_ids = db.scope.team_ids.clone();
    let team_public_id = input.team_public_id;

    db.with_tx(|tx| {
        Box::pin(async move {
            let team_id = match scope_code {
                ScopeCode::Team | ScopeCode::Workspace => {
                    ScopedDb::resolve_team_internal_id(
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

            if let Some(existing_row) = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT l.id, l.public_id, t.public_id AS team_public_id,
                            u.public_id AS owner_user_public_id, l.scope_code, l.domain_code,
                            l.lesson_kind, l.title, l.content, l.tags, l.file_refs,
                            l.recall_count, l.session_count,
                            s.public_id AS superseded_by_public_id, l.status_code,
                            l.created_at, l.updated_at
                     FROM team_lessons l
                     LEFT JOIN teams t ON t.id = l.team_id
                     LEFT JOIN users u ON u.id = l.owner_user_id
                     LEFT JOIN team_lessons s ON s.id = l.superseded_by_id
                     WHERE l.tenant_id = $1
                       AND l.scope_code = $2
                       AND l.workspace_path = $3
                       AND l.content_hash = $4
                       AND l.status_code = $5
                     ORDER BY l.id DESC
                     LIMIT 1",
                    [
                        tenant_id.into(),
                        scope_code.as_i16().into(),
                        workspace_path.clone().into(),
                        content_hash.clone().into(),
                        RecordStatus::Active.as_i16().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
            {
                let record = sqlite_row_to_team_lesson(&existing_row, tenant_public_id)?;
                return Ok(UpsertMemoryOutcome {
                    record,
                    deduplicated: true,
                    superseded_public_ids: Vec::new(),
                });
            }

            let new_pid = Uuid::new_v4();
            let now = sqlite_now_rfc3339();
            let inserted = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO team_lessons (
                        public_id, tenant_id, team_id, owner_user_id, workspace_path, scope_code, domain_code,
                        lesson_kind, title, content, tags, file_refs, embedding,
                        content_hash, status_code, created_at, updated_at
                    ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $16)
                    RETURNING id, created_at, updated_at",
                    [
                        new_pid.to_string().into(),
                        tenant_id.into(),
                        team_id.into(),
                        owner_id.into(),
                        workspace_path.clone().into(),
                        scope_code.as_i16().into(),
                        domain_code.as_i16().into(),
                        lesson_kind.as_i16().into(),
                        title.clone().into(),
                        content.clone().into(),
                        tags_json.into(),
                        refs_json.into(),
                        embedding_blob.into(),
                        content_hash.into(),
                        RecordStatus::Active.as_i16().into(),
                        now.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound("failed to insert team lesson".to_string()))?;

            let created_str: String = inserted.try_get("", "created_at")?;
            let updated_str: String = inserted.try_get("", "updated_at")?;

            Ok(UpsertMemoryOutcome {
                record: TeamLessonRecord {
                    public_id: new_pid,
                    tenant_public_id,
                    team_public_id,
                    owner_user_public_id: owner_id.map(|_| user_public_id),
                    workspace_path,
                    scope_code,
                    domain_code,
                    lesson_kind,
                    title,
                    content,
                    tags,
                    file_refs,
                    recall_count: 0,
                    session_count: 0,
                    superseded_by_public_id: None,
                    status_code: RecordStatus::Active,
                    created_at: parse_sqlite_ts(&created_str),
                    updated_at: parse_sqlite_ts(&updated_str),
                },
                deduplicated: false,
                superseded_public_ids: Vec::new(),
            })
        })
    })
    .await
}

/// Idempotently upserts a knowledge-graph entity in SQLite.
pub(crate) async fn create_entity(
    db: &ScopedDb,
    input: CreateEntityInput,
) -> DbResult<EntityRecord> {
    let kind = input.kind.trim().to_string();
    let name = input.name.trim().to_string();
    if kind.is_empty() || name.is_empty() {
        return Err(DbError::InvalidInput(
            "entity kind and name must not be empty".to_string(),
        ));
    }
    let scope_code = input.scope_code.unwrap_or(ScopeCode::Workspace);
    let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
    let _ = validate_embedding(input.embedding.as_ref())?;
    let embedding_blob: Option<Vec<u8>> = input.embedding.as_deref().map(encode_embedding_blob);
    let summary = input.summary.trim().to_string();

    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let user_id = db.scope.user_id;
    let user_public_id = db.scope.user_public_id;
    let default_team_ids = db.scope.team_ids.clone();
    let team_public_id = input.team_public_id;

    db.with_tx(|tx| {
        Box::pin(async move {
            let team_id = match scope_code {
                ScopeCode::Team | ScopeCode::Workspace => {
                    ScopedDb::resolve_team_internal_id(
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
            let now = sqlite_now_rfc3339();

            if let Some(existing) = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT id, public_id, summary, created_at, updated_at
                     FROM entities
                     WHERE tenant_id = $1
                       AND scope_code = $2
                       AND workspace_path = $3
                       AND lower(kind) = lower($4)
                       AND lower(name) = lower($5)
                     ORDER BY id ASC
                     LIMIT 1",
                    [
                        tenant_id.into(),
                        scope_code.as_i16().into(),
                        workspace_path.clone().into(),
                        kind.clone().into(),
                        name.clone().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
            {
                let existing_id: i64 = existing.try_get("", "id")?;
                let existing_pid: String = existing.try_get("", "public_id")?;
                let existing_summary: String = existing.try_get("", "summary")?;
                let created_str: String = existing.try_get("", "created_at")?;
                let updated_str: String = existing.try_get("", "updated_at")?;
                let final_summary = if !summary.is_empty() && summary != existing_summary {
                    tx.execute_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "UPDATE entities SET summary = $1, updated_at = $2 WHERE id = $3",
                        [summary.clone().into(), now.into(), existing_id.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;
                    summary
                } else {
                    existing_summary
                };
                return Ok(EntityRecord {
                    public_id: parse_sqlite_uuid(&existing_pid)?,
                    tenant_public_id,
                    team_public_id,
                    owner_user_public_id: owner_id.map(|_| user_public_id),
                    workspace_path,
                    scope_code,
                    kind,
                    name,
                    summary: final_summary,
                    created_at: parse_sqlite_ts(&created_str),
                    updated_at: parse_sqlite_ts(&updated_str),
                });
            }

            let new_pid = Uuid::new_v4();
            let row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO entities (
                        public_id, tenant_id, team_id, owner_user_id, workspace_path, scope_code,
                        kind, name, summary, embedding, created_at, updated_at
                    ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $11)
                    RETURNING created_at, updated_at",
                    [
                        new_pid.to_string().into(),
                        tenant_id.into(),
                        team_id.into(),
                        owner_id.into(),
                        workspace_path.clone().into(),
                        scope_code.as_i16().into(),
                        kind.clone().into(),
                        name.clone().into(),
                        summary.clone().into(),
                        embedding_blob.into(),
                        now.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound("failed to insert entity".to_string()))?;

            let created_str: String = row.try_get("", "created_at")?;
            let updated_str: String = row.try_get("", "updated_at")?;
            Ok(EntityRecord {
                public_id: new_pid,
                tenant_public_id,
                team_public_id,
                owner_user_public_id: owner_id.map(|_| user_public_id),
                workspace_path,
                scope_code,
                kind,
                name,
                summary,
                created_at: parse_sqlite_ts(&created_str),
                updated_at: parse_sqlite_ts(&updated_str),
            })
        })
    })
    .await
}

/// Idempotently creates a directed relationship between two entities in SQLite.
pub(crate) async fn create_relationship(
    db: &ScopedDb,
    input: CreateRelationshipInput,
) -> DbResult<RelationshipRecord> {
    let relation = input.relation.trim().to_string();
    if relation.is_empty() {
        return Err(DbError::InvalidInput(
            "relationship relation must not be empty".to_string(),
        ));
    }
    let scope_code = input.scope_code.unwrap_or(ScopeCode::Workspace);
    let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
    let weight = input.weight.unwrap_or(1.0);
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let user_id = db.scope.user_id;
    let default_team_ids = db.scope.team_ids.clone();
    let team_public_id = input.team_public_id;
    let from_pid = input.from_entity_public_id;
    let to_pid = input.to_entity_public_id;

    db.with_tx(|tx| {
        Box::pin(async move {
            let team_id = match scope_code {
                ScopeCode::Team | ScopeCode::Workspace => {
                    ScopedDb::resolve_team_internal_id(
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

            let from_row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT id FROM entities WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), from_pid.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("from_entity {from_pid}")))?;
            let from_id: i64 = from_row.try_get("", "id")?;

            let to_row = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT id FROM entities WHERE tenant_id = $1 AND public_id = $2",
                    [tenant_id.into(), to_pid.to_string().into()],
                ))
                .await
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("to_entity {to_pid}")))?;
            let to_id: i64 = to_row.try_get("", "id")?;

            if let Some(existing) = tx
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT public_id, weight, status_code, created_at
                     FROM relationships
                     WHERE tenant_id = $1
                       AND from_entity_id = $2
                       AND to_entity_id = $3
                       AND lower(relation) = lower($4)
                       AND status_code = $5
                     ORDER BY id ASC
                     LIMIT 1",
                    [
                        tenant_id.into(),
                        from_id.into(),
                        to_id.into(),
                        relation.clone().into(),
                        RecordStatus::Active.as_i16().into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?
            {
                let pid_str: String = existing.try_get("", "public_id")?;
                let created_str: String = existing.try_get("", "created_at")?;
                let status_i16: i16 = existing.try_get("", "status_code")?;
                return Ok(RelationshipRecord {
                    public_id: parse_sqlite_uuid(&pid_str)?,
                    tenant_public_id,
                    workspace_path,
                    scope_code,
                    from_entity_public_id: from_pid,
                    to_entity_public_id: to_pid,
                    relation,
                    weight: existing.try_get("", "weight")?,
                    status_code: RecordStatus::try_from(status_i16)?,
                    created_at: parse_sqlite_ts(&created_str),
                });
            }

            let new_pid = Uuid::new_v4();
            let now = sqlite_now_rfc3339();
            tx.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO relationships (
                    public_id, tenant_id, team_id, owner_user_id, workspace_path, scope_code,
                    from_entity_id, to_entity_id, relation, weight, status_code, created_at
                ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
                [
                    new_pid.to_string().into(),
                    tenant_id.into(),
                    team_id.into(),
                    owner_id.into(),
                    workspace_path.clone().into(),
                    scope_code.as_i16().into(),
                    from_id.into(),
                    to_id.into(),
                    relation.clone().into(),
                    weight.into(),
                    RecordStatus::Active.as_i16().into(),
                    now.clone().into(),
                ],
            ))
            .await
            .map_err(DbError::from_db_err)?;

            Ok(RelationshipRecord {
                public_id: new_pid,
                tenant_public_id,
                workspace_path,
                scope_code,
                from_entity_public_id: from_pid,
                to_entity_public_id: to_pid,
                relation,
                weight,
                status_code: RecordStatus::Active,
                created_at: parse_sqlite_ts(&now),
            })
        })
    })
    .await
}

/// Lists graph entities from SQLite, strictly scoped when `workspace_path` is `Some`.
pub(crate) async fn list_entities(
    db: &ScopedDb,
    workspace_path: Option<&str>,
    kind_filter: Option<&str>,
    limit: i64,
) -> DbResult<Vec<EntityRecord>> {
    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;
    let ws_opt = workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let kind_opt = kind_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let capped = limit.clamp(1, 500);

    db.with_tx(|tx| {
        Box::pin(async move {
            let rows = tx
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT e.public_id, t.public_id AS team_public_id,
                            u.public_id AS owner_user_public_id, e.workspace_path, e.scope_code,
                            e.kind, e.name, e.summary, e.created_at, e.updated_at
                     FROM entities e
                     LEFT JOIN teams t ON t.id = e.team_id
                     LEFT JOIN users u ON u.id = e.owner_user_id
                     WHERE e.tenant_id = $1
                       AND ($2 IS NULL OR lower(e.kind) = lower($2))
                       AND ($3 IS NULL OR e.workspace_path = $3)
                     ORDER BY e.updated_at DESC, e.id DESC
                     LIMIT $4",
                    [
                        tenant_id.into(),
                        kind_opt.into(),
                        ws_opt.into(),
                        capped.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let pid_str: String = row.try_get("", "public_id")?;
                let scope_i16: i16 = row.try_get("", "scope_code")?;
                let created_str: String = row.try_get("", "created_at")?;
                let updated_str: String = row.try_get("", "updated_at")?;
                out.push(EntityRecord {
                    public_id: parse_sqlite_uuid(&pid_str)?,
                    tenant_public_id,
                    team_public_id: parse_opt_uuid(&row, "team_public_id")?,
                    owner_user_public_id: parse_opt_uuid(&row, "owner_user_public_id")?,
                    workspace_path: row.try_get("", "workspace_path").unwrap_or_default(),
                    scope_code: ScopeCode::try_from(scope_i16)?,
                    kind: row.try_get("", "kind")?,
                    name: row.try_get("", "name")?,
                    summary: row.try_get("", "summary")?,
                    created_at: parse_sqlite_ts(&created_str),
                    updated_at: parse_sqlite_ts(&updated_str),
                });
            }
            Ok(out)
        })
    })
    .await
}

/// Lists active directed graph edges from SQLite, strictly scoped when `workspace_path` is `Some`.
pub(crate) async fn list_graph_edges(
    db: &ScopedDb,
    workspace_path: Option<&str>,
    limit: i64,
) -> DbResult<Vec<GraphEdgeHit>> {
    let tenant_id = db.scope.tenant_id;
    let ws_opt = workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let capped = limit.clamp(1, 500);
    db.with_tx(|tx| {
        Box::pin(async move {
            let rows = tx
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT ef.public_id AS from_public_id, ef.kind AS from_kind, ef.name AS from_name,
                            et.public_id AS to_public_id, et.kind AS to_kind, et.name AS to_name,
                            r.relation, r.weight
                     FROM relationships r
                     JOIN entities ef ON ef.id = r.from_entity_id
                     JOIN entities et ON et.id = r.to_entity_id
                     WHERE r.tenant_id = $1 AND r.status_code = $2
                       AND ($3 IS NULL OR (r.workspace_path = $3 AND ef.workspace_path = $3 AND et.workspace_path = $3))
                     ORDER BY r.id DESC
                     LIMIT $4",
                    [
                        tenant_id.into(),
                        RecordStatus::Active.as_i16().into(),
                        ws_opt.into(),
                        capped.into(),
                    ],
                ))
                .await
                .map_err(DbError::from_db_err)?;

            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let from_str: String = row.try_get("", "from_public_id")?;
                let to_str: String = row.try_get("", "to_public_id")?;
                out.push(GraphEdgeHit {
                    from_entity_public_id: parse_sqlite_uuid(&from_str)?,
                    from_kind: row.try_get("", "from_kind")?,
                    from_name: row.try_get("", "from_name")?,
                    to_entity_public_id: parse_sqlite_uuid(&to_str)?,
                    to_kind: row.try_get("", "to_kind")?,
                    to_name: row.try_get("", "to_name")?,
                    relation: row.try_get("", "relation")?,
                    weight: row.try_get("", "weight")?,
                    hop: 1,
                });
            }
            Ok(out)
        })
    })
    .await
}

/// Executes hybrid FTS5 + exact pure-Rust cosine RRF (`k = 60`) recall + optional DEV graph hops on SQLite.
pub(crate) async fn hybrid_recall(
    db: &ScopedDb,
    query: &HybridRecallQuery,
) -> DbResult<HybridRecallResult> {
    let _ = validate_embedding(query.query_embedding.as_ref())?;
    let limit = query.limit.clamp(1, 50);
    let query_text = query.query_text.trim().to_string();
    let fts_query = build_fts5_query(&query_text);
    let query_vec = query.query_embedding.clone();
    let allowed_domains: BTreeSet<i16> = allowed_memory_domains(&query.modes).into_iter().collect();
    let allowed_task_domains: BTreeSet<i16> = crate::memory::allowed_task_domains(&query.modes)
        .into_iter()
        .collect();
    let scope_filter = query.scope_filter.map(ScopeCode::as_i16);
    let domain_filter = query.domain_filter.map(DomainCode::as_i16);
    let include_rules = query.modes.tpm;
    let include_handoffs = query.modes.ea;
    let include_graph = query.modes.dev;
    let max_hops = i32::from(query.max_graph_hops.clamp(1, 2));
    let workspace_path = query
        .workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let session_id = query
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let pane_id = query
        .pane_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let tenant_id = db.scope.tenant_id;
    let tenant_public_id = db.scope.tenant_public_id;

    db.with_tx(|tx| {
        Box::pin(async move {
            let memories = run_sqlite_rrf_memory_query(
                tx,
                tenant_id,
                tenant_public_id,
                &fts_query,
                query_vec.as_deref(),
                workspace_path.as_deref(),
                &allowed_domains,
                scope_filter,
                domain_filter,
                include_rules,
                limit,
            )
            .await?;

            let graph_edges = if include_graph && (!query_text.is_empty() || query_vec.is_some()) {
                run_sqlite_graph_traversal(
                    tx,
                    tenant_id,
                    workspace_path.as_deref(),
                    &query_text,
                    query_vec.as_deref(),
                    max_hops,
                    limit,
                )
                .await?
            } else {
                Vec::new()
            };

            let pending_handoffs = if include_handoffs {
                crate::sqlite_kanban::fetch_pending_handoffs_scoped(
                    tx,
                    tenant_id,
                    tenant_public_id,
                    workspace_path.as_deref(),
                    session_id.as_deref(),
                    pane_id.as_deref(),
                    limit as i64,
                )
                .await?
            } else {
                Vec::new()
            };

            let open_tasks = crate::sqlite_kanban::fetch_open_tasks_for_workspace(
                tx,
                tenant_id,
                tenant_public_id,
                workspace_path.as_deref(),
                &allowed_task_domains,
                limit as i64,
            )
            .await?;

            Ok(HybridRecallResult {
                memories,
                graph_edges,
                pending_handoffs,
                open_tasks,
                active_rules: Vec::new(),
            })
        })
    })
    .await
}

struct SqliteMemoryCandidate {
    kind: MemoryKind,
    public_id: Uuid,
    scope_code: ScopeCode,
    domain_code: DomainCode,
    status_code: RecordStatus,
    lesson_kind: LessonKindCode,
    title: String,
    content: String,
    tags: Vec<String>,
    file_refs: Vec<String>,
    recall_count: i32,
    embedding: Option<Vec<f32>>,
    created_at: time::OffsetDateTime,
    updated_at: time::OffsetDateTime,
}

#[allow(clippy::too_many_arguments)]
async fn run_sqlite_rrf_memory_query(
    tx: &DatabaseTransaction,
    tenant_id: i64,
    tenant_public_id: Uuid,
    fts_query: &str,
    query_vec: Option<&[f32]>,
    workspace_path: Option<&str>,
    allowed_domains: &BTreeSet<i16>,
    scope_filter: Option<i16>,
    domain_filter: Option<i16>,
    include_rules: bool,
    limit: usize,
) -> DbResult<Vec<RecalledMemory>> {
    if allowed_domains.is_empty() {
        return Ok(Vec::new());
    }
    let active = RecordStatus::Active.as_i16();
    let ws_opt = workspace_path.map(str::trim).filter(|s| !s.is_empty());
    let user_scope = ScopeCode::User.as_i16();
    let ea_domain = DomainCode::Ea.as_i16();
    let tenant_scope = ScopeCode::Tenant.as_i16();
    let mut pool: HashMap<(&'static str, i64), SqliteMemoryCandidate> = HashMap::new();

    // Load active preferences (strictly cross-repo only for User + EA)
    let pref_rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT id, public_id, workspace_path, scope_code, domain_code, status_code, title, content,
                    recall_count, embedding, created_at, updated_at
             FROM preferences
             WHERE tenant_id = $1 AND status_code = $2
               AND ($3 IS NULL OR workspace_path = $3 OR (scope_code = $4 AND domain_code = $5))",
            [
                tenant_id.into(),
                active.into(),
                ws_opt.map(ToString::to_string).into(),
                user_scope.into(),
                ea_domain.into(),
            ],
        ))
        .await
        .map_err(DbError::from_db_err)?;
    for row in pref_rows {
        let dom: i16 = row.try_get("", "domain_code")?;
        let sc: i16 = row.try_get("", "scope_code")?;
        if !allowed_domains.contains(&dom)
            || scope_filter.is_some_and(|s| s != sc)
            || domain_filter.is_some_and(|d| d != dom)
        {
            continue;
        }
        let id: i64 = row.try_get("", "id")?;
        let pid: String = row.try_get("", "public_id")?;
        let st: i16 = row.try_get("", "status_code")?;
        let emb: Option<Vec<u8>> = row.try_get("", "embedding")?;
        let cr: String = row.try_get("", "created_at")?;
        let up: String = row.try_get("", "updated_at")?;
        pool.insert(
            ("preference", id),
            SqliteMemoryCandidate {
                kind: MemoryKind::Preference,
                public_id: parse_sqlite_uuid(&pid)?,
                scope_code: ScopeCode::try_from(sc)?,
                domain_code: DomainCode::try_from(dom)?,
                status_code: RecordStatus::try_from(st)?,
                lesson_kind: LessonKindCode::Convention,
                title: row.try_get("", "title")?,
                content: row.try_get("", "content")?,
                tags: Vec::new(),
                file_refs: Vec::new(),
                recall_count: row.try_get("", "recall_count")?,
                embedding: emb.as_deref().and_then(decode_embedding_blob),
                created_at: parse_sqlite_ts(&cr),
                updated_at: parse_sqlite_ts(&up),
            },
        );
    }

    // Load active facts (strictly cross-repo only for User + EA)
    let fact_rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT id, public_id, workspace_path, scope_code, domain_code, status_code, title, content,
                    tags, file_refs, recall_count, embedding, created_at, updated_at
             FROM facts
             WHERE tenant_id = $1 AND status_code = $2
               AND ($3 IS NULL OR workspace_path = $3 OR (scope_code = $4 AND domain_code = $5))",
            [
                tenant_id.into(),
                active.into(),
                ws_opt.map(ToString::to_string).into(),
                user_scope.into(),
                ea_domain.into(),
            ],
        ))
        .await
        .map_err(DbError::from_db_err)?;
    for row in fact_rows {
        let dom: i16 = row.try_get("", "domain_code")?;
        let sc: i16 = row.try_get("", "scope_code")?;
        if !allowed_domains.contains(&dom)
            || scope_filter.is_some_and(|s| s != sc)
            || domain_filter.is_some_and(|d| d != dom)
        {
            continue;
        }
        let id: i64 = row.try_get("", "id")?;
        let pid: String = row.try_get("", "public_id")?;
        let st: i16 = row.try_get("", "status_code")?;
        let tags_s: String = row.try_get("", "tags")?;
        let refs_s: String = row.try_get("", "file_refs")?;
        let emb: Option<Vec<u8>> = row.try_get("", "embedding")?;
        let cr: String = row.try_get("", "created_at")?;
        let up: String = row.try_get("", "updated_at")?;
        pool.insert(
            ("fact", id),
            SqliteMemoryCandidate {
                kind: MemoryKind::Fact,
                public_id: parse_sqlite_uuid(&pid)?,
                scope_code: ScopeCode::try_from(sc)?,
                domain_code: DomainCode::try_from(dom)?,
                status_code: RecordStatus::try_from(st)?,
                lesson_kind: LessonKindCode::Convention,
                title: row.try_get("", "title")?,
                content: row.try_get("", "content")?,
                tags: decode_string_array(&tags_s),
                file_refs: decode_string_array(&refs_s),
                recall_count: row.try_get("", "recall_count")?,
                embedding: emb.as_deref().and_then(decode_embedding_blob),
                created_at: parse_sqlite_ts(&cr),
                updated_at: parse_sqlite_ts(&up),
            },
        );
    }

    // Load active team lessons (strictly intra-repo)
    let lesson_rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT id, public_id, workspace_path, scope_code, domain_code, status_code, lesson_kind,
                    title, content, tags, file_refs, recall_count, embedding, created_at, updated_at
             FROM team_lessons
             WHERE tenant_id = $1 AND status_code = $2
               AND ($3 IS NULL OR workspace_path = $3)",
            [
                tenant_id.into(),
                active.into(),
                ws_opt.map(ToString::to_string).into(),
            ],
        ))
        .await
        .map_err(DbError::from_db_err)?;
    for row in lesson_rows {
        let dom: i16 = row.try_get("", "domain_code")?;
        let sc: i16 = row.try_get("", "scope_code")?;
        if !allowed_domains.contains(&dom)
            || scope_filter.is_some_and(|s| s != sc)
            || domain_filter.is_some_and(|d| d != dom)
        {
            continue;
        }
        let id: i64 = row.try_get("", "id")?;
        let pid: String = row.try_get("", "public_id")?;
        let st: i16 = row.try_get("", "status_code")?;
        let lk: i16 = row.try_get("", "lesson_kind")?;
        let tags_s: String = row.try_get("", "tags")?;
        let refs_s: String = row.try_get("", "file_refs")?;
        let emb: Option<Vec<u8>> = row.try_get("", "embedding")?;
        let cr: String = row.try_get("", "created_at")?;
        let up: String = row.try_get("", "updated_at")?;
        pool.insert(
            ("team_lesson", id),
            SqliteMemoryCandidate {
                kind: MemoryKind::TeamLesson,
                public_id: parse_sqlite_uuid(&pid)?,
                scope_code: ScopeCode::try_from(sc)?,
                domain_code: DomainCode::try_from(dom)?,
                status_code: RecordStatus::try_from(st)?,
                lesson_kind: LessonKindCode::try_from(lk)?,
                title: row.try_get("", "title")?,
                content: row.try_get("", "content")?,
                tags: decode_string_array(&tags_s),
                file_refs: decode_string_array(&refs_s),
                recall_count: row.try_get("", "recall_count")?,
                embedding: emb.as_deref().and_then(decode_embedding_blob),
                created_at: parse_sqlite_ts(&cr),
                updated_at: parse_sqlite_ts(&up),
            },
        );
    }

    if include_rules {
        let rule_rows = tx
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT id, public_id, scope_code, domain_code, status_code, code, title,
                        description, pattern_glob, tags, embedding, created_at, updated_at
                 FROM arch_rules
                 WHERE tenant_id = $1 AND status_code = $2
                   AND ($3 IS NULL OR workspace_id = $3 OR (scope_code = $4 AND workspace_id = ''))",
                [
                    tenant_id.into(),
                    active.into(),
                    ws_opt.map(ToString::to_string).into(),
                    tenant_scope.into(),
                ],
            ))
            .await
            .map_err(DbError::from_db_err)?;
        for row in rule_rows {
            let dom: i16 = row.try_get("", "domain_code")?;
            let sc: i16 = row.try_get("", "scope_code")?;
            if !allowed_domains.contains(&dom)
                || scope_filter.is_some_and(|s| s != sc)
                || domain_filter.is_some_and(|d| d != dom)
            {
                continue;
            }
            let id: i64 = row.try_get("", "id")?;
            let pid: String = row.try_get("", "public_id")?;
            let st: i16 = row.try_get("", "status_code")?;
            let code: String = row.try_get("", "code")?;
            let title: String = row.try_get("", "title")?;
            let glob: String = row.try_get("", "pattern_glob")?;
            let tags_s: String = row.try_get("", "tags")?;
            let emb: Option<Vec<u8>> = row.try_get("", "embedding")?;
            let cr: String = row.try_get("", "created_at")?;
            let up: String = row.try_get("", "updated_at")?;
            pool.insert(
                ("arch_rule", id),
                SqliteMemoryCandidate {
                    kind: MemoryKind::ArchRule,
                    public_id: parse_sqlite_uuid(&pid)?,
                    scope_code: ScopeCode::try_from(sc)?,
                    domain_code: DomainCode::try_from(dom)?,
                    status_code: RecordStatus::try_from(st)?,
                    lesson_kind: LessonKindCode::Architecture,
                    title: format!("{code}: {title}"),
                    content: row.try_get("", "description")?,
                    tags: decode_string_array(&tags_s),
                    file_refs: vec![glob],
                    recall_count: 0,
                    embedding: emb.as_deref().and_then(decode_embedding_blob),
                    created_at: parse_sqlite_ts(&cr),
                    updated_at: parse_sqlite_ts(&up),
                },
            );
        }
    }

    let mut rrf_scores: BTreeMap<(&'static str, i64), f64> = BTreeMap::new();
    let cand_limit = limit.saturating_mul(3);

    // 1. Vector cosine ranking in pure Rust
    if let Some(qvec) = query_vec {
        let mut vec_scored: Vec<((&'static str, i64), f64)> = pool
            .iter()
            .filter_map(|(&k, cand)| {
                let emb = cand.embedding.as_deref()?;
                Some((k, cosine_similarity(qvec, emb)))
            })
            .collect();
        vec_scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (rank_idx, (k, _)) in vec_scored.into_iter().take(cand_limit).enumerate() {
            *rrf_scores.entry(k).or_insert(0.0) += 1.0 / (RRF_K + (rank_idx as f64 + 1.0));
        }
    }

    // 2. SQLite FTS5 BM25 ranking
    if !fts_query.is_empty() {
        let mut fts_hits: Vec<((&'static str, i64), f64)> = Vec::new();
        let fts_tables: [(&'static str, &str); 4] = [
            ("preference", "preferences_fts"),
            ("fact", "facts_fts"),
            ("team_lesson", "team_lessons_fts"),
            ("arch_rule", "arch_rules_fts"),
        ];
        for (kind_key, tbl) in fts_tables {
            if kind_key == "arch_rule" && !include_rules {
                continue;
            }
            let sql = format!(
                "SELECT rowid AS id, bm25({tbl}) AS score
                 FROM {tbl}
                 WHERE {tbl} MATCH $1
                 ORDER BY score ASC
                 LIMIT $2"
            );
            if let Ok(rows) = tx
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    sql,
                    [fts_query.into(), (cand_limit as i64).into()],
                ))
                .await
            {
                for row in rows {
                    if let (Ok(id), Ok(score)) = (
                        row.try_get::<i64>("", "id"),
                        row.try_get::<f64>("", "score"),
                    ) && pool.contains_key(&(kind_key, id))
                    {
                        fts_hits.push(((kind_key, id), score));
                    }
                }
            }
        }
        // SQLite bm25() returns negative scores where more-negative = better match
        fts_hits.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (rank_idx, (k, _)) in fts_hits.into_iter().take(cand_limit).enumerate() {
            *rrf_scores.entry(k).or_insert(0.0) += 1.0 / (RRF_K + (rank_idx as f64 + 1.0));
        }
    }

    let mut ranked: Vec<((&'static str, i64), f64)> = rrf_scores.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));

    let mut out = Vec::with_capacity(limit.min(ranked.len()));
    for (key, score) in ranked.into_iter().take(limit) {
        if let Some(cand) = pool.remove(&key) {
            out.push(RecalledMemory {
                kind: cand.kind,
                public_id: cand.public_id,
                tenant_public_id,
                scope_code: cand.scope_code,
                domain_code: cand.domain_code,
                status_code: cand.status_code,
                lesson_kind: cand.lesson_kind,
                title: cand.title,
                content: cand.content,
                tags: cand.tags,
                file_refs: cand.file_refs,
                recall_count: u32::try_from(cand.recall_count).unwrap_or(0),
                rrf_score: score,
                created_at: cand.created_at,
                updated_at: cand.updated_at,
            });
        }
    }
    Ok(out)
}

async fn run_sqlite_graph_traversal(
    tx: &DatabaseTransaction,
    tenant_id: i64,
    workspace_path: Option<&str>,
    query_text: &str,
    query_vec: Option<&[f32]>,
    max_hops: i32,
    limit: usize,
) -> DbResult<Vec<GraphEdgeHit>> {
    let q_lower = query_text.to_ascii_lowercase();
    let ws_opt = workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let entity_rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT id, public_id, kind, name, summary, embedding
             FROM entities
             WHERE tenant_id = $1
               AND ($2 IS NULL OR workspace_path = $2)",
            [tenant_id.into(), ws_opt.clone().into()],
        ))
        .await
        .map_err(DbError::from_db_err)?;

    struct EntInfo {
        public_id: Uuid,
        kind: String,
        name: String,
    }
    let mut entities: HashMap<i64, EntInfo> = HashMap::new();
    let mut scored_seeds: Vec<(i64, f64)> = Vec::new();
    for row in entity_rows {
        let id: i64 = row.try_get("", "id")?;
        let pid: String = row.try_get("", "public_id")?;
        let kind: String = row.try_get("", "kind")?;
        let name: String = row.try_get("", "name")?;
        let summary: String = row.try_get("", "summary")?;
        let emb: Option<Vec<u8>> = row.try_get("", "embedding")?;

        let text_match = !q_lower.is_empty()
            && (name.to_ascii_lowercase().contains(&q_lower)
                || summary.to_ascii_lowercase().contains(&q_lower)
                || q_lower.contains(&name.to_ascii_lowercase()));
        let vec_score = query_vec
            .and_then(|qv| {
                emb.as_deref()
                    .and_then(decode_embedding_blob)
                    .map(|ev| cosine_similarity(qv, &ev))
            })
            .unwrap_or(0.0);
        if text_match || vec_score >= 0.5 {
            scored_seeds.push((
                id,
                if text_match {
                    2.0 + vec_score
                } else {
                    vec_score
                },
            ));
        }
        entities.insert(
            id,
            EntInfo {
                public_id: parse_sqlite_uuid(&pid)?,
                kind,
                name,
            },
        );
    }

    scored_seeds.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut frontier: BTreeSet<i64> = scored_seeds.into_iter().take(6).map(|(id, _)| id).collect();
    if frontier.is_empty() {
        return Ok(Vec::new());
    }

    let rel_rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT from_entity_id, to_entity_id, relation, weight
             FROM relationships
             WHERE tenant_id = $1 AND status_code = $2
               AND ($3 IS NULL OR workspace_path = $3)",
            [
                tenant_id.into(),
                RecordStatus::Active.as_i16().into(),
                ws_opt.into(),
            ],
        ))
        .await
        .map_err(DbError::from_db_err)?;

    let mut adj: Vec<(i64, i64, String, f32)> = Vec::with_capacity(rel_rows.len());
    for row in rel_rows {
        adj.push((
            row.try_get("", "from_entity_id")?,
            row.try_get("", "to_entity_id")?,
            row.try_get("", "relation")?,
            row.try_get("", "weight")?,
        ));
    }

    let mut out = Vec::new();
    let mut seen_edges: BTreeSet<(i64, i64, String)> = BTreeSet::new();
    for hop in 1..=max_hops {
        let mut next_frontier = BTreeSet::new();
        for &(from_id, to_id, ref rel, weight) in &adj {
            if frontier.contains(&from_id)
                && seen_edges.insert((from_id, to_id, rel.clone()))
                && let (Some(fe), Some(te)) = (entities.get(&from_id), entities.get(&to_id))
            {
                out.push(GraphEdgeHit {
                    from_entity_public_id: fe.public_id,
                    from_kind: fe.kind.clone(),
                    from_name: fe.name.clone(),
                    to_entity_public_id: te.public_id,
                    to_kind: te.kind.clone(),
                    to_name: te.name.clone(),
                    relation: rel.clone(),
                    weight,
                    hop,
                });
                next_frontier.insert(to_id);
                if out.len() >= limit {
                    return Ok(out);
                }
            }
        }
        frontier = next_frontier;
        if frontier.is_empty() {
            break;
        }
    }
    Ok(out)
}
