//! Memory graduation, `pgvector` cosine (`>= 0.84`) + token-Jaccard clustering,
//! `SKILL.md` synthesis, candidate `RuleProposal` generation, and path-safe
//! `.agents/skills/<slug>/SKILL.md` package approval.

pub mod error;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use aa_agent::{ChatMessage, LlmRequest, SidecarLlm};
use aa_db::sqlite_vec::{
    decode_embedding_blob, decode_string_array, parse_sqlite_ts, parse_sqlite_uuid,
    sqlite_now_rfc3339,
};
use aa_db::{
    ArchRuleRecord, CreateArchRuleInput, CreatePackageInput, CreateRuleProposalInput, DbError,
    MemoryKind, PackageRecord, RecalledMemory, RuleProposalRecord, ScopedDb, unix_ms,
};
use aa_guardrails::validate_rule_pattern;
use aa_protocol::enums::{
    DomainCode, LessonKindCode, PackageStatusCode, ProposalStatusCode, RecordStatus, ScopeCode,
    SeverityCode,
};
use metrics::{counter, histogram};
use sea_orm::{ConnectionTrait, DbBackend, QueryResult, Statement};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

pub use error::DistillerError;

/// Minimum `pgvector` cosine similarity required to cluster two candidate signals.
pub const COSINE_CLUSTER_THRESHOLD: f64 = 0.84;

/// Fallback token-Jaccard threshold used when one or both candidates lack embeddings.
pub const JACCARD_CLUSTER_THRESHOLD: f64 = 0.30;

/// Default minimum recall count required for a memory signal to graduate.
pub const DEFAULT_MIN_RECALL: u32 = 3;

/// Default minimum distinct session count required for a memory signal to graduate.
pub const DEFAULT_MIN_SESSIONS: u32 = 2;

/// Configuration options controlling a distillation sweep.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistillOptions {
    /// Optional workspace path scoping generated packages and proposals.
    pub workspace_path: Option<String>,
    /// Optional domain filter limiting queried memories/lessons.
    pub domain_filter: Option<DomainCode>,
    /// Optional scope filter limiting queried memories/lessons.
    pub scope_filter: Option<ScopeCode>,
    /// Lookback window in hours (`0` disables time-window filtering).
    pub lookback_hours: u32,
    /// Single-knob threshold configuring `min_recall` and `min_sessions` when not explicitly overridden.
    pub min_signal_count: u32,
    /// Optional explicit minimum `recall_count` override.
    pub min_recall: Option<u32>,
    /// Optional explicit minimum `session_count` override.
    pub min_sessions: Option<u32>,
    /// Minimum confidence `[0.0, 1.0]` required to emit a [`RuleProposalRecord`].
    pub min_confidence: f32,
    /// When `true`, synthesizes candidates without writing to PostgreSQL.
    pub dry_run: bool,
    /// Enables automatic synthesis of candidate [`RuleProposalRecord`] items.
    pub auto_propose_rules: bool,
}

impl Default for DistillOptions {
    fn default() -> Self {
        Self {
            workspace_path: None,
            domain_filter: None,
            scope_filter: None,
            lookback_hours: 24,
            min_signal_count: DEFAULT_MIN_RECALL,
            min_recall: None,
            min_sessions: None,
            min_confidence: 0.75,
            dry_run: false,
            auto_propose_rules: true,
        }
    }
}

impl DistillOptions {
    /// Resolves `(min_recall, min_sessions)` from explicit overrides or `min_signal_count`.
    pub fn resolved_thresholds(&self) -> (i32, i32) {
        let base = self.min_signal_count.max(1);
        let recall = self.min_recall.unwrap_or(base).max(1);
        let sessions = self
            .min_sessions
            .unwrap_or_else(|| base.clamp(1, DEFAULT_MIN_SESSIONS))
            .max(1);
        (
            i32::try_from(recall).unwrap_or(i32::MAX),
            i32::try_from(sessions).unwrap_or(i32::MAX),
        )
    }
}

/// Active ungraduated memory row eligible for distillation clustering.
#[derive(Debug, Clone)]
pub struct SignalCandidate {
    /// Source table (`Preference`, `Fact`, or `TeamLesson`).
    pub kind: MemoryKind,
    /// External UUID (`public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Optional team UUID.
    pub team_public_id: Option<Uuid>,
    /// Visibility scope code.
    pub scope_code: ScopeCode,
    /// Functional domain code.
    pub domain_code: DomainCode,
    /// Lesson category (`Convention` default for preferences/facts).
    pub lesson_kind: LessonKindCode,
    /// Item title.
    pub title: String,
    /// Item guidance/content.
    pub content: String,
    /// Classification tags.
    pub tags: Vec<String>,
    /// Referenced file paths.
    pub file_refs: Vec<String>,
    /// Observed recall counter.
    pub recall_count: i32,
    /// Observed distinct session counter.
    pub session_count: i32,
    /// Optional 768-dimensional embedding vector loaded from `pgvector`.
    pub embedding: Option<Vec<f32>>,
    /// Creation timestamp.
    pub created_at: OffsetDateTime,
    /// Last modification timestamp.
    pub updated_at: OffsetDateTime,
}

impl SignalCandidate {
    /// Converts this signal into a [`RecalledMemory`] for reporting in `RunDistillationResponse`.
    pub fn to_recalled_memory(&self) -> RecalledMemory {
        RecalledMemory {
            public_id: self.public_id,
            kind: self.kind,
            tenant_public_id: self.tenant_public_id,
            scope_code: self.scope_code,
            domain_code: self.domain_code,
            status_code: RecordStatus::Active,
            lesson_kind: self.lesson_kind,
            title: self.title.clone(),
            content: self.content.clone(),
            tags: self.tags.clone(),
            file_refs: self.file_refs.clone(),
            recall_count: u32::try_from(self.recall_count.max(0)).unwrap_or(0),
            rrf_score: 1.0,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// Result returned by [`run_distillation`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistillationReport {
    /// Unique identifier for this distillation run.
    pub run_id: Uuid,
    /// Number of candidate memories meeting graduation thresholds examined.
    pub examined_events: usize,
    /// Source memories included in distilled clusters.
    pub distilled_memories: Vec<RecalledMemory>,
    /// Synthesized (and persisted when `!dry_run`) skill packages.
    pub candidate_packages: Vec<PackageRecord>,
    /// Synthesized (and persisted when `!dry_run`) rule proposals.
    pub rule_proposals: Vec<RuleProposalRecord>,
    /// Completion timestamp (UTC).
    pub completed_at: OffsetDateTime,
}

/// Outcome returned by [`approve_and_write_skill`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedSkillOutcome {
    /// Updated [`PackageRecord`] with `package_status == PackageStatusCode::Published`.
    pub package: PackageRecord,
    /// Absolute path where `<workspace_root>/.agents/skills/<slug>/SKILL.md` was written.
    pub skill_path: PathBuf,
    /// UUIDs of source rows transitioned to `RecordStatus::Archived` and linked via `graduated_package_id`.
    pub archived_source_ids: Vec<Uuid>,
}

/// Outcome returned when dismissing either a candidate package or a rule proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DismissedKind {
    /// A candidate [`PackageRecord`] was marked `Revoked`.
    Package,
    /// A candidate [`RuleProposalRecord`] was marked `Rejected`.
    RuleProposal,
}

