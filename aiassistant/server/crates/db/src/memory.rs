//! Memory persistence (`preferences`, `facts`, `team_lessons`), knowledge-graph
//! CRUD, cosine `>= 0.90` contradiction detection, and RRF (`k = 60`) hybrid recall.

use aa_protocol::config::ModesConfig;
use aa_protocol::enums::{DomainCode, HarnessKind, LessonKindCode, RecordStatus, ScopeCode};
use aa_protocol::sanitize::PiiSanitizer;
use metrics::{counter, histogram};
use pgvector::Vector;
use sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement};
use sha2::{Digest, Sha256};
use std::time::Instant;
use uuid::Uuid;

use crate::error::{DbError, DbResult};
use crate::kanban::fetch_tasks_with_tx;
use crate::models::{
    ArchRuleRecord, CreateEntityInput, CreateFactInput, CreateRelationshipInput,
    CreateTeamLessonInput, EMBEDDING_DIM, EntityRecord, FactRecord, GraphEdgeHit, HandoffRecord,
    HybridRecallQuery, HybridRecallResult, MemoryKind, PreferenceRecord, RecalledMemory,
    RelationshipRecord, TeamLessonRecord, UpsertMemoryOutcome, UpsertPreferenceInput,
};
use crate::scope::ScopedDb;

const RRF_K: f64 = 60.0;
const CONTRADICTION_COSINE_THRESHOLD: f64 = 0.90;

/// Validates optional 768-dimensional embedding vectors before querying PostgreSQL.
pub(crate) fn validate_embedding(embedding: Option<&Vec<f32>>) -> DbResult<Option<Vector>> {
    let Some(vec) = embedding else {
        return Ok(None);
    };
    if vec.len() != EMBEDDING_DIM {
        return Err(DbError::InvalidInput(format!(
            "expected {EMBEDDING_DIM}-dimensional embedding vector, got {}",
            vec.len()
        )));
    }
    if vec.iter().any(|v| !v.is_finite()) {
        return Err(DbError::InvalidInput(
            "embedding vector contains non-finite float values".to_string(),
        ));
    }
    Ok(Some(Vector::from(vec.clone())))
}

/// Computes a stable SHA-256 hex digest over normalized title and content.
pub(crate) fn compute_content_hash(title: &str, content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(title.trim().as_bytes());
    hasher.update(b"\n---\n");
    hasher.update(content.trim().as_bytes());
    hex::encode(hasher.finalize())
}

fn should_sanitize_scope(scope: ScopeCode) -> bool {
    !matches!(scope, ScopeCode::User | ScopeCode::Session)
}

pub(crate) fn sanitize_fields(
    scope: ScopeCode,
    title: &str,
    content: &str,
    metadata: Option<serde_json::Value>,
) -> (String, String, serde_json::Value, bool) {
    let mut meta = metadata.unwrap_or_else(|| serde_json::json!({}));
    if should_sanitize_scope(scope) {
        let sanitizer = PiiSanitizer::new();
        let clean_title = sanitizer.sanitize_text(title.trim()).into_owned();
        let clean_content = sanitizer.sanitize_text(content.trim()).into_owned();
        sanitizer.sanitize_json_value(&mut meta);
        (clean_title, clean_content, meta, true)
    } else {
        (
            title.trim().to_string(),
            content.trim().to_string(),
            meta,
            false,
        )
    }
}

pub(crate) fn allowed_memory_domains(modes: &ModesConfig) -> Vec<i16> {
    let mut out = Vec::new();
    if modes.ea || modes.tpm || modes.dev {
        out.push(DomainCode::General.as_i16());
    }
    if modes.ea {
        out.push(DomainCode::Ea.as_i16());
    }
    if modes.tpm {
        out.extend([
            DomainCode::Tpm.as_i16(),
            DomainCode::Architecture.as_i16(),
            DomainCode::Security.as_i16(),
            DomainCode::Documentation.as_i16(),
            DomainCode::Testing.as_i16(),
            DomainCode::Operations.as_i16(),
        ]);
    }
    if modes.dev {
        out.push(DomainCode::Dev.as_i16());
        if !modes.tpm {
            out.push(DomainCode::Architecture.as_i16());
        }
    }
    out
}

pub(crate) fn allowed_task_domains(modes: &ModesConfig) -> Vec<i16> {
    let mut out = Vec::new();
    if modes.ea && modes.tpm {
        return DomainCode::ALL.iter().map(|d| d.as_i16()).collect();
    }
    if modes.ea {
        out.push(DomainCode::General.as_i16());
        out.push(DomainCode::Ea.as_i16());
    }
    if modes.tpm {
        if !modes.ea {
            out.push(DomainCode::General.as_i16());
        }
        out.extend([
            DomainCode::Tpm.as_i16(),
            DomainCode::Architecture.as_i16(),
            DomainCode::Security.as_i16(),
            DomainCode::Documentation.as_i16(),
            DomainCode::Testing.as_i16(),
            DomainCode::Operations.as_i16(),
        ]);
    }
    out
}