/// Strictly validates a skill package slug against path traversal, separators,
/// leading dots/dashes, null bytes, and non-ASCII characters.
pub fn validate_skill_slug(slug: &str) -> Result<String, DistillerError> {
    let trimmed = slug.trim();
    if trimmed.is_empty() || trimmed.len() > 96 {
        return Err(DistillerError::UnsafePath {
            slug: slug.to_string(),
            reason: "slug must be between 1 and 96 characters".to_string(),
        });
    }
    if trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains('\0')
        || trimmed.starts_with('.')
        || trimmed.starts_with('-')
    {
        return Err(DistillerError::UnsafePath {
            slug: slug.to_string(),
            reason: "slug contains forbidden path traversal or separator characters".to_string(),
        });
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(DistillerError::UnsafePath {
            slug: slug.to_string(),
            reason: "slug must contain only ASCII alphanumeric characters, '-' or '_'".to_string(),
        });
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Computes cosine similarity in `[-1.0, 1.0]` between two equal-length finite vectors.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> Option<f64> {
    if a.is_empty() || a.len() != b.len() {
        return None;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= f64::EPSILON {
        return None;
    }
    Some((dot / denom).clamp(-1.0, 1.0))
}

/// Computes stopword-filtered token Jaccard similarity in `[0.0, 1.0]` as fallback
/// when `pgvector` embeddings are absent on one or both signals.
pub fn token_jaccard_similarity(a_text: &str, b_text: &str) -> f64 {
    let ta = tokenize_for_jaccard(a_text);
    let tb = tokenize_for_jaccard(b_text);
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let intersection = ta.intersection(&tb).count();
    let union = ta.union(&tb).count();
    if union == 0 {
        0.0
    } else {
        (intersection as f64) / (union as f64)
    }
}

/// Runs one graduation distillation sweep across active, ungraduated
/// `preferences`, `facts`, and `team_lessons` meeting `recall_count` and
/// `session_count` thresholds, clustering similar entries and synthesizing
/// `SKILL.md` packages plus optional `RuleProposal`s.
#[tracing::instrument(name = "aa_distiller.run_distillation", skip(db, options, llm))]
pub async fn run_distillation(
    db: &ScopedDb,
    options: &DistillOptions,
    llm: Option<&dyn SidecarLlm>,
) -> Result<DistillationReport, DistillerError> {
    let start = Instant::now();
    let run_id = Uuid::new_v4();
    let (min_recall, min_sessions) = options.resolved_thresholds();

    let candidates = fetch_graduatable_signals(db, options, min_recall, min_sessions).await?;
    let examined_events = candidates.len();

    if candidates.is_empty() {
        counter!("aa_distiller_runs_total", "status" => "empty").increment(1);
        return Ok(DistillationReport {
            run_id,
            examined_events: 0,
            distilled_memories: Vec::new(),
            candidate_packages: Vec::new(),
            rule_proposals: Vec::new(),
            completed_at: OffsetDateTime::now_utc(),
        });
    }

    let clusters = cluster_signals(&candidates);
    let existing_packages = db
        .list_packages(options.workspace_path.as_deref(), None)
        .await?;
    let existing_proposals = db
        .list_rule_proposals(options.workspace_path.as_deref(), None)
        .await?;

    let mut used_slugs: HashSet<String> = existing_packages
        .iter()
        .filter(|p| {
            !matches!(
                p.package_status,
                PackageStatusCode::Revoked | PackageStatusCode::Deprecated
            )
        })
        .map(|p| p.slug.clone())
        .collect();
    let mut existing_rule_codes: HashSet<String> = existing_proposals
        .iter()
        .filter(|p| p.proposal_status != ProposalStatusCode::Rejected)
        .map(|p| p.proposed_rule_code.clone())
        .collect();

    let mut distilled_memories = Vec::new();
    let mut seen_mem_ids = HashSet::new();
    let mut candidate_packages = Vec::new();
    let mut rule_proposals = Vec::new();

    for cluster in clusters {
        for item in &cluster {
            if seen_mem_ids.insert(item.public_id) {
                distilled_memories.push(item.to_recalled_memory());
            }
        }

        let synth = synthesize_cluster(&cluster, options, llm).await;
        let slug = allocate_unique_slug(&synth.slug, &mut used_slugs);
        let instructions_markdown =
            ensure_skill_frontmatter(&slug, &synth.summary, &synth.instructions_markdown);

        let scope_code = widest_non_user_scope(&cluster);
        let domain_code = dominant_domain(&cluster);
        let team_public_id = cluster.iter().find_map(|c| c.team_public_id);
        let source_ids: Vec<String> = cluster.iter().map(|c| c.public_id.to_string()).collect();

        if options.dry_run {
            candidate_packages.push(PackageRecord {
                public_id: Uuid::new_v4(),
                tenant_public_id: db.scope().tenant_public_id,
                team_public_id,
                owner_user_public_id: None,
                workspace_path: options.workspace_path.clone().unwrap_or_default(),
                slug: slug.clone(),
                name: synth.name.clone(),
                version: "0.1.0".to_string(),
                summary: synth.summary.clone(),
                instructions_markdown,
                scope_code,
                domain_code,
                package_status: PackageStatusCode::Candidate,
                trigger_globs: synth.trigger_globs.clone(),
                source_memory_ids: source_ids.clone(),
                rule_ids: Vec::new(),
                created_at: OffsetDateTime::now_utc(),
                updated_at: OffsetDateTime::now_utc(),
            });
        } else {
            let pkg = db
                .create_package(CreatePackageInput {
                    scope_code: Some(scope_code),
                    team_public_id,
                    domain_code: Some(domain_code),
                    workspace_path: options.workspace_path.clone(),
                    slug: slug.clone(),
                    name: synth.name.clone(),
                    version: Some("0.1.0".to_string()),
                    summary: synth.summary.clone(),
                    instructions_markdown,
                    trigger_globs: synth.trigger_globs.clone(),
                    source_memory_ids: source_ids.clone(),
                    rule_ids: Vec::new(),
                })
                .await?;
            candidate_packages.push(pkg);
        }

        if options.auto_propose_rules
            && let Some(prop_spec) = synth.rule_proposal
            && prop_spec.confidence >= options.min_confidence
            && !existing_rule_codes.contains(&prop_spec.proposed_rule_code)
            && validate_rule_pattern(
                &prop_spec.proposed_rule_code,
                &prop_spec.proposed_pattern_glob,
                &prop_spec.proposed_match_expression,
            )
            .is_ok()
        {
            existing_rule_codes.insert(prop_spec.proposed_rule_code.clone());
            if options.dry_run {
                rule_proposals.push(RuleProposalRecord {
                    public_id: Uuid::new_v4(),
                    tenant_public_id: db.scope().tenant_public_id,
                    team_public_id,
                    owner_user_public_id: None,
                    scope_code,
                    workspace_path: options.workspace_path.clone().unwrap_or_default(),
                    title: prop_spec.title,
                    rationale: prop_spec.rationale,
                    proposed_rule_code: prop_spec.proposed_rule_code,
                    proposed_pattern_glob: prop_spec.proposed_pattern_glob,
                    proposed_match_expression: prop_spec.proposed_match_expression,
                    lesson_kind: prop_spec.lesson_kind,
                    severity_code: prop_spec.severity_code,
                    proposal_status: ProposalStatusCode::Pending,
                    source_memory_ids: source_ids,
                    confidence: prop_spec.confidence,
                    created_at: OffsetDateTime::now_utc(),
                });
            } else {
                let created_prop = db
                    .create_rule_proposal(CreateRuleProposalInput {
                        scope_code: Some(scope_code),
                        team_public_id,
                        workspace_path: options.workspace_path.clone(),
                        title: prop_spec.title,
                        rationale: prop_spec.rationale,
                        proposed_rule_code: prop_spec.proposed_rule_code,
                        proposed_pattern_glob: prop_spec.proposed_pattern_glob,
                        proposed_match_expression: prop_spec.proposed_match_expression,
                        lesson_kind: Some(prop_spec.lesson_kind),
                        severity_code: Some(prop_spec.severity_code),
                        source_memory_ids: source_ids,
                        confidence: prop_spec.confidence,
                    })
                    .await?;
                rule_proposals.push(created_prop);
            }
        }
    }

    histogram!("aa_distiller_run_seconds").record(start.elapsed().as_secs_f64());
    counter!("aa_distiller_runs_total", "status" => "ok").increment(1);
    counter!("aa_distiller_packages_total").increment(candidate_packages.len() as u64);
    counter!("aa_distiller_proposals_total").increment(rule_proposals.len() as u64);

    Ok(DistillationReport {
        run_id,
        examined_events,
        distilled_memories,
        candidate_packages,
        rule_proposals,
        completed_at: OffsetDateTime::now_utc(),
    })
}

/// Approves a candidate [`PackageRecord`], safely writes
/// `<workspace_root>/.agents/skills/<slug>/SKILL.md` (guarding against path
/// traversal and symlink escapes), marks `packages.package_status = Published`,
/// and transitions all linked source rows in `preferences`, `facts`, and
/// `team_lessons` to `RecordStatus::Archived` with `graduated_package_id` set.
#[tracing::instrument(name = "aa_distiller.approve_and_write_skill", skip(db))]
pub async fn approve_and_write_skill(
    db: &ScopedDb,
    workspace_root: &Path,
    package_public_id: Uuid,
) -> Result<ApprovedSkillOutcome, DistillerError> {
    if workspace_root.as_os_str().is_empty() {
        return Err(DistillerError::InvalidInput(
            "workspace_root must not be empty".to_string(),
        ));
    }

    // 1. Fetch package + internal bigint PK inside RLS-scoped transaction.
    let (pkg_internal_id, pkg) = fetch_package_with_internal_id(db, package_public_id).await?;
    let safe_slug = validate_skill_slug(&pkg.slug)?;

    // 2. Write `<workspace_root>/.agents/skills/<slug>/SKILL.md` safely.
    let skill_path = write_skill_markdown_safely(
        workspace_root,
        &safe_slug,
        &ensure_skill_frontmatter(&safe_slug, &pkg.summary, &pkg.instructions_markdown),
    )?;

    // 3. Publish package and archive + link graduated source rows atomically in one transaction.
    let source_uuids: Vec<Uuid> = pkg
        .source_memory_ids
        .iter()
        .filter_map(|raw| Uuid::parse_str(raw.trim()).ok())
        .collect();

    let tenant_db_id = db.scope().tenant_id;
    let tenant_public_id = db.scope().tenant_public_id;
    let source_ids_clone = source_uuids.clone();
    let (updated_pkg, archived_ids) = db
        .with_tx(|tx| {
            Box::pin(async move {
                let backend = tx.get_database_backend();
                let is_sqlite = backend == DbBackend::Sqlite;
                let now_str = sqlite_now_rfc3339();
                let row = if is_sqlite {
                    tx.query_one_raw(Statement::from_sql_and_values(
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
                            PackageStatusCode::Published.as_i16().into(),
                            now_str.clone().into(),
                            tenant_db_id.into(),
                            package_public_id.to_string().into(),
                        ],
                    ))
                    .await
                } else {
                    tx.query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        "UPDATE packages
                         SET package_status = $1,
                             updated_at = NOW()
                         WHERE public_id = $2
                         RETURNING public_id, workspace_path, slug, name, version, summary,
                                   instructions_markdown, scope_code, domain_code,
                                   package_status, trigger_globs, source_memory_ids, rule_ids,
                                   created_at, updated_at",
                        [
                            PackageStatusCode::Published.as_i16().into(),
                            package_public_id.into(),
                        ],
                    ))
                    .await
                }
                .map_err(DbError::from_db_err)?
                .ok_or_else(|| DbError::NotFound(format!("package {package_public_id}")))?;

                let mut archived = Vec::new();
                if !source_ids_clone.is_empty() {
                    let archived_status = RecordStatus::Archived.as_i16();
                    let active_status = RecordStatus::Active.as_i16();
                    for table in ["preferences", "facts", "team_lessons"] {
                        let rows = if is_sqlite {
                            let placeholders: Vec<String> = (0..source_ids_clone.len())
                                .map(|idx| format!("${}", idx + 6))
                                .collect();
                            let sql = format!(
                                "UPDATE {table}
                                 SET status_code = $1,
                                     graduated_package_id = $2,
                                     updated_at = $3
                                 WHERE tenant_id = $4
                                   AND status_code = $5
                                   AND public_id IN ({})
                                 RETURNING public_id",
                                placeholders.join(", ")
                            );
                            let mut params: Vec<sea_orm::Value> =
                                Vec::with_capacity(source_ids_clone.len() + 5);
                            params.push(archived_status.into());
                            params.push(pkg_internal_id.into());
                            params.push(now_str.clone().into());
                            params.push(tenant_db_id.into());
                            params.push(active_status.into());
                            for id in &source_ids_clone {
                                params.push(id.to_string().into());
                            }
                            tx.query_all_raw(Statement::from_sql_and_values(
                                DbBackend::Sqlite,
                                sql,
                                params,
                            ))
                            .await
                        } else {
                            let sql = format!(
                                "UPDATE {table}
                                 SET status_code = $1,
                                     graduated_package_id = $2,
                                     updated_at = NOW()
                                 WHERE public_id = ANY($3::uuid[])
                                   AND status_code = $4
                                 RETURNING public_id"
                            );
                            tx.query_all_raw(Statement::from_sql_and_values(
                                DbBackend::Postgres,
                                sql,
                                [
                                    archived_status.into(),
                                    pkg_internal_id.into(),
                                    source_ids_clone.clone().into(),
                                    active_status.into(),
                                ],
                            ))
                            .await
                        }
                        .map_err(DbError::from_db_err)?;
                        for r in rows {
                            archived.push(parse_db_uuid(&r, "public_id", backend)?);
                        }
                    }
                }

                let scope_i16: i16 = row.try_get("", "scope_code")?;
                let domain_i16: i16 = row.try_get("", "domain_code")?;
                let status_i16: i16 = row.try_get("", "package_status")?;
                let updated = PackageRecord {
                    public_id: parse_db_uuid(&row, "public_id", backend)?,
                    tenant_public_id,
                    team_public_id: pkg.team_public_id,
                    owner_user_public_id: pkg.owner_user_public_id,
                    workspace_path: row.try_get("", "workspace_path")?,
                    slug: row.try_get("", "slug")?,
                    name: row.try_get("", "name")?,
                    version: row.try_get("", "version")?,
                    summary: row.try_get("", "summary")?,
                    instructions_markdown: row.try_get("", "instructions_markdown")?,
                    scope_code: ScopeCode::try_from(scope_i16)?,
                    domain_code: DomainCode::try_from(domain_i16)?,
                    package_status: PackageStatusCode::try_from(status_i16)?,
                    trigger_globs: parse_db_string_vec(&row, "trigger_globs", backend)?,
                    source_memory_ids: parse_db_string_vec(&row, "source_memory_ids", backend)?,
                    rule_ids: parse_db_string_vec(&row, "rule_ids", backend)?,
                    created_at: parse_db_ts(&row, "created_at", backend)?,
                    updated_at: parse_db_ts(&row, "updated_at", backend)?,
                };
                Ok((updated, archived))
            })
        })
        .await?;

    counter!("aa_distiller_skills_published_total").increment(1);
    tracing::info!(
        package_id = %updated_pkg.public_id,
        slug = %updated_pkg.slug,
        path = %skill_path.display(),
        archived_sources = archived_ids.len(),
        "approved and wrote distilled SKILL.md package"
    );

    Ok(ApprovedSkillOutcome {
        package: updated_pkg,
        skill_path,
        archived_source_ids: archived_ids,
    })
}