impl ScopedDb {
    /// Inserts or deduplicates a preference memory and deprecates any active
    /// preference in the same `(scope_code, key)` whose embedding cosine similarity
    /// is `>= 0.90` with differing text.
    #[tracing::instrument(name = "aa_db.upsert_preference", skip(self, input))]
    pub async fn upsert_preference(
        &self,
        input: UpsertPreferenceInput,
    ) -> DbResult<UpsertMemoryOutcome<PreferenceRecord>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_memory::upsert_preference(self, input).await;
        }
        let key = input.key.trim().to_string();
        if key.is_empty() {
            return Err(DbError::InvalidInput(
                "preference key cannot be empty".to_string(),
            ));
        }
        if input.title.trim().is_empty() || input.content.trim().is_empty() {
            return Err(DbError::InvalidInput(
                "preference title and content cannot be empty".to_string(),
            ));
        }

        let scope_code = input.scope_code.unwrap_or(ScopeCode::User);
        let domain_code = input.domain_code.unwrap_or(DomainCode::General);
        let workspace_path = if scope_code == ScopeCode::User && domain_code == DomainCode::Ea {
            String::new()
        } else {
            input.workspace_path.unwrap_or_default().trim().to_string()
        };
        let embedding = validate_embedding(input.embedding.as_ref())?;
        let (title, content, metadata, sanitized) =
            sanitize_fields(scope_code, &input.title, &input.content, input.metadata);
        let content_hash = compute_content_hash(&title, &content);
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
                                "Team-scoped preference requires a team membership or team_public_id"
                                    .to_string(),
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
                let owner_id = matches!(scope_code, ScopeCode::User | ScopeCode::Session)
                    .then_some(user_id);

                // Deduplicate identical active preference on (scope_code, key, content_hash).
                if let Some(existing_row) = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT p.id, p.public_id, t.public_id AS team_public_id,
                                u.public_id AS owner_user_public_id, p.workspace_path, p.scope_code, p.domain_code,
                                p.status_code, p.key, p.title, p.content, p.recall_count,
                                p.session_count, s.public_id AS superseded_by_public_id,
                                p.content_hash, p.metadata, p.created_at, p.updated_at
                         FROM preferences p
                         LEFT JOIN teams t ON t.id = p.team_id
                         LEFT JOIN users u ON u.id = p.owner_user_id
                         LEFT JOIN preferences s ON s.id = p.superseded_by_id
                         WHERE p.scope_code = $1
                           AND p.workspace_path = $2
                           AND p.key = $3
                           AND p.content_hash = $4
                           AND p.status_code = $5
                         ORDER BY p.id DESC
                         LIMIT 1",
                        [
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
                    let record = row_to_preference(&existing_row, tenant_public_id, sanitized)?;
                    return Ok(UpsertMemoryOutcome {
                        record,
                        deduplicated: true,
                        superseded_public_ids: Vec::new(),
                    });
                }

                let inserted = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO preferences (
                            tenant_id, team_id, owner_user_id, workspace_path, scope_code, domain_code,
                            status_code, key, title, content, embedding, content_hash, metadata
                        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                        RETURNING id, public_id, workspace_path, scope_code, domain_code, status_code, key,
                                  title, content, recall_count, session_count, content_hash,
                                  metadata, created_at, updated_at",
                        [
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
                            embedding.clone().into(),
                            content_hash.clone().into(),
                            metadata.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to insert preference".to_string()))?;

                let new_id: i64 = inserted.try_get("", "id")?;
                let new_public_id: Uuid = inserted.try_get("", "public_id")?;

                let mut superseded_public_ids = Vec::new();
                if let Some(ref vec) = embedding {
                    let deprecated_rows = tx
                        .query_all_raw(Statement::from_sql_and_values(
                            DbBackend::Postgres,
                            "UPDATE preferences
                             SET status_code = $1,
                                 superseded_by_id = $2,
                                 updated_at = NOW()
                             WHERE id <> $2
                               AND scope_code = $3
                               AND workspace_path = $9
                               AND key = $4
                               AND status_code = $5
                               AND content_hash <> $6
                               AND embedding IS NOT NULL
                               AND (1.0 - (embedding::halfvec(768) <=> $7::halfvec(768))) >= $8
                             RETURNING public_id",
                            [
                                RecordStatus::Deprecated.as_i16().into(),
                                new_id.into(),
                                scope_code.as_i16().into(),
                                key.into(),
                                RecordStatus::Active.as_i16().into(),
                                content_hash.into(),
                                vec.clone().into(),
                                CONTRADICTION_COSINE_THRESHOLD.into(),
                                workspace_path.clone().into(),
                            ],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?;
                    for row in deprecated_rows {
                        superseded_public_ids.push(row.try_get("", "public_id")?);
                    }
                }

                let resolved_team_pub = if team_id.is_some() {
                    team_public_id
                } else {
                    None
                };

                let record = PreferenceRecord {
                    public_id: new_public_id,
                    tenant_public_id,
                    team_public_id: resolved_team_pub,
                    owner_user_public_id: owner_id.map(|_| user_public_id),
                    workspace_path,
                    scope_code,
                    domain_code,
                    status_code: RecordStatus::Active,
                    key: inserted.try_get("", "key")?,
                    title: inserted.try_get("", "title")?,
                    content: inserted.try_get("", "content")?,
                    recall_count: inserted.try_get("", "recall_count")?,
                    session_count: inserted.try_get("", "session_count")?,
                    superseded_by_public_id: None,
                    content_hash: inserted.try_get("", "content_hash")?,
                    metadata: inserted.try_get("", "metadata")?,
                    sanitized,
                    created_at: inserted.try_get("", "created_at")?,
                    updated_at: inserted.try_get("", "updated_at")?,
                };

                counter!("aa_db_memory_writes_total", "kind" => "preference").increment(1);
                Ok(UpsertMemoryOutcome {
                    record,
                    deduplicated: false,
                    superseded_public_ids,
                })
            })
        })
        .await
    }

    /// Inserts or deduplicates a fact memory and marks prior active facts on the
    /// same `(scope_code, key/topic)` with cosine `>= 0.90` as `Deprecated`.
    #[tracing::instrument(name = "aa_db.create_fact", skip(self, input))]
    pub async fn create_fact(
        &self,
        input: CreateFactInput,
    ) -> DbResult<UpsertMemoryOutcome<FactRecord>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_memory::create_fact(self, input).await;
        }
        if input.title.trim().is_empty() || input.content.trim().is_empty() {
            return Err(DbError::InvalidInput(
                "fact title and content cannot be empty".to_string(),
            ));
        }

        let scope_code = input.scope_code.unwrap_or(ScopeCode::Workspace);
        let domain_code = input.domain_code.unwrap_or(DomainCode::General);
        let workspace_path = if scope_code == ScopeCode::User && domain_code == DomainCode::Ea {
            String::new()
        } else {
            input.workspace_path.unwrap_or_default().trim().to_string()
        };
        let harness = input.source_harness.unwrap_or(HarnessKind::GenericMcp);
        let embedding = validate_embedding(input.embedding.as_ref())?;
        let (title, content, metadata, sanitized) =
            sanitize_fields(scope_code, &input.title, &input.content, input.metadata);
        let topic_key = input
            .key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&title)
            .to_string();
        let content_hash = compute_content_hash(&title, &content);
        let tags = input.tags;
        let file_refs = input.file_refs;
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
                                "Team-scoped fact requires a team membership or team_public_id"
                                    .to_string(),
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

                if let Some(existing_row) = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT f.id, f.public_id, t.public_id AS team_public_id,
                                u.public_id AS owner_user_public_id, f.workspace_path, f.scope_code, f.domain_code,
                                f.status_code, f.source_harness, f.key, f.title, f.content,
                                f.tags, f.file_refs, f.recall_count, f.session_count,
                                s.public_id AS superseded_by_public_id,
                                f.content_hash, f.metadata, f.created_at, f.updated_at
                         FROM facts f
                         LEFT JOIN teams t ON t.id = f.team_id
                         LEFT JOIN users u ON u.id = f.owner_user_id
                         LEFT JOIN facts s ON s.id = f.superseded_by_id
                         WHERE f.scope_code = $1
                           AND f.workspace_path = $2
                           AND f.content_hash = $3
                           AND f.status_code = $4
                         ORDER BY f.id DESC
                         LIMIT 1",
                        [
                            scope_code.as_i16().into(),
                            workspace_path.clone().into(),
                            content_hash.clone().into(),
                            RecordStatus::Active.as_i16().into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                {
                    let record = row_to_fact(&existing_row, tenant_public_id)?;
                    return Ok(UpsertMemoryOutcome {
                        record,
                        deduplicated: true,
                        superseded_public_ids: Vec::new(),
                    });
                }

                let inserted = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO facts (
                            tenant_id, team_id, owner_user_id, workspace_path, scope_code, domain_code,
                            status_code, source_harness, key, title, content, tags,
                            file_refs, embedding, content_hash, metadata
                        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
                        RETURNING id, public_id, created_at, updated_at",
                        [
                            tenant_id.into(),
                            team_id.into(),
                            owner_id.into(),
                            workspace_path.clone().into(),
                            scope_code.as_i16().into(),
                            domain_code.as_i16().into(),
                            RecordStatus::Active.as_i16().into(),
                            harness.as_i16().into(),
                            topic_key.clone().into(),
                            title.clone().into(),
                            content.clone().into(),
                            tags.clone().into(),
                            file_refs.clone().into(),
                            embedding.clone().into(),
                            content_hash.clone().into(),
                            metadata.clone().into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to insert fact".to_string()))?;

                let new_id: i64 = inserted.try_get("", "id")?;
                let new_public_id: Uuid = inserted.try_get("", "public_id")?;

                let mut superseded_public_ids = Vec::new();
                if let Some(ref vec) = embedding {
                    let deprecated_rows = tx
                        .query_all_raw(Statement::from_sql_and_values(
                            DbBackend::Postgres,
                            "UPDATE facts
                             SET status_code = $1,
                                 superseded_by_id = $2,
                                 updated_at = NOW()
                             WHERE id <> $2
                               AND scope_code = $3
                               AND workspace_path = $9
                               AND (key = $4 OR title = $4)
                               AND status_code = $5
                               AND content_hash <> $6
                               AND embedding IS NOT NULL
                               AND (1.0 - (embedding::halfvec(768) <=> $7::halfvec(768))) >= $8
                             RETURNING public_id",
                            [
                                RecordStatus::Deprecated.as_i16().into(),
                                new_id.into(),
                                scope_code.as_i16().into(),
                                topic_key.clone().into(),
                                RecordStatus::Active.as_i16().into(),
                                content_hash.clone().into(),
                                vec.clone().into(),
                                CONTRADICTION_COSINE_THRESHOLD.into(),
                                workspace_path.clone().into(),
                            ],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?;
                    for row in deprecated_rows {
                        superseded_public_ids.push(row.try_get("", "public_id")?);
                    }
                }

                let _ = sanitized;
                let record = FactRecord {
                    public_id: new_public_id,
                    tenant_public_id,
                    team_public_id: if team_id.is_some() {
                        team_public_id
                    } else {
                        None
                    },
                    owner_user_public_id: owner_id.map(|_| user_public_id),
                    workspace_path,
                    scope_code,
                    domain_code,
                    status_code: RecordStatus::Active,
                    source_harness: harness,
                    key: topic_key,
                    title,
                    content,
                    tags,
                    file_refs,
                    recall_count: 0,
                    session_count: 0,
                    superseded_by_public_id: None,
                    content_hash,
                    metadata,
                    created_at: inserted.try_get("", "created_at")?,
                    updated_at: inserted.try_get("", "updated_at")?,
                };

                counter!("aa_db_memory_writes_total", "kind" => "fact").increment(1);
                Ok(UpsertMemoryOutcome {
                    record,
                    deduplicated: false,
                    superseded_public_ids,
                })
            })
        })
        .await
    }

    /// Inserts or deduplicates a team engineering lesson with cosine `>= 0.90`
    /// contradiction detection over `(scope_code, title)`.
    #[tracing::instrument(name = "aa_db.create_team_lesson", skip(self, input))]
    pub async fn create_team_lesson(
        &self,
        input: CreateTeamLessonInput,
    ) -> DbResult<UpsertMemoryOutcome<TeamLessonRecord>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_memory::create_team_lesson(self, input).await;
        }
        if input.title.trim().is_empty() || input.content.trim().is_empty() {
            return Err(DbError::InvalidInput(
                "team lesson title and content cannot be empty".to_string(),
            ));
        }

        let scope_code = input.scope_code.unwrap_or(ScopeCode::Team);
        let domain_code = input.domain_code.unwrap_or(DomainCode::Tpm);
        let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
        let lesson_kind = input.lesson_kind.unwrap_or(LessonKindCode::Convention);
        let embedding = validate_embedding(input.embedding.as_ref())?;
        let (title, content, _, _) =
            sanitize_fields(scope_code, &input.title, &input.content, None);
        let content_hash = compute_content_hash(&title, &content);
        let tags = input.tags;
        let file_refs = input.file_refs;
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
                                "Team lesson requires a team membership or team_public_id"
                                    .to_string(),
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

                if let Some(existing_row) = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT l.id, l.public_id, t.public_id AS team_public_id,
                                u.public_id AS owner_user_public_id, l.workspace_path, l.scope_code, l.domain_code,
                                l.lesson_kind, l.title, l.content, l.tags, l.file_refs,
                                l.recall_count, l.session_count,
                                s.public_id AS superseded_by_public_id,
                                l.status_code, l.created_at, l.updated_at
                         FROM team_lessons l
                         LEFT JOIN teams t ON t.id = l.team_id
                         LEFT JOIN users u ON u.id = l.owner_user_id
                         LEFT JOIN team_lessons s ON s.id = l.superseded_by_id
                         WHERE l.scope_code = $1
                           AND l.workspace_path = $2
                           AND l.content_hash = $3
                           AND l.status_code = $4
                         ORDER BY l.id DESC
                         LIMIT 1",
                        [
                            scope_code.as_i16().into(),
                            workspace_path.clone().into(),
                            content_hash.clone().into(),
                            RecordStatus::Active.as_i16().into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                {
                    let record = row_to_team_lesson(&existing_row, tenant_public_id)?;
                    return Ok(UpsertMemoryOutcome {
                        record,
                        deduplicated: true,
                        superseded_public_ids: Vec::new(),
                    });
                }

                let inserted = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO team_lessons (
                            tenant_id, team_id, owner_user_id, workspace_path, scope_code, domain_code,
                            lesson_kind, title, content, tags, file_refs, embedding,
                            content_hash, status_code
                        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
                        RETURNING id, public_id, created_at, updated_at",
                        [
                            tenant_id.into(),
                            team_id.into(),
                            owner_id.into(),
                            workspace_path.clone().into(),
                            scope_code.as_i16().into(),
                            domain_code.as_i16().into(),
                            lesson_kind.as_i16().into(),
                            title.clone().into(),
                            content.clone().into(),
                            tags.clone().into(),
                            file_refs.clone().into(),
                            embedding.clone().into(),
                            content_hash.clone().into(),
                            RecordStatus::Active.as_i16().into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to insert team lesson".to_string()))?;

                let new_id: i64 = inserted.try_get("", "id")?;
                let new_public_id: Uuid = inserted.try_get("", "public_id")?;

                let mut superseded_public_ids = Vec::new();
                if let Some(ref vec) = embedding {
                    let deprecated_rows = tx
                        .query_all_raw(Statement::from_sql_and_values(
                            DbBackend::Postgres,
                            "UPDATE team_lessons
                             SET status_code = $1,
                                 superseded_by_id = $2,
                                 updated_at = NOW()
                             WHERE id <> $2
                               AND scope_code = $3
                               AND workspace_path = $9
                               AND title = $4
                               AND status_code = $5
                               AND content_hash <> $6
                               AND embedding IS NOT NULL
                               AND (1.0 - (embedding::halfvec(768) <=> $7::halfvec(768))) >= $8
                             RETURNING public_id",
                            [
                                RecordStatus::Deprecated.as_i16().into(),
                                new_id.into(),
                                scope_code.as_i16().into(),
                                title.clone().into(),
                                RecordStatus::Active.as_i16().into(),
                                content_hash.into(),
                                vec.clone().into(),
                                CONTRADICTION_COSINE_THRESHOLD.into(),
                                workspace_path.clone().into(),
                            ],
                        ))
                        .await
                        .map_err(DbError::from_db_err)?;
                    for row in deprecated_rows {
                        superseded_public_ids.push(row.try_get("", "public_id")?);
                    }
                }

                let record = TeamLessonRecord {
                    public_id: new_public_id,
                    tenant_public_id,
                    team_public_id: if team_id.is_some() {
                        team_public_id
                    } else {
                        None
                    },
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
                    created_at: inserted.try_get("", "created_at")?,
                    updated_at: inserted.try_get("", "updated_at")?,
                };

                counter!("aa_db_memory_writes_total", "kind" => "team_lesson").increment(1);
                Ok(UpsertMemoryOutcome {
                    record,
                    deduplicated: false,
                    superseded_public_ids,
                })
            })
        })
        .await
    }

    /// Creates a knowledge-graph entity node within the active tenant and scope.
    #[tracing::instrument(name = "aa_db.create_entity", skip(self, input))]
    pub async fn create_entity(&self, input: CreateEntityInput) -> DbResult<EntityRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_memory::create_entity(self, input).await;
        }
        if input.kind.trim().is_empty() || input.name.trim().is_empty() {
            return Err(DbError::InvalidInput(
                "entity kind and name cannot be empty".to_string(),
            ));
        }
        let scope_code = input.scope_code.unwrap_or(ScopeCode::Workspace);
        let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
        let embedding = validate_embedding(input.embedding.as_ref())?;
        let (name, summary, _, _) = sanitize_fields(scope_code, &input.name, &input.summary, None);
        let kind = input.kind.trim().to_string();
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
                                "Team-scoped entity requires team membership".to_string(),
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
                let owner_id = matches!(scope_code, ScopeCode::User | ScopeCode::Session)
                    .then_some(user_id);

                let existing = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT public_id, created_at, updated_at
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
                    .map_err(DbError::from_db_err)?;

                let row = if let Some(found) = existing {
                    let existing_pid: Uuid = found.try_get("", "public_id")?;
                    tx.query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE entities
                         SET summary = CASE WHEN $2 <> '' THEN $2 ELSE summary END,
                             embedding = COALESCE($3, embedding),
                             updated_at = NOW()
                         WHERE public_id = $1
                         RETURNING public_id, created_at, updated_at",
                        [existing_pid.into(), summary.clone().into(), embedding.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to update entity".to_string()))?
                } else {
                    tx.query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO entities (
                            tenant_id, team_id, owner_user_id, workspace_path, scope_code, kind, name, summary, embedding
                        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                        RETURNING public_id, created_at, updated_at",
                        [
                            tenant_id.into(),
                            team_id.into(),
                            owner_id.into(),
                            workspace_path.clone().into(),
                            scope_code.as_i16().into(),
                            kind.clone().into(),
                            name.clone().into(),
                            summary.clone().into(),
                            embedding.into(),
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to insert entity".to_string()))?
                };

                Ok(EntityRecord {
                    public_id: row.try_get("", "public_id")?,
                    tenant_public_id,
                    team_public_id: if team_id.is_some() { team_public_id } else { None },
                    owner_user_public_id: owner_id.map(|_| user_public_id),
                    workspace_path,
                    scope_code,
                    kind,
                    name,
                    summary,
                    created_at: row.try_get("", "created_at")?,
                    updated_at: row.try_get("", "updated_at")?,
                })
            })
        })
        .await
    }

    /// Creates a directed relationship edge between two scoped entity UUIDs.
    #[tracing::instrument(name = "aa_db.create_relationship", skip(self, input))]
    pub async fn create_relationship(
        &self,
        input: CreateRelationshipInput,
    ) -> DbResult<RelationshipRecord> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_memory::create_relationship(self, input).await;
        }
        if input.relation.trim().is_empty() {
            return Err(DbError::InvalidInput(
                "relationship predicate cannot be empty".to_string(),
            ));
        }
        let scope_code = input.scope_code.unwrap_or(ScopeCode::Workspace);
        let workspace_path = input.workspace_path.unwrap_or_default().trim().to_string();
        let weight = input.weight.unwrap_or(1.0);
        if !weight.is_finite() {
            return Err(DbError::InvalidInput(
                "relationship weight must be finite".to_string(),
            ));
        }
        let relation = input.relation.trim().to_string();
        let tenant_id = self.scope.tenant_id;
        let user_id = self.scope.user_id;
        let default_team_ids = self.scope.team_ids.clone();
        let tenant_public_id = self.scope.tenant_public_id;
        let team_public_id = input.team_public_id;
        let from_uuid = input.from_entity_public_id;
        let to_uuid = input.to_entity_public_id;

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
                                "Team-scoped relationship requires team membership".to_string(),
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

                let from_id: i64 = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT id FROM entities WHERE public_id = $1",
                        [from_uuid.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("from_entity {from_uuid}")))?
                    .try_get("", "id")?;

                let to_id: i64 = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT id FROM entities WHERE public_id = $1",
                        [to_uuid.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound(format!("to_entity {to_uuid}")))?
                    .try_get("", "id")?;

                let existing_rel = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT public_id, created_at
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
                    .map_err(DbError::from_db_err)?;

                let row = if let Some(found) = existing_rel {
                    found
                } else {
                    tx.query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "INSERT INTO relationships (
                            tenant_id, team_id, owner_user_id, workspace_path, scope_code,
                            from_entity_id, to_entity_id, relation, weight, status_code
                        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                        RETURNING public_id, created_at",
                        [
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
                        ],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?
                    .ok_or_else(|| DbError::NotFound("failed to insert relationship".to_string()))?
                };

                Ok(RelationshipRecord {
                    public_id: row.try_get("", "public_id")?,
                    tenant_public_id,
                    workspace_path,
                    scope_code,
                    from_entity_public_id: from_uuid,
                    to_entity_public_id: to_uuid,
                    relation,
                    weight,
                    status_code: RecordStatus::Active,
                    created_at: row.try_get("", "created_at")?,
                })
            })
        })
        .await
    }

    /// Lists active knowledge-graph entities visible to the caller's tenant/scope.
    #[tracing::instrument(name = "aa_db.list_entities", skip(self))]
    pub async fn list_entities(
        &self,
        kind_filter: Option<&str>,
        limit: i64,
    ) -> DbResult<Vec<EntityRecord>> {
        self.list_entities_for_workspace(None, kind_filter, limit)
            .await
    }

    /// Lists active knowledge-graph entities, strictly scoped to `workspace_path` when `Some`.
    #[tracing::instrument(name = "aa_db.list_entities_for_workspace", skip(self))]
    pub async fn list_entities_for_workspace(
        &self,
        workspace_path: Option<&str>,
        kind_filter: Option<&str>,
        limit: i64,
    ) -> DbResult<Vec<EntityRecord>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_memory::list_entities(self, workspace_path, kind_filter, limit)
                .await;
        }
        let tenant_public_id = self.scope.tenant_public_id;
        let ws_opt = workspace_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let kind_opt = kind_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let lim = limit.clamp(1, 500);

        self.with_tx(|tx| {
            Box::pin(async move {
                let rows = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT public_id, workspace_path, scope_code, kind, name, summary, created_at, updated_at
                         FROM entities
                         WHERE ($1::text IS NULL OR lower(kind) = $1)
                           AND ($2::text IS NULL OR workspace_path = $2)
                         ORDER BY updated_at DESC, id DESC
                         LIMIT $3",
                        [kind_opt.into(), ws_opt.into(), lim.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    let scope_i16: i16 = row.try_get("", "scope_code")?;
                    out.push(EntityRecord {
                        public_id: row.try_get("", "public_id")?,
                        tenant_public_id,
                        team_public_id: None,
                        owner_user_public_id: None,
                        workspace_path: row.try_get("", "workspace_path").unwrap_or_default(),
                        scope_code: ScopeCode::try_from(scope_i16)?,
                        kind: row.try_get("", "kind")?,
                        name: row.try_get("", "name")?,
                        summary: row.try_get("", "summary")?,
                        created_at: row.try_get("", "created_at")?,
                        updated_at: row.try_get("", "updated_at")?,
                    });
                }
                Ok(out)
            })
        })
        .await
    }

    /// Lists active directed relationship edges with resolved endpoint entity metadata.
    #[tracing::instrument(name = "aa_db.list_graph_edges", skip(self))]
    pub async fn list_graph_edges(&self, limit: i64) -> DbResult<Vec<GraphEdgeHit>> {
        self.list_graph_edges_for_workspace(None, limit).await
    }

    /// Lists active directed relationship edges, strictly scoped to `workspace_path` when `Some`.
    #[tracing::instrument(name = "aa_db.list_graph_edges_for_workspace", skip(self))]
    pub async fn list_graph_edges_for_workspace(
        &self,
        workspace_path: Option<&str>,
        limit: i64,
    ) -> DbResult<Vec<GraphEdgeHit>> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_memory::list_graph_edges(self, workspace_path, limit).await;
        }
        let ws_opt = workspace_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let lim = limit.clamp(1, 500);
        let active = RecordStatus::Active.as_i16();

        self.with_tx(|tx| {
            Box::pin(async move {
                let rows = tx
                    .query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "SELECT
                            fe.public_id AS from_public_id,
                            fe.kind AS from_kind,
                            fe.name AS from_name,
                            te.public_id AS to_public_id,
                            te.kind AS to_kind,
                            te.name AS to_name,
                            r.relation,
                            r.weight
                         FROM relationships r
                         JOIN entities fe ON fe.id = r.from_entity_id
                         JOIN entities te ON te.id = r.to_entity_id
                         WHERE r.status_code = $1
                           AND ($2::text IS NULL OR (r.workspace_path = $2 AND fe.workspace_path = $2 AND te.workspace_path = $2))
                         ORDER BY r.created_at DESC, r.id DESC
                         LIMIT $3",
                        [active.into(), ws_opt.into(), lim.into()],
                    ))
                    .await
                    .map_err(DbError::from_db_err)?;

                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    out.push(GraphEdgeHit {
                        from_entity_public_id: row.try_get("", "from_public_id")?,
                        from_kind: row.try_get("", "from_kind")?,
                        from_name: row.try_get("", "from_name")?,
                        to_entity_public_id: row.try_get("", "to_public_id")?,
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

    /// Executes Reciprocal Rank Fusion (`k = 60`) over `pgvector` HNSW cosine
    /// distance and PostgreSQL `ts_rank_cd` FTS across `preferences`, `facts`,
    /// `team_lessons`, and `arch_rules`, plus 1-2 hop graph traversal, pending
    /// handoffs, and open tasks while respecting `modes.ea`, `modes.tpm`, and `modes.dev`.
    #[tracing::instrument(name = "aa_db.hybrid_recall", skip(self, query))]
    pub async fn hybrid_recall(&self, query: &HybridRecallQuery) -> DbResult<HybridRecallResult> {
        if self.pool().get_database_backend() == DbBackend::Sqlite {
            return crate::sqlite_memory::hybrid_recall(self, query).await;
        }
        let start = Instant::now();
        let query_vec = validate_embedding(query.query_embedding.as_ref())?;
        if !query.modes.ea && !query.modes.tpm && !query.modes.dev {
            return Ok(HybridRecallResult::default());
        }

        let allowed_mem_domains = allowed_memory_domains(&query.modes);
        let allowed_tsk_domains = allowed_task_domains(&query.modes);
        let limit = i64::try_from(query.limit.clamp(1, 100)).unwrap_or(20);
        let max_hops = i32::from(query.max_graph_hops.clamp(1, 2));
        let query_text = query.query_text.trim().to_string();
        let scope_filter = query.scope_filter.map(ScopeCode::as_i16);
        let domain_filter = query.domain_filter.map(DomainCode::as_i16);
        let include_rules = query.modes.tpm;
        let include_handoffs = query.modes.ea;
        let include_graph = query.modes.dev;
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

        let tenant_id = self.scope.tenant_id;
        let user_id = self.scope.user_id;
        let team_ids = self.scope.team_ids.clone();
        let tenant_public_id = self.scope.tenant_public_id;

        let result = self
            .with_tx(|tx| {
                Box::pin(async move {
                    let memories = run_rrf_memory_query(
                        tx,
                        tenant_public_id,
                        &query_text,
                        query_vec.as_ref(),
                        workspace_path.as_deref(),
                        &allowed_mem_domains,
                        scope_filter,
                        domain_filter,
                        include_rules,
                        limit,
                    )
                    .await?;

                    let graph_edges = if include_graph {
                        run_graph_traversal(
                            tx,
                            tenant_id,
                            user_id,
                            &team_ids,
                            workspace_path.as_deref(),
                            &query_text,
                            query_vec.as_ref(),
                            max_hops,
                            limit,
                        )
                        .await?
                    } else {
                        Vec::new()
                    };

                    let pending_handoffs = if include_handoffs {
                        fetch_pending_handoffs(
                            tx,
                            tenant_public_id,
                            workspace_path.as_deref(),
                            session_id.as_deref(),
                            pane_id.as_deref(),
                            limit,
                        )
                        .await?
                    } else {
                        Vec::new()
                    };

                    let open_tasks = fetch_open_tasks_for_domains(
                        tx,
                        tenant_public_id,
                        workspace_path.as_deref(),
                        &allowed_tsk_domains,
                        limit,
                    )
                    .await?;

                    let active_rules = if include_rules {
                        fetch_active_rules_for_recall(
                            tx,
                            tenant_public_id,
                            workspace_path.as_deref(),
                            domain_filter,
                            limit,
                        )
                        .await?
                    } else {
                        Vec::new()
                    };

                    Ok(HybridRecallResult {
                        memories,
                        graph_edges,
                        pending_handoffs,
                        open_tasks,
                        active_rules,
                    })
                })
            })
            .await?;

        histogram!("aa_db_hybrid_recall_seconds").record(start.elapsed().as_secs_f64());
        counter!("aa_db_hybrid_recall_total", "ea" => query.modes.ea.to_string(), "tpm" => query.modes.tpm.to_string()).increment(1);
        Ok(result)
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_rrf_memory_query(
    tx: &DatabaseTransaction,
    tenant_public_id: Uuid,
    query_text: &str,
    query_vec: Option<&Vector>,
    workspace_path: Option<&str>,
    allowed_domains: &[i16],
    scope_filter: Option<i16>,
    domain_filter: Option<i16>,
    include_rules: bool,
    limit: i64,
) -> DbResult<Vec<RecalledMemory>> {
    let active = RecordStatus::Active.as_i16();
    let candidate_limit = limit.saturating_mul(3);
    let has_vec = query_vec.is_some();
    let has_fts = !query_text.is_empty();
    let vec_val: Option<Vector> = query_vec.cloned();
    let ws_opt = workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let user_scope = ScopeCode::User.as_i16();
    let ea_domain = DomainCode::Ea.as_i16();
    let tenant_scope = ScopeCode::Tenant.as_i16();

    let sql = "
        WITH active_pool AS (
            SELECT
                'preference'::text AS kind,
                p.id,
                p.public_id,
                p.scope_code,
                p.domain_code,
                p.status_code,
                1::smallint AS lesson_kind,
                p.title,
                p.content,
                ARRAY[]::text[] AS tags,
                ARRAY[]::text[] AS file_refs,
                p.recall_count,
                p.tsv,
                p.embedding,
                p.created_at,
                p.updated_at
            FROM preferences p
            WHERE p.status_code = $1
              AND p.domain_code = ANY($2::smallint[])
              AND ($3::smallint IS NULL OR p.scope_code = $3)
              AND ($4::smallint IS NULL OR p.domain_code = $4)
              AND ($13::text IS NULL OR p.workspace_path = $13 OR (p.scope_code = $14 AND p.domain_code = $15))

            UNION ALL

            SELECT
                'fact'::text AS kind,
                f.id,
                f.public_id,
                f.scope_code,
                f.domain_code,
                f.status_code,
                1::smallint AS lesson_kind,
                f.title,
                f.content,
                f.tags,
                f.file_refs,
                f.recall_count,
                f.tsv,
                f.embedding,
                f.created_at,
                f.updated_at
            FROM facts f
            WHERE f.status_code = $1
              AND f.domain_code = ANY($2::smallint[])
              AND ($3::smallint IS NULL OR f.scope_code = $3)
              AND ($4::smallint IS NULL OR f.domain_code = $4)
              AND ($13::text IS NULL OR f.workspace_path = $13 OR (f.scope_code = $14 AND f.domain_code = $15))

            UNION ALL

            SELECT
                'team_lesson'::text AS kind,
                l.id,
                l.public_id,
                l.scope_code,
                l.domain_code,
                l.status_code,
                l.lesson_kind,
                l.title,
                l.content,
                l.tags,
                l.file_refs,
                l.recall_count,
                l.tsv,
                l.embedding,
                l.created_at,
                l.updated_at
            FROM team_lessons l
            WHERE l.status_code = $1
              AND l.domain_code = ANY($2::smallint[])
              AND ($3::smallint IS NULL OR l.scope_code = $3)
              AND ($4::smallint IS NULL OR l.domain_code = $4)
              AND ($13::text IS NULL OR l.workspace_path = $13)

            UNION ALL

            SELECT
                'arch_rule'::text AS kind,
                r.id,
                r.public_id,
                r.scope_code,
                r.domain_code,
                r.status_code,
                3::smallint AS lesson_kind,
                (r.code || ': ' || r.title) AS title,
                r.description AS content,
                r.tags,
                ARRAY[r.pattern_glob]::text[] AS file_refs,
                0::int AS recall_count,
                r.tsv,
                r.embedding,
                r.created_at,
                r.updated_at
            FROM arch_rules r
            WHERE $5::boolean = true
              AND r.status_code = $1
              AND r.domain_code = ANY($2::smallint[])
              AND ($3::smallint IS NULL OR r.scope_code = $3)
              AND ($4::smallint IS NULL OR r.domain_code = $4)
              AND ($13::text IS NULL OR r.workspace_id = $13 OR (r.scope_code = $16 AND r.workspace_id = ''))
        ),
        vec_hits AS (
            SELECT
                kind,
                id,
                ROW_NUMBER() OVER (ORDER BY embedding::halfvec(768) <=> $6::halfvec(768) ASC, updated_at DESC) AS rank_vec
            FROM active_pool
            WHERE $7::boolean = true
              AND embedding IS NOT NULL
            ORDER BY embedding::halfvec(768) <=> $6::halfvec(768) ASC, updated_at DESC
            LIMIT $8
        ),
        fts_query AS (
            SELECT
                plainto_tsquery('english', $9) AS pq,
                CASE
                    WHEN numnode(plainto_tsquery('english', $9)) > 0
                    THEN replace(plainto_tsquery('english', $9)::text, ' & ', ' | ')::tsquery
                    ELSE ''::tsquery
                END AS or_pq
        ),
        fts_hits AS (
            SELECT
                a.kind,
                a.id,
                ROW_NUMBER() OVER (
                    ORDER BY (
                        ts_rank_cd(a.tsv, q.pq)
                        + (0.5 * ts_rank_cd(a.tsv, q.or_pq))
                    ) DESC,
                    a.updated_at DESC
                ) AS rank_fts
            FROM active_pool a
            CROSS JOIN fts_query q
            WHERE $10::boolean = true
              AND numnode(q.pq) > 0
              AND a.tsv @@ q.or_pq
            ORDER BY (
                ts_rank_cd(a.tsv, q.pq)
                + (0.5 * ts_rank_cd(a.tsv, q.or_pq))
            ) DESC,
            a.updated_at DESC
            LIMIT $8
        ),
        fused AS (
            SELECT
                COALESCE(v.kind, f.kind) AS kind,
                COALESCE(v.id, f.id) AS id,
                (
                    COALESCE(1.0 / ($11::double precision + v.rank_vec), 0.0)
                    + COALESCE(1.0 / ($11::double precision + f.rank_fts), 0.0)
                ) AS rrf_score
            FROM vec_hits v
            FULL OUTER JOIN fts_hits f
              ON v.kind = f.kind AND v.id = f.id
        )
        SELECT
            a.kind,
            a.public_id,
            a.scope_code,
            a.domain_code,
            a.status_code,
            a.lesson_kind,
            a.title,
            a.content,
            a.tags,
            a.file_refs,
            a.recall_count,
            fused.rrf_score,
            a.created_at,
            a.updated_at
        FROM fused
        JOIN active_pool a
          ON a.kind = fused.kind AND a.id = fused.id
        ORDER BY fused.rrf_score DESC, a.updated_at DESC
        LIMIT $12
    ";

    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [
                active.into(),
                allowed_domains.to_vec().into(),
                scope_filter.into(),
                domain_filter.into(),
                include_rules.into(),
                vec_val.into(),
                has_vec.into(),
                candidate_limit.into(),
                query_text.into(),
                has_fts.into(),
                RRF_K.into(),
                limit.into(),
                ws_opt.into(),
                user_scope.into(),
                ea_domain.into(),
                tenant_scope.into(),
            ],
        ))
        .await
        .map_err(DbError::from_db_err)?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let kind_str: String = row.try_get("", "kind")?;
        let kind = match kind_str.as_str() {
            "preference" => MemoryKind::Preference,
            "fact" => MemoryKind::Fact,
            "team_lesson" => MemoryKind::TeamLesson,
            "arch_rule" => MemoryKind::ArchRule,
            other => {
                return Err(DbError::InvalidInput(format!(
                    "unexpected memory kind {other:?}"
                )));
            }
        };
        let scope_i16: i16 = row.try_get("", "scope_code")?;
        let domain_i16: i16 = row.try_get("", "domain_code")?;
        let status_i16: i16 = row.try_get("", "status_code")?;
        let lesson_i16: i16 = row.try_get("", "lesson_kind")?;
        let recall_i32: i32 = row.try_get("", "recall_count")?;

        out.push(RecalledMemory {
            public_id: row.try_get("", "public_id")?,
            kind,
            tenant_public_id,
            scope_code: ScopeCode::try_from(scope_i16)?,
            domain_code: DomainCode::try_from(domain_i16)?,
            status_code: RecordStatus::try_from(status_i16)?,
            lesson_kind: LessonKindCode::try_from(lesson_i16)?,
            title: row.try_get("", "title")?,
            content: row.try_get("", "content")?,
            tags: row.try_get("", "tags")?,
            file_refs: row.try_get("", "file_refs")?,
            recall_count: u32::try_from(recall_i32.max(0)).unwrap_or(0),
            rrf_score: row.try_get("", "rrf_score")?,
            created_at: row.try_get("", "created_at")?,
            updated_at: row.try_get("", "updated_at")?,
        });
    }

    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn run_graph_traversal(
    tx: &DatabaseTransaction,
    tenant_id: i64,
    user_id: i64,
    team_ids: &[i64],
    workspace_path: Option<&str>,
    query_text: &str,
    query_vec: Option<&Vector>,
    max_hops: i32,
    limit: i64,
) -> DbResult<Vec<GraphEdgeHit>> {
    let has_vec = query_vec.is_some();
    if query_text.is_empty() && !has_vec {
        return Ok(Vec::new());
    }
    let ws_opt = workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let sql = "
        WITH RECURSIVE seed_entities AS (
            SELECT
                e.id,
                e.public_id,
                e.kind,
                e.name,
                ARRAY[e.id] AS visited_ids,
                0 AS hop
            FROM entities e
            WHERE e.tenant_id = $1
              AND ($11::text IS NULL OR e.workspace_path = $11)
              AND (
                  (e.scope_code = 5 AND e.owner_user_id = $2)
                  OR (e.scope_code = 3 AND e.team_id = ANY($3::bigint[]))
                  OR (e.scope_code = 2)
                  OR (e.scope_code = 4 AND (e.team_id IS NULL OR e.team_id = ANY($3::bigint[])))
                  OR (e.scope_code = 6 AND (e.owner_user_id IS NULL OR e.owner_user_id = $2))
              )
              AND (
                  ($4::text <> '' AND (e.name ILIKE '%' || $4 || '%' OR e.summary ILIKE '%' || $4 || '%'))
                  OR ($5::boolean = true AND e.embedding IS NOT NULL)
              )
            ORDER BY
                CASE
                    WHEN $5::boolean = true AND e.embedding IS NOT NULL THEN (e.embedding::halfvec(768) <=> $6::halfvec(768))
                    ELSE 1.0
                END ASC,
                e.updated_at DESC
            LIMIT $7
        ),
        hop_edges AS (
            SELECT
                r.id AS rel_id,
                s.public_id AS from_public_id,
                s.kind AS from_kind,
                s.name AS from_name,
                e_next.public_id AS to_public_id,
                e_next.kind AS to_kind,
                e_next.name AS to_name,
                r.relation,
                r.weight,
                1 AS hop,
                e_next.id AS current_entity_id,
                (s.visited_ids || e_next.id) AS visited_ids
            FROM seed_entities s
            JOIN relationships r
              ON (r.from_entity_id = s.id OR r.to_entity_id = s.id)
             AND r.tenant_id = $1
             AND ($11::text IS NULL OR r.workspace_path = $11)
             AND r.status_code = $8
             AND (
                 (r.scope_code = 5 AND r.owner_user_id = $2)
                 OR (r.scope_code = 3 AND r.team_id = ANY($3::bigint[]))
                 OR (r.scope_code = 2)
                 OR (r.scope_code = 4 AND (r.team_id IS NULL OR r.team_id = ANY($3::bigint[])))
                 OR (r.scope_code = 6 AND (r.owner_user_id IS NULL OR r.owner_user_id = $2))
             )
            JOIN entities e_next
              ON e_next.id = CASE WHEN r.from_entity_id = s.id THEN r.to_entity_id ELSE r.from_entity_id END
             AND e_next.tenant_id = $1
             AND ($11::text IS NULL OR e_next.workspace_path = $11)
             AND e_next.id <> ALL(s.visited_ids)
             AND (
                 (e_next.scope_code = 5 AND e_next.owner_user_id = $2)
                 OR (e_next.scope_code = 3 AND e_next.team_id = ANY($3::bigint[]))
                 OR (e_next.scope_code = 2)
                 OR (e_next.scope_code = 4 AND (e_next.team_id IS NULL OR e_next.team_id = ANY($3::bigint[])))
                 OR (e_next.scope_code = 6 AND (e_next.owner_user_id IS NULL OR e_next.owner_user_id = $2))
             )

            UNION ALL

            SELECT
                r.id AS rel_id,
                e_prev.public_id AS from_public_id,
                e_prev.kind AS from_kind,
                e_prev.name AS from_name,
                e_next.public_id AS to_public_id,
                e_next.kind AS to_kind,
                e_next.name AS to_name,
                r.relation,
                r.weight,
                g.hop + 1 AS hop,
                e_next.id AS current_entity_id,
                (g.visited_ids || e_next.id) AS visited_ids
            FROM hop_edges g
            JOIN entities e_prev
              ON e_prev.id = g.current_entity_id
             AND e_prev.tenant_id = $1
             AND ($11::text IS NULL OR e_prev.workspace_path = $11)
            JOIN relationships r
              ON (r.from_entity_id = g.current_entity_id OR r.to_entity_id = g.current_entity_id)
             AND r.tenant_id = $1
             AND ($11::text IS NULL OR r.workspace_path = $11)
             AND r.status_code = $8
             AND (
                 (r.scope_code = 5 AND r.owner_user_id = $2)
                 OR (r.scope_code = 3 AND r.team_id = ANY($3::bigint[]))
                 OR (r.scope_code = 2)
                 OR (r.scope_code = 4 AND (r.team_id IS NULL OR r.team_id = ANY($3::bigint[])))
                 OR (r.scope_code = 6 AND (r.owner_user_id IS NULL OR r.owner_user_id = $2))
             )
            JOIN entities e_next
              ON e_next.id = CASE WHEN r.from_entity_id = g.current_entity_id THEN r.to_entity_id ELSE r.from_entity_id END
             AND e_next.tenant_id = $1
             AND ($11::text IS NULL OR e_next.workspace_path = $11)
             AND e_next.id <> ALL(g.visited_ids)
             AND (
                 (e_next.scope_code = 5 AND e_next.owner_user_id = $2)
                 OR (e_next.scope_code = 3 AND e_next.team_id = ANY($3::bigint[]))
                 OR (e_next.scope_code = 2)
                 OR (e_next.scope_code = 4 AND (e_next.team_id IS NULL OR e_next.team_id = ANY($3::bigint[])))
                 OR (e_next.scope_code = 6 AND (e_next.owner_user_id IS NULL OR e_next.owner_user_id = $2))
             )
            WHERE g.hop < $9
        )
        SELECT DISTINCT ON (rel_id)
            from_public_id,
            from_kind,
            from_name,
            to_public_id,
            to_kind,
            to_name,
            relation,
            weight,
            hop
        FROM hop_edges
        ORDER BY rel_id, hop ASC, weight DESC
        LIMIT $10
    ";

    let seed_limit: i64 = 5;
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [
                tenant_id.into(),
                user_id.into(),
                team_ids.to_vec().into(),
                query_text.into(),
                has_vec.into(),
                query_vec.cloned().into(),
                seed_limit.into(),
                RecordStatus::Active.as_i16().into(),
                max_hops.into(),
                limit.into(),
                ws_opt.into(),
            ],
        ))
        .await
        .map_err(DbError::from_db_err)?;

    let mut edges = Vec::with_capacity(rows.len());
    for row in rows {
        edges.push(GraphEdgeHit {
            from_entity_public_id: row.try_get("", "from_public_id")?,
            from_kind: row.try_get("", "from_kind")?,
            from_name: row.try_get("", "from_name")?,
            to_entity_public_id: row.try_get("", "to_public_id")?,
            to_kind: row.try_get("", "to_kind")?,
            to_name: row.try_get("", "to_name")?,
            relation: row.try_get("", "relation")?,
            weight: row.try_get("", "weight")?,
            hop: row.try_get("", "hop")?,
        });
    }
    Ok(edges)
}

async fn fetch_pending_handoffs(
    tx: &DatabaseTransaction,
    tenant_public_id: Uuid,
    workspace_path: Option<&str>,
    session_id: Option<&str>,
    pane_id: Option<&str>,
    limit: i64,
) -> DbResult<Vec<HandoffRecord>> {
    let ws = workspace_path.map(str::trim).filter(|s| !s.is_empty());
    let sid = session_id.map(str::trim).filter(|s| !s.is_empty());
    let pid = pane_id.map(str::trim).filter(|s| !s.is_empty());
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT h.public_id, tm.public_id AS team_public_id, u.public_id AS owner_user_public_id,
                    h.scope_code, h.workspace_path, h.from_session_id, h.to_session_id,
                    h.from_pane_id, h.to_pane_id, h.from_harness, h.to_harness, h.status_code,
                    h.title, h.summary, h.open_files, h.next_steps, h.blocker_notes,
                    h.task_ids, h.memory_ids, h.created_at, h.expires_at
             FROM handoffs h
             LEFT JOIN teams tm ON tm.id = h.team_id
             LEFT JOIN users u ON u.id = h.owner_user_id
             WHERE h.status_code = $1
               AND (h.expires_at IS NULL OR h.expires_at > NOW())
               AND (
                   ($2::text IS NULL)
                   OR (h.to_session_id = '' AND h.to_pane_id = '' AND h.workspace_path = $2)
                   OR ($3::text IS NOT NULL AND h.to_session_id = $3)
                   OR ($4::text IS NOT NULL AND h.to_pane_id = $4)
               )
             ORDER BY h.created_at DESC
             LIMIT $5",
            [
                RecordStatus::Active.as_i16().into(),
                ws.map(ToString::to_string).into(),
                sid.map(ToString::to_string).into(),
                pid.map(ToString::to_string).into(),
                limit.into(),
            ],
        ))
        .await
        .map_err(DbError::from_db_err)?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(crate::kanban::row_to_handoff(&row, tenant_public_id)?);
    }
    Ok(out)
}