/// Dismisses either a candidate [`PackageRecord`] (marking `Revoked`) or a
/// [`RuleProposalRecord`] (marking `Rejected`).
#[tracing::instrument(name = "aa_distiller.dismiss_candidate", skip(db))]
pub async fn dismiss_candidate(
    db: &ScopedDb,
    public_id: Uuid,
) -> Result<DismissedKind, DistillerError> {
    if db
        .update_package_status(public_id, PackageStatusCode::Revoked)
        .await
        .is_ok()
    {
        return Ok(DismissedKind::Package);
    }
    match db
        .update_rule_proposal_status(public_id, ProposalStatusCode::Rejected)
        .await
    {
        Ok(_) => Ok(DismissedKind::RuleProposal),
        Err(DbError::NotFound(_)) => Err(DistillerError::NotFound(format!(
            "package or rule proposal {public_id}"
        ))),
        Err(err) => Err(DistillerError::Database(err)),
    }
}

/// Promotes a [`RuleProposalRecord`] into an active [`ArchRuleRecord`] and
/// marks the proposal `ProposalStatusCode::Applied`.
#[tracing::instrument(name = "aa_distiller.promote_rule_proposal", skip(db))]
pub async fn promote_rule_proposal(
    db: &ScopedDb,
    proposal_public_id: Uuid,
) -> Result<(RuleProposalRecord, ArchRuleRecord), DistillerError> {
    let proposals = db.list_rule_proposals(None, None).await?;
    let proposal = proposals
        .into_iter()
        .find(|p| p.public_id == proposal_public_id)
        .ok_or_else(|| DistillerError::NotFound(format!("rule_proposal {proposal_public_id}")))?;

    validate_rule_pattern(
        &proposal.proposed_rule_code,
        &proposal.proposed_pattern_glob,
        &proposal.proposed_match_expression,
    )?;

    let rule = db
        .create_arch_rule(CreateArchRuleInput {
            scope_code: Some(proposal.scope_code),
            team_public_id: proposal.team_public_id,
            workspace_id: Some(proposal.workspace_path.clone()),
            domain_code: Some(DomainCode::Architecture),
            severity_code: Some(proposal.severity_code),
            code: proposal.proposed_rule_code.clone(),
            title: proposal.title.clone(),
            description: proposal.rationale.clone(),
            pattern_glob: proposal.proposed_pattern_glob.clone(),
            match_expression: proposal.proposed_match_expression.clone(),
            blocking: matches!(
                proposal.severity_code,
                SeverityCode::Error | SeverityCode::Critical
            ),
            tags: vec!["distilled".to_string()],
            ..Default::default()
        })
        .await?;

    let updated = db
        .update_rule_proposal_status(proposal_public_id, ProposalStatusCode::Applied)
        .await?;
    Ok((updated, rule))
}

/// Formats `unix_ms` helper re-exported for daemon summary DTOs.
pub fn completed_at_unix_ms(report: &DistillationReport) -> i64 {
    unix_ms(report.completed_at)
}

async fn fetch_package_with_internal_id(
    db: &ScopedDb,
    package_public_id: Uuid,
) -> Result<(i64, PackageRecord), DistillerError> {
    let tenant_db_id = db.scope().tenant_id;
    let tenant_public_id = db.scope().tenant_public_id;
    db.with_tx(|tx| {
        Box::pin(async move {
            let backend = tx.get_database_backend();
            let row = if backend == DbBackend::Sqlite {
                tx.query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT p.id, p.public_id, tm.public_id AS team_public_id,
                            u.public_id AS owner_user_public_id,
                            p.workspace_path, p.slug, p.name, p.version, p.summary,
                            p.instructions_markdown, p.scope_code, p.domain_code,
                            p.package_status, p.trigger_globs, p.source_memory_ids,
                            p.rule_ids, p.created_at, p.updated_at
                     FROM packages p
                     LEFT JOIN teams tm ON tm.id = p.team_id
                     LEFT JOIN users u ON u.id = p.owner_user_id
                     WHERE p.tenant_id = $1 AND p.public_id = $2",
                    [tenant_db_id.into(), package_public_id.to_string().into()],
                ))
                .await
            } else {
                tx.query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "SELECT p.id, p.public_id, tm.public_id AS team_public_id,
                            u.public_id AS owner_user_public_id,
                            p.workspace_path, p.slug, p.name, p.version, p.summary,
                            p.instructions_markdown, p.scope_code, p.domain_code,
                            p.package_status, p.trigger_globs, p.source_memory_ids,
                            p.rule_ids, p.created_at, p.updated_at
                     FROM packages p
                     LEFT JOIN teams tm ON tm.id = p.team_id
                     LEFT JOIN users u ON u.id = p.owner_user_id
                     WHERE p.public_id = $1",
                    [package_public_id.into()],
                ))
                .await
            }
            .map_err(DbError::from_db_err)?
            .ok_or_else(|| DbError::NotFound(format!("package {package_public_id}")))?;

            let internal_id: i64 = row.try_get("", "id")?;
            let scope_i16: i16 = row.try_get("", "scope_code")?;
            let domain_i16: i16 = row.try_get("", "domain_code")?;
            let status_i16: i16 = row.try_get("", "package_status")?;
            let rec = PackageRecord {
                public_id: parse_db_uuid(&row, "public_id", backend)?,
                tenant_public_id,
                team_public_id: parse_opt_db_uuid(&row, "team_public_id", backend)?,
                owner_user_public_id: parse_opt_db_uuid(&row, "owner_user_public_id", backend)?,
                workspace_path: row.try_get("", "workspace_path")?,
                slug: row.try_get("", "slug")?,
                name: row.try_get("", "name")?,
                version: row.try_get("", "version")?,
                summary: row.try_get("", "summary")?,
                instructions_markdown: row.try_get("", "instructions_markdown")?,
                scope_code: ScopeCode::try_from(scope_i16)?,
                domain_code: DomainCode::try_from(domain_i16)?,
                package_status: PackageStatusCode::try_from(status_i16)?,
                trigger_globs: parse_db_string_vec(&row, "trigger_globs", backend)?,
                source_memory_ids: parse_db_string_vec(&row, "source_memory_ids", backend)?,
                rule_ids: parse_db_string_vec(&row, "rule_ids", backend)?,
                created_at: parse_db_ts(&row, "created_at", backend)?,
                updated_at: parse_db_ts(&row, "updated_at", backend)?,
            };
            Ok((internal_id, rec))
        })
    })
    .await
    .map_err(DistillerError::Database)
}

async fn fetch_graduatable_signals(
    db: &ScopedDb,
    options: &DistillOptions,
    min_recall: i32,
    min_sessions: i32,
) -> Result<Vec<SignalCandidate>, DistillerError> {
    let tenant_db_id = db.scope().tenant_id;
    let tenant_public_id = db.scope().tenant_public_id;
    let domain_filter = options.domain_filter.map(DomainCode::as_i16);
    let scope_filter = options.scope_filter.map(ScopeCode::as_i16);
    let lookback_hours = i32::try_from(options.lookback_hours).unwrap_or(i32::MAX);
    let active = RecordStatus::Active.as_i16();
    let cutoff_rfc3339: Option<String> = if options.lookback_hours > 0 {
        let cutoff =
            OffsetDateTime::now_utc() - time::Duration::hours(i64::from(options.lookback_hours));
        cutoff
            .format(&time::format_description::well_known::Rfc3339)
            .ok()
    } else {
        None
    };

    let rows = db
        .with_tx(|tx| {
            Box::pin(async move {
                let backend = tx.get_database_backend();
                let is_sqlite = backend == DbBackend::Sqlite;
                let raw_rows = if is_sqlite {
                    let sql = "
                        SELECT
                            'preference' AS kind,
                            p.public_id,
                            tm.public_id AS team_public_id,
                            p.scope_code,
                            p.domain_code,
                            1 AS lesson_kind,
                            p.title,
                            p.content,
                            '[]' AS tags,
                            '[]' AS file_refs,
                            p.recall_count,
                            p.session_count,
                            p.embedding AS embedding_blob,
                            p.created_at,
                            p.updated_at
                        FROM preferences p
                        LEFT JOIN teams tm ON tm.id = p.team_id
                        WHERE p.tenant_id = $1
                          AND p.status_code = $2
                          AND p.graduated_package_id IS NULL
                          AND p.recall_count >= $3
                          AND p.session_count >= $4
                          AND ($5 IS NULL OR p.domain_code = $5)
                          AND ($6 IS NULL OR p.scope_code = $6)
                          AND ($7 IS NULL OR p.updated_at >= $7)

                        UNION ALL

                        SELECT
                            'fact' AS kind,
                            f.public_id,
                            tm.public_id AS team_public_id,
                            f.scope_code,
                            f.domain_code,
                            1 AS lesson_kind,
                            f.title,
                            f.content,
                            f.tags,
                            f.file_refs,
                            f.recall_count,
                            f.session_count,
                            f.embedding AS embedding_blob,
                            f.created_at,
                            f.updated_at
                        FROM facts f
                        LEFT JOIN teams tm ON tm.id = f.team_id
                        WHERE f.tenant_id = $1
                          AND f.status_code = $2
                          AND f.graduated_package_id IS NULL
                          AND f.recall_count >= $3
                          AND f.session_count >= $4
                          AND ($5 IS NULL OR f.domain_code = $5)
                          AND ($6 IS NULL OR f.scope_code = $6)
                          AND ($7 IS NULL OR f.updated_at >= $7)

                        UNION ALL

                        SELECT
                            'team_lesson' AS kind,
                            l.public_id,
                            tm.public_id AS team_public_id,
                            l.scope_code,
                            l.domain_code,
                            l.lesson_kind,
                            l.title,
                            l.content,
                            l.tags,
                            l.file_refs,
                            l.recall_count,
                            l.session_count,
                            l.embedding AS embedding_blob,
                            l.created_at,
                            l.updated_at
                        FROM team_lessons l
                        LEFT JOIN teams tm ON tm.id = l.team_id
                        WHERE l.tenant_id = $1
                          AND l.status_code = $2
                          AND l.graduated_package_id IS NULL
                          AND l.recall_count >= $3
                          AND l.session_count >= $4
                          AND ($5 IS NULL OR l.domain_code = $5)
                          AND ($6 IS NULL OR l.scope_code = $6)
                          AND ($7 IS NULL OR l.updated_at >= $7)

                        ORDER BY recall_count DESC, session_count DESC, updated_at DESC
                        LIMIT 200
                    ";
                    tx.query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        sql,
                        [
                            tenant_db_id.into(),
                            active.into(),
                            min_recall.into(),
                            min_sessions.into(),
                            domain_filter.into(),
                            scope_filter.into(),
                            cutoff_rfc3339.into(),
                        ],
                    ))
                    .await
                } else {
                    let sql = "
                        SELECT
                            'preference'::text AS kind,
                            p.public_id,
                            tm.public_id AS team_public_id,
                            p.scope_code,
                            p.domain_code,
                            1::smallint AS lesson_kind,
                            p.title,
                            p.content,
                            ARRAY[]::text[] AS tags,
                            ARRAY[]::text[] AS file_refs,
                            p.recall_count,
                            p.session_count,
                            p.embedding::real[] AS embedding_vec,
                            p.created_at,
                            p.updated_at
                        FROM preferences p
                        LEFT JOIN teams tm ON tm.id = p.team_id
                        WHERE p.status_code = $1
                          AND p.graduated_package_id IS NULL
                          AND p.recall_count >= $2
                          AND p.session_count >= $3
                          AND ($4::smallint IS NULL OR p.domain_code = $4)
                          AND ($5::smallint IS NULL OR p.scope_code = $5)
                          AND ($6::int <= 0 OR p.updated_at >= NOW() - make_interval(hours => $6))

                        UNION ALL

                        SELECT
                            'fact'::text AS kind,
                            f.public_id,
                            tm.public_id AS team_public_id,
                            f.scope_code,
                            f.domain_code,
                            1::smallint AS lesson_kind,
                            f.title,
                            f.content,
                            f.tags,
                            f.file_refs,
                            f.recall_count,
                            f.session_count,
                            f.embedding::real[] AS embedding_vec,
                            f.created_at,
                            f.updated_at
                        FROM facts f
                        LEFT JOIN teams tm ON tm.id = f.team_id
                        WHERE f.status_code = $1
                          AND f.graduated_package_id IS NULL
                          AND f.recall_count >= $2
                          AND f.session_count >= $3
                          AND ($4::smallint IS NULL OR f.domain_code = $4)
                          AND ($5::smallint IS NULL OR f.scope_code = $5)
                          AND ($6::int <= 0 OR f.updated_at >= NOW() - make_interval(hours => $6))

                        UNION ALL

                        SELECT
                            'team_lesson'::text AS kind,
                            l.public_id,
                            tm.public_id AS team_public_id,
                            l.scope_code,
                            l.domain_code,
                            l.lesson_kind,
                            l.title,
                            l.content,
                            l.tags,
                            l.file_refs,
                            l.recall_count,
                            l.session_count,
                            l.embedding::real[] AS embedding_vec,
                            l.created_at,
                            l.updated_at
                        FROM team_lessons l
                        LEFT JOIN teams tm ON tm.id = l.team_id
                        WHERE l.status_code = $1
                          AND l.graduated_package_id IS NULL
                          AND l.recall_count >= $2
                          AND l.session_count >= $3
                          AND ($4::smallint IS NULL OR l.domain_code = $4)
                          AND ($5::smallint IS NULL OR l.scope_code = $5)
                          AND ($6::int <= 0 OR l.updated_at >= NOW() - make_interval(hours => $6))

                        ORDER BY recall_count DESC, session_count DESC, updated_at DESC
                        LIMIT 200
                    ";
                    tx.query_all_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        sql,
                        [
                            active.into(),
                            min_recall.into(),
                            min_sessions.into(),
                            domain_filter.into(),
                            scope_filter.into(),
                            lookback_hours.into(),
                        ],
                    ))
                    .await
                }
                .map_err(DbError::from_db_err)?;

                let mut out = Vec::with_capacity(raw_rows.len());
                for row in raw_rows {
                    let kind_str: String = row.try_get("", "kind")?;
                    let kind = match kind_str.as_str() {
                        "preference" => MemoryKind::Preference,
                        "fact" => MemoryKind::Fact,
                        "team_lesson" => MemoryKind::TeamLesson,
                        other => {
                            return Err(DbError::InvalidInput(format!(
                                "unexpected graduatable memory kind {other:?}"
                            )));
                        }
                    };
                    let scope_i16: i16 = row.try_get("", "scope_code")?;
                    let domain_i16: i16 = row.try_get("", "domain_code")?;
                    let lesson_i16: i16 = row.try_get("", "lesson_kind")?;
                    let embedding = if is_sqlite {
                        let blob: Option<Vec<u8>> = row.try_get("", "embedding_blob")?;
                        blob.as_deref().and_then(decode_embedding_blob)
                    } else {
                        row.try_get("", "embedding_vec")?
                    };
                    out.push(SignalCandidate {
                        kind,
                        public_id: parse_db_uuid(&row, "public_id", backend)?,
                        tenant_public_id,
                        team_public_id: parse_opt_db_uuid(&row, "team_public_id", backend)?,
                        scope_code: ScopeCode::try_from(scope_i16)?,
                        domain_code: DomainCode::try_from(domain_i16)?,
                        lesson_kind: LessonKindCode::try_from(lesson_i16)?,
                        title: row.try_get("", "title")?,
                        content: row.try_get("", "content")?,
                        tags: parse_db_string_vec(&row, "tags", backend)?,
                        file_refs: parse_db_string_vec(&row, "file_refs", backend)?,
                        recall_count: row.try_get("", "recall_count")?,
                        session_count: row.try_get("", "session_count")?,
                        embedding,
                        created_at: parse_db_ts(&row, "created_at", backend)?,
                        updated_at: parse_db_ts(&row, "updated_at", backend)?,
                    });
                }
                Ok(out)
            })
        })
        .await?;

    Ok(rows)
}