async fn fetch_open_tasks_for_domains(
    tx: &DatabaseTransaction,
    tenant_public_id: Uuid,
    workspace_path: Option<&str>,
    allowed_domains: &[i16],
    limit: i64,
) -> DbResult<Vec<crate::models::TaskRecord>> {
    let ws = workspace_path.map(str::trim).filter(|s| !s.is_empty());
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT t.public_id, b.public_id AS board_public_id, t.title, t.description,
                    t.plan, t.status_code, t.priority_code, t.domain_code, t.assigned_to,
                    t.branch, t.touched_paths, t.gh_item_id, t.gh_issue_number,
                    t.created_at, t.updated_at
             FROM tasks t
             JOIN boards b ON b.id = t.board_id
             WHERE t.status_code IN (1, 2, 3, 4, 5)
               AND t.domain_code = ANY($1::smallint[])
               AND ($2::text IS NULL OR b.workspace_path = $2)
             ORDER BY t.priority_code DESC, t.updated_at DESC
             LIMIT $3",
            [
                allowed_domains.to_vec().into(),
                ws.map(ToString::to_string).into(),
                limit.into(),
            ],
        ))
        .await
        .map_err(DbError::from_db_err)?;

    fetch_tasks_with_tx(rows, tenant_public_id)
}

async fn fetch_active_rules_for_recall(
    tx: &DatabaseTransaction,
    tenant_public_id: Uuid,
    workspace_id: Option<&str>,
    domain_filter: Option<i16>,
    limit: i64,
) -> DbResult<Vec<ArchRuleRecord>> {
    let ws = workspace_id.map(str::trim).filter(|s| !s.is_empty());
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT r.public_id, tm.public_id AS team_public_id, u.public_id AS owner_user_public_id,
                    r.workspace_id, r.scope_code, r.domain_code, r.severity_code, r.status_code,
                    r.code, r.title, r.description, r.pattern_glob, r.match_expression,
                    r.blocking, r.tags, r.created_at, r.updated_at
             FROM arch_rules r
             LEFT JOIN teams tm ON tm.id = r.team_id
             LEFT JOIN users u ON u.id = r.owner_user_id
             WHERE r.status_code = $1
               AND ($2::text IS NULL OR r.workspace_id = $2 OR (r.scope_code = $5 AND r.workspace_id = ''))
               AND ($3::smallint IS NULL OR r.domain_code = $3)
             ORDER BY r.severity_code DESC, r.updated_at DESC
             LIMIT $4",
            [
                RecordStatus::Active.as_i16().into(),
                ws.map(ToString::to_string).into(),
                domain_filter.into(),
                limit.into(),
                ScopeCode::Tenant.as_i16().into(),
            ],
        ))
        .await
        .map_err(DbError::from_db_err)?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(crate::kanban::row_to_arch_rule(&row, tenant_public_id)?);
    }
    Ok(out)
}