fn parse_db_uuid(row: &QueryResult, col: &str, backend: DbBackend) -> Result<Uuid, DbError> {
    if backend == DbBackend::Sqlite {
        let raw: String = row.try_get("", col)?;
        parse_sqlite_uuid(&raw)
    } else {
        Ok(row.try_get("", col)?)
    }
}

fn parse_opt_db_uuid(
    row: &QueryResult,
    col: &str,
    backend: DbBackend,
) -> Result<Option<Uuid>, DbError> {
    if backend == DbBackend::Sqlite {
        let raw: Option<String> = row.try_get("", col)?;
        match raw.filter(|s| !s.trim().is_empty()) {
            Some(s) => Ok(Some(parse_sqlite_uuid(&s)?)),
            None => Ok(None),
        }
    } else {
        Ok(row.try_get("", col)?)
    }
}

fn parse_db_ts(
    row: &QueryResult,
    col: &str,
    backend: DbBackend,
) -> Result<OffsetDateTime, DbError> {
    if backend == DbBackend::Sqlite {
        let raw: String = row.try_get("", col)?;
        Ok(parse_sqlite_ts(&raw))
    } else {
        Ok(row.try_get("", col)?)
    }
}

fn parse_db_string_vec(
    row: &QueryResult,
    col: &str,
    backend: DbBackend,
) -> Result<Vec<String>, DbError> {
    if backend == DbBackend::Sqlite {
        let raw: String = row.try_get("", col)?;
        Ok(decode_string_array(&raw))
    } else {
        Ok(row.try_get("", col)?)
    }
}

fn cluster_signals(candidates: &[SignalCandidate]) -> Vec<Vec<SignalCandidate>> {
    let mut visited = vec![false; candidates.len()];
    let mut clusters = Vec::new();

    for i in 0..candidates.len() {
        if visited[i] {
            continue;
        }
        visited[i] = true;
        let mut cluster = vec![candidates[i].clone()];
        let mut queue = vec![i];

        while let Some(cur) = queue.pop() {
            for j in 0..candidates.len() {
                if visited[j] {
                    continue;
                }
                if signals_are_similar(&candidates[cur], &candidates[j]) {
                    visited[j] = true;
                    cluster.push(candidates[j].clone());
                    queue.push(j);
                }
            }
        }
        clusters.push(cluster);
    }

    clusters
}

fn signals_are_similar(a: &SignalCandidate, b: &SignalCandidate) -> bool {
    if let (Some(va), Some(vb)) = (a.embedding.as_deref(), b.embedding.as_deref())
        && let Some(sim) = cosine_similarity(va, vb)
    {
        return sim >= COSINE_CLUSTER_THRESHOLD;
    }

    let text_a = format!("{} {} {}", a.title, a.content, a.tags.join(" "));
    let text_b = format!("{} {} {}", b.title, b.content, b.tags.join(" "));
    token_jaccard_similarity(&text_a, &text_b) >= JACCARD_CLUSTER_THRESHOLD
}

struct SynthesizedCluster {
    slug: String,
    name: String,
    summary: String,
    instructions_markdown: String,
    trigger_globs: Vec<String>,
    rule_proposal: Option<SynthesizedRuleProposal>,
}

struct SynthesizedRuleProposal {
    title: String,
    rationale: String,
    proposed_rule_code: String,
    proposed_pattern_glob: String,
    proposed_match_expression: String,
    lesson_kind: LessonKindCode,
    severity_code: SeverityCode,
    confidence: f32,
}

#[derive(Debug, Deserialize)]
struct LlmSkillResponse {
    #[serde(default)]
    slug: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    instructions_markdown: String,
    #[serde(default)]
    trigger_globs: Vec<String>,
    #[serde(default)]
    rule_proposal: Option<LlmRuleProposal>,
}

#[derive(Debug, Deserialize)]
struct LlmRuleProposal {
    #[serde(default)]
    title: String,
    #[serde(default)]
    rationale: String,
    #[serde(default)]
    proposed_rule_code: String,
    #[serde(default)]
    proposed_pattern_glob: String,
    #[serde(default)]
    proposed_match_expression: String,
    #[serde(default)]
    severity: Option<String>,
    #[serde(default)]
    confidence: Option<f32>,
}