fn row_to_preference(
    row: &sea_orm::QueryResult,
    tenant_public_id: Uuid,
    sanitized: bool,
) -> DbResult<PreferenceRecord> {
    let scope_i16: i16 = row.try_get("", "scope_code")?;
    let domain_i16: i16 = row.try_get("", "domain_code")?;
    let status_i16: i16 = row.try_get("", "status_code")?;
    Ok(PreferenceRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        team_public_id: row.try_get("", "team_public_id")?,
        owner_user_public_id: row.try_get("", "owner_user_public_id")?,
        workspace_path: row.try_get("", "workspace_path").unwrap_or_default(),
        scope_code: ScopeCode::try_from(scope_i16)?,
        domain_code: DomainCode::try_from(domain_i16)?,
        status_code: RecordStatus::try_from(status_i16)?,
        key: row.try_get("", "key")?,
        title: row.try_get("", "title")?,
        content: row.try_get("", "content")?,
        recall_count: row.try_get("", "recall_count")?,
        session_count: row.try_get("", "session_count")?,
        superseded_by_public_id: row.try_get("", "superseded_by_public_id")?,
        content_hash: row.try_get("", "content_hash")?,
        metadata: row.try_get("", "metadata")?,
        sanitized,
        created_at: row.try_get("", "created_at")?,
        updated_at: row.try_get("", "updated_at")?,
    })
}

fn row_to_fact(row: &sea_orm::QueryResult, tenant_public_id: Uuid) -> DbResult<FactRecord> {
    let scope_i16: i16 = row.try_get("", "scope_code")?;
    let domain_i16: i16 = row.try_get("", "domain_code")?;
    let status_i16: i16 = row.try_get("", "status_code")?;
    let harness_i16: i16 = row.try_get("", "source_harness")?;
    Ok(FactRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        team_public_id: row.try_get("", "team_public_id")?,
        owner_user_public_id: row.try_get("", "owner_user_public_id")?,
        workspace_path: row.try_get("", "workspace_path").unwrap_or_default(),
        scope_code: ScopeCode::try_from(scope_i16)?,
        domain_code: DomainCode::try_from(domain_i16)?,
        status_code: RecordStatus::try_from(status_i16)?,
        source_harness: HarnessKind::try_from(harness_i16)?,
        key: row.try_get("", "key")?,
        title: row.try_get("", "title")?,
        content: row.try_get("", "content")?,
        tags: row.try_get("", "tags")?,
        file_refs: row.try_get("", "file_refs")?,
        recall_count: row.try_get("", "recall_count")?,
        session_count: row.try_get("", "session_count")?,
        superseded_by_public_id: row.try_get("", "superseded_by_public_id")?,
        content_hash: row.try_get("", "content_hash")?,
        metadata: row.try_get("", "metadata")?,
        created_at: row.try_get("", "created_at")?,
        updated_at: row.try_get("", "updated_at")?,
    })
}