async fn synthesize_cluster(
    cluster: &[SignalCandidate],
    options: &DistillOptions,
    llm: Option<&dyn SidecarLlm>,
) -> SynthesizedCluster {
    let deterministic = synthesize_cluster_deterministic(cluster);
    let Some(llm_client) = llm else {
        return deterministic;
    };

    let items_summary: String = cluster
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            format!(
                "{}. [{} / {} / recalls={}, sessions={}] {}: {} (files: {:?}, tags: {:?})",
                idx + 1,
                kind_label(c.kind),
                c.lesson_kind.as_str(),
                c.recall_count,
                c.session_count,
                c.title,
                c.content,
                c.file_refs,
                c.tags
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let sys = "Synthesize a reusable Agentic Assistant SKILL.md package and optional guardrail RuleProposal from these graduated signals. \
Respond with STRICT JSON: \
{\"slug\":\"kebab-case-slug\",\"name\":\"Human Name\",\"summary\":\"One sentence summary\",\"instructions_markdown\":\"# Body...\",\"trigger_globs\":[\"...\"],\"rule_proposal\":{\"title\":\"...\",\"rationale\":\"...\",\"proposed_rule_code\":\"AA-...\",\"proposed_pattern_glob\":\"**/*.rs\",\"proposed_match_expression\":\"regex\",\"severity\":\"warning|error\",\"confidence\":0.85}} \
(set rule_proposal to null unless there is a concrete enforceable code pattern).";

    let resp = llm_client
        .complete(&LlmRequest {
            system_prompt: Some(sys.to_string()),
            messages: vec![ChatMessage::user(items_summary)],
            max_tokens: Some(1_024),
            temperature: Some(0.2),
            json_mode: true,
        })
        .await;

    match resp {
        Ok(out) => parse_llm_skill_json(&out.content, deterministic, options.auto_propose_rules),
        Err(err) => {
            counter!("aa_distiller_llm_synthesis_errors_total").increment(1);
            tracing::warn!(error = %err, "distiller LLM synthesis failed; falling back to template synthesis");
            deterministic
        }
    }
}

fn parse_llm_skill_json(
    raw: &str,
    mut fallback: SynthesizedCluster,
    allow_proposal: bool,
) -> SynthesizedCluster {
    let trimmed = raw.trim();
    let stripped = if let Some(rest) = trimmed.strip_prefix("```json") {
        rest.trim().strip_suffix("```").unwrap_or(rest).trim()
    } else if let Some(rest) = trimmed.strip_prefix("```") {
        rest.trim().strip_suffix("```").unwrap_or(rest).trim()
    } else {
        trimmed
    };
    let slice = if let (Some(start), Some(end)) = (stripped.find('{'), stripped.rfind('}')) {
        &stripped[start..=end]
    } else {
        stripped
    };

    let Ok(parsed) = serde_json::from_str::<LlmSkillResponse>(slice) else {
        return fallback;
    };

    if let Ok(valid_slug) = validate_skill_slug(&parsed.slug) {
        fallback.slug = valid_slug;
    }
    if !parsed.name.trim().is_empty() {
        fallback.name = parsed.name.trim().to_string();
    }
    if !parsed.summary.trim().is_empty() {
        fallback.summary = parsed.summary.trim().to_string();
    }
    if !parsed.instructions_markdown.trim().is_empty() {
        fallback.instructions_markdown = parsed.instructions_markdown.trim().to_string();
    }
    if !parsed.trigger_globs.is_empty() {
        fallback.trigger_globs = parsed.trigger_globs;
    }
    if allow_proposal
        && let Some(prop) = parsed.rule_proposal
        && !prop.proposed_rule_code.trim().is_empty()
        && !prop.proposed_match_expression.trim().is_empty()
        && !prop.proposed_pattern_glob.trim().is_empty()
    {
        let sev = prop
            .severity
            .as_deref()
            .and_then(|s| s.parse::<SeverityCode>().ok())
            .unwrap_or(SeverityCode::Warning);
        fallback.rule_proposal = Some(SynthesizedRuleProposal {
            title: if prop.title.trim().is_empty() {
                fallback.name.clone()
            } else {
                prop.title.trim().to_string()
            },
            rationale: if prop.rationale.trim().is_empty() {
                fallback.summary.clone()
            } else {
                prop.rationale.trim().to_string()
            },
            proposed_rule_code: prop.proposed_rule_code.trim().to_string(),
            proposed_pattern_glob: prop.proposed_pattern_glob.trim().to_string(),
            proposed_match_expression: prop.proposed_match_expression,
            lesson_kind: LessonKindCode::Architecture,
            severity_code: sev,
            confidence: prop.confidence.unwrap_or(0.85).clamp(0.0, 1.0),
        });
    }
    fallback
}

fn synthesize_cluster_deterministic(cluster: &[SignalCandidate]) -> SynthesizedCluster {
    let lead = &cluster[0];
    let slug = sanitize_to_slug(&lead.title);
    let name = lead.title.trim().to_string();
    let summary = if cluster.len() == 1 {
        summarize_one_line(&lead.content, 160)
    } else {
        format!(
            "Distilled guidance from {} corroborated workspace signals around {}.",
            cluster.len(),
            lead.title.trim()
        )
    };

    let mut globs = BTreeSet::new();
    for item in cluster {
        for path in &item.file_refs {
            if let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) {
                globs.insert(format!("**/*.{ext}"));
            } else if !path.trim().is_empty() {
                globs.insert(path.trim().to_string());
            }
        }
    }
    if globs.is_empty() {
        globs.insert("**/*".to_string());
    }
    let trigger_globs: Vec<String> = globs.into_iter().collect();

    let mut body = format!("# {name}\n\n{summary}\n\n## Distilled Guidance\n");
    for item in cluster {
        body.push_str(&format!(
            "\n- **{}** (`{}`, recalls: {}, sessions: {}): {}\n",
            item.title.trim(),
            kind_label(item.kind),
            item.recall_count,
            item.session_count,
            item.content.trim()
        ));
    }

    let total_recalls: i32 = cluster.iter().map(|c| c.recall_count).sum();
    let max_sessions: i32 = cluster.iter().map(|c| c.session_count).max().unwrap_or(1);
    let rule_proposal = synthesize_deterministic_rule_proposal(
        cluster,
        &trigger_globs,
        total_recalls,
        max_sessions,
    );

    SynthesizedCluster {
        slug,
        name,
        summary,
        instructions_markdown: body,
        trigger_globs,
        rule_proposal,
    }
}

fn synthesize_deterministic_rule_proposal(
    cluster: &[SignalCandidate],
    trigger_globs: &[String],
    total_recalls: i32,
    max_sessions: i32,
) -> Option<SynthesizedRuleProposal> {
    let lead = cluster
        .iter()
        .find(|c| {
            matches!(
                c.lesson_kind,
                LessonKindCode::AntiPattern
                    | LessonKindCode::Security
                    | LessonKindCode::Architecture
            )
        })
        .or_else(|| {
            if cluster.len() >= 2 {
                Some(&cluster[0])
            } else {
                None
            }
        })?;

    let combined = format!("{} {}", lead.title, lead.content).to_ascii_lowercase();
    let (code, glob, expr, sev) = if combined.contains("unwrap") || combined.contains("expect(") {
        (
            "DISTILLED-NO-UNWRAP".to_string(),
            "**/*.rs".to_string(),
            r"\.(?:unwrap|expect)\(".to_string(),
            SeverityCode::Error,
        )
    } else if combined.contains("openssl") || combined.contains("native-tls") {
        (
            "DISTILLED-RUSTLS-ONLY".to_string(),
            "**/Cargo.toml".to_string(),
            r"(?m)^\s*(?:openssl|openssl-sys|native-tls|ring)\s*=".to_string(),
            SeverityCode::Critical,
        )
    } else if combined.contains("chrono") {
        (
            "DISTILLED-NO-CHRONO".to_string(),
            "**/*.rs".to_string(),
            r"\bchrono::".to_string(),
            SeverityCode::Error,
        )
    } else if combined.contains("once_cell") {
        (
            "DISTILLED-NO-ONCE-CELL".to_string(),
            "**/*.rs".to_string(),
            r"\bonce_cell::".to_string(),
            SeverityCode::Warning,
        )
    } else if matches!(
        lead.lesson_kind,
        LessonKindCode::AntiPattern | LessonKindCode::Security
    ) {
        let slug_code = sanitize_to_slug(&lead.title)
            .to_ascii_uppercase()
            .replace('-', "_");
        let token = tokenize_for_jaccard(&lead.content)
            .into_iter()
            .max_by_key(|t| t.len())
            .unwrap_or_else(|| "anti_pattern".to_string());
        (
            format!("DISTILLED-{slug_code}"),
            trigger_globs
                .first()
                .cloned()
                .unwrap_or_else(|| "**/*".to_string()),
            regex_escape_word(&token),
            SeverityCode::Warning,
        )
    } else {
        return None;
    };

    let signal_strength = ((total_recalls as f32) * 0.1
        + (max_sessions as f32) * 0.12
        + (cluster.len() as f32) * 0.15)
        .clamp(0.65, 0.96);

    Some(SynthesizedRuleProposal {
        title: lead.title.clone(),
        rationale: format!(
            "Distilled from {} corroborated signals ({} total recalls across {} sessions): {}",
            cluster.len(),
            total_recalls,
            max_sessions,
            summarize_one_line(&lead.content, 180)
        ),
        proposed_rule_code: code,
        proposed_pattern_glob: glob,
        proposed_match_expression: expr,
        lesson_kind: lead.lesson_kind,
        severity_code: sev,
        confidence: signal_strength,
    })
}

fn ensure_skill_frontmatter(slug: &str, description: &str, body: &str) -> String {
    let trimmed = body.trim();
    let one_line_desc = summarize_one_line(description, 160).replace('"', "'");
    if trimmed.starts_with("---\n") || trimmed.starts_with("---\r\n") {
        return format!("{trimmed}\n");
    }
    format!("---\nname: {slug}\ndescription: \"{one_line_desc}\"\n---\n\n{trimmed}\n")
}

fn write_skill_markdown_safely(
    workspace_root: &Path,
    safe_slug: &str,
    markdown: &str,
) -> Result<PathBuf, DistillerError> {
    let canonical_ws = if workspace_root.exists() {
        fs::canonicalize(workspace_root).map_err(|source| DistillerError::Io {
            path: workspace_root.display().to_string(),
            source,
        })?
    } else {
        fs::create_dir_all(workspace_root).map_err(|source| DistillerError::Io {
            path: workspace_root.display().to_string(),
            source,
        })?;
        fs::canonicalize(workspace_root).map_err(|source| DistillerError::Io {
            path: workspace_root.display().to_string(),
            source,
        })?
    };

    let skills_root = canonical_ws.join(".agents").join("skills");
    fs::create_dir_all(&skills_root).map_err(|source| DistillerError::Io {
        path: skills_root.display().to_string(),
        source,
    })?;
    let canonical_skills_root =
        fs::canonicalize(&skills_root).map_err(|source| DistillerError::Io {
            path: skills_root.display().to_string(),
            source,
        })?;
    if !canonical_skills_root.starts_with(&canonical_ws) {
        return Err(DistillerError::UnsafePath {
            slug: safe_slug.to_string(),
            reason: "skills root escaped workspace via symlink".to_string(),
        });
    }

    let skill_dir = canonical_skills_root.join(safe_slug);
    if skill_dir.exists() {
        let meta = fs::symlink_metadata(&skill_dir).map_err(|source| DistillerError::Io {
            path: skill_dir.display().to_string(),
            source,
        })?;
        if meta.file_type().is_symlink() {
            return Err(DistillerError::UnsafePath {
                slug: safe_slug.to_string(),
                reason: "target skill directory is a symlink".to_string(),
            });
        }
    } else {
        fs::create_dir_all(&skill_dir).map_err(|source| DistillerError::Io {
            path: skill_dir.display().to_string(),
            source,
        })?;
    }

    let canonical_skill_dir =
        fs::canonicalize(&skill_dir).map_err(|source| DistillerError::Io {
            path: skill_dir.display().to_string(),
            source,
        })?;
    if !canonical_skill_dir.starts_with(&canonical_skills_root)
        || canonical_skill_dir.file_name().and_then(|n| n.to_str()) != Some(safe_slug)
    {
        return Err(DistillerError::UnsafePath {
            slug: safe_slug.to_string(),
            reason: "resolved skill directory escaped skills root".to_string(),
        });
    }

    let skill_file = canonical_skill_dir.join("SKILL.md");
    if skill_file.exists() {
        let meta = fs::symlink_metadata(&skill_file).map_err(|source| DistillerError::Io {
            path: skill_file.display().to_string(),
            source,
        })?;
        if meta.file_type().is_symlink() {
            return Err(DistillerError::UnsafePath {
                slug: safe_slug.to_string(),
                reason: "target SKILL.md is a symlink".to_string(),
            });
        }
    }

    let tmp_path = unique_tmp_path(&canonical_skill_dir);
    let mut tmp = File::create(&tmp_path).map_err(|source| DistillerError::Io {
        path: tmp_path.display().to_string(),
        source,
    })?;
    if let Err(source) = tmp.write_all(markdown.as_bytes()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(DistillerError::Io {
            path: tmp_path.display().to_string(),
            source,
        });
    }
    if let Err(source) = tmp.sync_all() {
        let _ = fs::remove_file(&tmp_path);
        return Err(DistillerError::Io {
            path: tmp_path.display().to_string(),
            source,
        });
    }
    drop(tmp);

    fs::rename(&tmp_path, &skill_file).map_err(|source| DistillerError::Io {
        path: skill_file.display().to_string(),
        source,
    })?;

    Ok(skill_file)
}