fn row_to_team_lesson(
    row: &sea_orm::QueryResult,
    tenant_public_id: Uuid,
) -> DbResult<TeamLessonRecord> {
    let scope_i16: i16 = row.try_get("", "scope_code")?;
    let domain_i16: i16 = row.try_get("", "domain_code")?;
    let lesson_i16: i16 = row.try_get("", "lesson_kind")?;
    let status_i16: i16 = row.try_get("", "status_code")?;
    Ok(TeamLessonRecord {
        public_id: row.try_get("", "public_id")?,
        tenant_public_id,
        team_public_id: row.try_get("", "team_public_id")?,
        owner_user_public_id: row.try_get("", "owner_user_public_id")?,
        workspace_path: row.try_get("", "workspace_path").unwrap_or_default(),
        scope_code: ScopeCode::try_from(scope_i16)?,
        domain_code: DomainCode::try_from(domain_i16)?,
        lesson_kind: LessonKindCode::try_from(lesson_i16)?,
        title: row.try_get("", "title")?,
        content: row.try_get("", "content")?,
        tags: row.try_get("", "tags")?,
        file_refs: row.try_get("", "file_refs")?,
        recall_count: row.try_get("", "recall_count")?,
        session_count: row.try_get("", "session_count")?,
        superseded_by_public_id: row.try_get("", "superseded_by_public_id")?,
        status_code: RecordStatus::try_from(status_i16)?,
        created_at: row.try_get("", "created_at")?,
        updated_at: row.try_get("", "updated_at")?,
    })
}