fn unique_tmp_path(dir: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    dir.join(format!(".skill-md-{pid}-{n}.tmp"))
}

fn sanitize_to_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    let cleaned = out.trim_matches('-').to_string();
    if cleaned.is_empty() {
        "distilled-skill".to_string()
    } else {
        cleaned
    }
}

fn allocate_unique_slug(base: &str, used: &mut HashSet<String>) -> String {
    let clean = validate_skill_slug(base).unwrap_or_else(|_| sanitize_to_slug(base));
    if used.insert(clean.clone()) {
        return clean;
    }
    for idx in 2..10_000 {
        let candidate = format!("{clean}-{idx}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    format!("{clean}-{}", Uuid::new_v4().simple())
}

fn widest_non_user_scope(cluster: &[SignalCandidate]) -> ScopeCode {
    if cluster.iter().any(|c| c.scope_code == ScopeCode::Tenant) {
        ScopeCode::Tenant
    } else if cluster.iter().any(|c| c.scope_code == ScopeCode::Team) {
        ScopeCode::Team
    } else {
        ScopeCode::Workspace
    }
}

fn dominant_domain(cluster: &[SignalCandidate]) -> DomainCode {
    let mut counts: HashMap<DomainCode, usize> = HashMap::new();
    for item in cluster {
        *counts.entry(item.domain_code).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .max_by_key(|(_, cnt)| *cnt)
        .map(|(dom, _)| dom)
        .unwrap_or(DomainCode::General)
}

fn kind_label(kind: MemoryKind) -> &'static str {
    match kind {
        MemoryKind::Preference => "preference",
        MemoryKind::Fact => "fact",
        MemoryKind::TeamLesson => "team_lesson",
        MemoryKind::ArchRule => "arch_rule",
    }
}

fn summarize_one_line(raw: &str, max_chars: usize) -> String {
    let single = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.chars().count() <= max_chars {
        return single;
    }
    let prefix: String = single.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{prefix}...")
}

fn regex_escape_word(token: &str) -> String {
    let mut out = String::from(r"\b");
    for ch in token.chars() {
        if matches!(
            ch,
            '.' | '+' | '*' | '?' | '^' | '$' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push_str(r"\b");
    out
}

fn tokenize_for_jaccard(text: &str) -> BTreeSet<String> {
    const STOPWORDS: [&str; 18] = [
        "the", "and", "for", "with", "that", "this", "from", "into", "when", "only", "must",
        "always", "never", "use", "using", "not", "are", "was",
    ];
    let stop: HashSet<&str> = STOPWORDS.into_iter().collect();
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .map(|w| w.trim().to_ascii_lowercase())
        .filter(|w| w.len() >= 2 && !stop.contains(w.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use aa_db::{
        CreateFactInput, CreateTeamLessonInput, DatabaseConnection, DbConfig, EMBEDDING_DIM,
        HybridRecallQuery, UpsertPreferenceInput, connect_pool,
    };
    use aa_migration::Migrator;
    use aa_protocol::config::ModesConfig;
    use rstest::rstest;
    use sea_orm::{ConnectionTrait, Statement, TransactionTrait};
    use sea_orm_migration::MigratorTrait;
    use tempfile::TempDir;

    fn load_test_db_urls() -> (String, String) {
        let mut app_url = std::env::var("DATABASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let mut migrate_url = std::env::var("AA_MIGRATE_DATABASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());

        if app_url.is_none() || migrate_url.is_none() {
            let env_path = std::env::var_os("AA_DB_ENV_FILE")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|h| PathBuf::from(h).join(".config/agentic-assistant/db.env"))
                })
                .expect("HOME or AA_DB_ENV_FILE must be set for live Postgres tests");
            let contents = std::fs::read_to_string(&env_path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", env_path.display()));
            for line in contents.lines() {
                if let Some((k, v)) = line.trim().split_once('=') {
                    let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                    if k.trim() == "DATABASE_URL" && app_url.is_none() {
                        app_url = Some(val);
                    } else if k.trim() == "AA_MIGRATE_DATABASE_URL" && migrate_url.is_none() {
                        migrate_url = Some(val);
                    }
                }
            }
        }
        (
            app_url.expect("DATABASE_URL"),
            migrate_url.expect("AA_MIGRATE_DATABASE_URL"),
        )
    }

    async fn setup_live_scoped_db() -> (ScopedDb, DatabaseConnection, i64) {
        let (app_url, migrate_url) = load_test_db_urls();
        let mig_db = connect_pool(&DbConfig::new(migrate_url)).await.unwrap();
        let tx = mig_db.begin().await.unwrap();
        tx.execute_unprepared("SELECT pg_advisory_xact_lock(8421001)")
            .await
            .unwrap();
        Migrator::up(&tx, None).await.unwrap();
        tx.commit().await.unwrap();

        let app_db = connect_pool(&DbConfig::new(app_url)).await.unwrap();
        let ctx = ScopedDb::resolve_oidc_scope(
            &app_db,
            Uuid::new_v4(),
            "distiller-tester",
            &["platform".to_string()],
            None,
            Some("Distiller Tester"),
            true,
        )
        .await
        .unwrap();
        let tenant_id = ctx.tenant_id;
        (ScopedDb::new(app_db, ctx), mig_db, tenant_id)
    }

    async fn cleanup_tenant(mig_db: &DatabaseConnection, tenant_id: i64) {
        let tx = mig_db.begin().await.unwrap();
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT set_config('app.tenant_id', $1, true), set_config('app.can_admin_rules', 'true', true)",
            [tenant_id.to_string().into()],
        ))
        .await
        .unwrap();
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM tenants WHERE id = $1",
            [tenant_id.into()],
        ))
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    #[rstest]
    #[case("rustls-setup", true)]
    #[case("valid_slug_123", true)]
    #[case("../escape", false)]
    #[case("a/b", false)]
    #[case(r"a\b", false)]
    #[case(".hidden", false)]
    #[case("-dash", false)]
    #[case("", false)]
    fn slug_validation_blocks_path_traversal(#[case] slug: &str, #[case] expected_ok: bool) {
        assert_eq!(validate_skill_slug(slug).is_ok(), expected_ok);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_distiller_clusters_graduates_writes_skill_md_and_archives_source_rows() {
        let (db, mig_db, tenant_id) = setup_live_scoped_db().await;
        let ws_dir = TempDir::new().unwrap();

        // Cluster A (pgvector cosine >= 0.84): unwrap anti-pattern lesson + fact.
        let mut v_a1 = vec![0.0_f32; EMBEDDING_DIM];
        v_a1[0] = 0.99;
        v_a1[1] = 0.14;
        let mut v_a2 = vec![0.0_f32; EMBEDDING_DIM];
        v_a2[0] = 0.96;
        v_a2[1] = 0.28; // cosine > 0.98

        // Cluster B (unrelated orthogonal vector): Vite WebUI preference.
        let mut v_b = vec![0.0_f32; EMBEDDING_DIM];
        v_b[4] = 1.0;

        let lesson = db
            .create_team_lesson(CreateTeamLessonInput {
                scope_code: Some(ScopeCode::Team),
                domain_code: Some(DomainCode::Architecture),
                lesson_kind: Some(LessonKindCode::AntiPattern),
                title: "Never unwrap in production Rust".to_string(),
                content: "Propagate errors with ? and Result instead of .unwrap() calls."
                    .to_string(),
                file_refs: vec!["server/crates/daemon/src/main.rs".to_string()],
                embedding: Some(v_a1),
                ..Default::default()
            })
            .await
            .unwrap();

        let fact = db
            .create_fact(CreateFactInput {
                scope_code: Some(ScopeCode::Workspace),
                domain_code: Some(DomainCode::Architecture),
                title: "Clippy lint bans unwrap".to_string(),
                content: "Production crates fail review on unwrap() outside cfg(test).".to_string(),
                file_refs: vec!["server/crates/agent/src/lib.rs".to_string()],
                embedding: Some(v_a2),
                ..Default::default()
            })
            .await
            .unwrap();

        let pref_below_threshold = db
            .upsert_preference(UpsertPreferenceInput {
                scope_code: Some(ScopeCode::User),
                key: "ui.vite".to_string(),
                title: "Use Vite 6 for WebUI".to_string(),
                content: "WebUI uses Vite 6 with React 18".to_string(),
                embedding: Some(v_b),
                ..Default::default()
            })
            .await
            .unwrap();

        // Bump recall_count and session_count on lesson & fact to meet thresholds (3, 2);
        // keep pref_below_threshold at recall_count=2, session_count=1 so it is excluded!
        db.with_tx(|tx| {
            let l_id = lesson.record.public_id;
            let f_id = fact.record.public_id;
            let p_id = pref_below_threshold.record.public_id;
            Box::pin(async move {
                tx.execute_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "UPDATE team_lessons SET recall_count = 4, session_count = 3 WHERE public_id = $1",
                    [l_id.into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;
                tx.execute_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "UPDATE facts SET recall_count = 3, session_count = 2 WHERE public_id = $1",
                    [f_id.into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;
                tx.execute_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "UPDATE preferences SET recall_count = 5, session_count = 1 WHERE public_id = $1",
                    [p_id.into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;
                Ok(())
            })
        })
        .await
        .unwrap();

        let opts = DistillOptions {
            workspace_path: Some(ws_dir.path().display().to_string()),
            min_signal_count: 3, // min_recall=3, min_sessions=2
            ..Default::default()
        };

        // Dry run examines 2 signals (excludes session_count=1 preference) and writes 0 DB rows.
        let dry_report = run_distillation(
            &db,
            &DistillOptions {
                dry_run: true,
                ..opts.clone()
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(dry_report.examined_events, 2);
        assert_eq!(dry_report.candidate_packages.len(), 1);
        assert!(db.list_packages(None, None).await.unwrap().is_empty());

        // Real run persists 1 clustered SkillPackage + 1 RuleProposal!
        let report = run_distillation(&db, &opts, None).await.unwrap();
        assert_eq!(report.examined_events, 2);
        assert_eq!(report.candidate_packages.len(), 1);
        assert_eq!(report.rule_proposals.len(), 1);

        let pkg = &report.candidate_packages[0];
        assert_eq!(pkg.source_memory_ids.len(), 2);
        assert!(pkg.instructions_markdown.starts_with("---\nname: "));
        assert!(pkg.instructions_markdown.contains("description: "));

        // Approve & write SKILL.md safely to `.agents/skills/<slug>/SKILL.md`.
        let approved = approve_and_write_skill(&db, ws_dir.path(), pkg.public_id)
            .await
            .unwrap();
        assert_eq!(
            approved.package.package_status,
            PackageStatusCode::Published
        );
        assert_eq!(approved.archived_source_ids.len(), 2);
        assert!(approved.skill_path.exists());
        let on_disk = std::fs::read_to_string(&approved.skill_path).unwrap();
        assert!(on_disk.starts_with("---\nname: "));

        // Graduated source rows must NO LONGER appear in hybrid_recall or subsequent distillation!
        let recall = db
            .hybrid_recall(&HybridRecallQuery {
                query_text: "unwrap production Rust Clippy".to_string(),
                modes: ModesConfig {
                    ea: true,
                    tpm: true,
                    dev: true,
                },
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            !recall
                .memories
                .iter()
                .any(|m| m.public_id == lesson.record.public_id
                    || m.public_id == fact.record.public_id),
            "graduated archived rows must not clutter hybrid_recall"
        );

        let second_run = run_distillation(&db, &opts, None).await.unwrap();
        assert_eq!(second_run.examined_events, 0);

        cleanup_tenant(&mig_db, tenant_id).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn token_jaccard_fallback_clusters_without_embeddings() {
        let (db, mig_db, tenant_id) = setup_live_scoped_db().await;
        let ws_dir = TempDir::new().unwrap();

        let f1 = db
            .create_fact(CreateFactInput {
                scope_code: Some(ScopeCode::Workspace),
                title: "PgVector cosine index configuration".to_string(),
                content: "Use HNSW vector_cosine_ops on 768 dimensional pgvector columns."
                    .to_string(),
                ..Default::default()
            })
            .await
            .unwrap();
        let f2 = db
            .create_fact(CreateFactInput {
                scope_code: Some(ScopeCode::Workspace),
                title: "PgVector cosine HNSW setup".to_string(),
                content: "Configure vector_cosine_ops HNSW index for 768 dimensional pgvector."
                    .to_string(),
                ..Default::default()
            })
            .await
            .unwrap();

        db.with_tx(|tx| {
            let id1 = f1.record.public_id;
            let id2 = f2.record.public_id;
            Box::pin(async move {
                tx.execute_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "UPDATE facts SET recall_count = 3, session_count = 2 WHERE public_id IN ($1, $2)",
                    [id1.into(), id2.into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;
                Ok(())
            })
        })
        .await
        .unwrap();

        let report = run_distillation(
            &db,
            &DistillOptions {
                workspace_path: Some(ws_dir.path().display().to_string()),
                min_signal_count: 3,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(report.examined_events, 2);
        assert_eq!(report.candidate_packages.len(), 1);
        assert_eq!(report.candidate_packages[0].source_memory_ids.len(), 2);

        cleanup_tenant(&mig_db, tenant_id).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sqlite_distiller_graduates_writes_skill_md_and_archives_sources() {
        let mut cfg = DbConfig::new("sqlite::memory:");
        cfg.max_connections = 1;
        cfg.min_connections = 1;
        let pool = connect_pool(&cfg).await.unwrap();
        Migrator::up(&pool, None).await.unwrap();
        let scope = ScopedDb::resolve_local_scope(&pool, "default", "default", true)
            .await
            .unwrap();
        let db = ScopedDb::new(pool, scope);
        let ws_dir = TempDir::new().unwrap();

        let mut v_a1 = vec![0.0_f32; EMBEDDING_DIM];
        v_a1[0] = 0.99;
        v_a1[1] = 0.14;
        let mut v_a2 = vec![0.0_f32; EMBEDDING_DIM];
        v_a2[0] = 0.96;
        v_a2[1] = 0.28;

        let lesson = db
            .create_team_lesson(CreateTeamLessonInput {
                scope_code: Some(ScopeCode::Team),
                domain_code: Some(DomainCode::Architecture),
                lesson_kind: Some(LessonKindCode::AntiPattern),
                title: "Never unwrap in production Rust".to_string(),
                content: "Propagate errors with ? and Result instead of .unwrap() calls."
                    .to_string(),
                file_refs: vec!["server/crates/daemon/src/main.rs".to_string()],
                embedding: Some(v_a1),
                ..Default::default()
            })
            .await
            .unwrap();

        let fact = db
            .create_fact(CreateFactInput {
                scope_code: Some(ScopeCode::Workspace),
                domain_code: Some(DomainCode::Architecture),
                title: "Clippy lint bans unwrap".to_string(),
                content: "Production crates fail review on unwrap() outside cfg(test).".to_string(),
                file_refs: vec!["server/crates/agent/src/lib.rs".to_string()],
                embedding: Some(v_a2),
                ..Default::default()
            })
            .await
            .unwrap();

        db.with_tx(|tx| {
            let l_id = lesson.record.public_id.to_string();
            let f_id = fact.record.public_id.to_string();
            Box::pin(async move {
                tx.execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE team_lessons SET recall_count = 4, session_count = 3 WHERE public_id = $1",
                    [l_id.into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;
                tx.execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE facts SET recall_count = 3, session_count = 2 WHERE public_id = $1",
                    [f_id.into()],
                ))
                .await
                .map_err(DbError::from_db_err)?;
                Ok(())
            })
        })
        .await
        .unwrap();

        let opts = DistillOptions {
            workspace_path: Some(ws_dir.path().display().to_string()),
            min_signal_count: 3,
            ..Default::default()
        };

        let dry_report = run_distillation(
            &db,
            &DistillOptions {
                dry_run: true,
                ..opts.clone()
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(dry_report.examined_events, 2);
        assert_eq!(dry_report.candidate_packages.len(), 1);
        assert!(db.list_packages(None, None).await.unwrap().is_empty());

        let report = run_distillation(&db, &opts, None).await.unwrap();
        assert_eq!(report.examined_events, 2);
        assert_eq!(report.candidate_packages.len(), 1);
        assert_eq!(report.rule_proposals.len(), 1);

        let approved =
            approve_and_write_skill(&db, ws_dir.path(), report.candidate_packages[0].public_id)
                .await
                .unwrap();
        assert_eq!(
            approved.package.package_status,
            PackageStatusCode::Published
        );
        assert_eq!(approved.archived_source_ids.len(), 2);
        assert!(approved.skill_path.exists());

        let second_run = run_distillation(&db, &opts, None).await.unwrap();
        assert_eq!(second_run.examined_events, 0);
    }
}
