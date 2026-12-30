//! Clean domain structs, input payloads, and protobuf conversions returned by
//! `aa-db` with UUID `public_id` boundaries and strongly-typed protocol enums.

use aa_protocol::config::ModesConfig;
use aa_protocol::enums::{
    DomainCode, HarnessKind, LessonKindCode, NoteKindCode, PackageStatusCode, PriorityCode,
    ProposalStatusCode, RecordStatus, ScopeCode, SeverityCode, TaskStatusCode,
};
use aa_protocol::proto;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

/// Required embedding vector dimensionality matching `vector(768)` in PostgreSQL.
pub const EMBEDDING_DIM: usize = 768;

/// Converts an `OffsetDateTime` into Unix epoch milliseconds.
pub fn unix_ms(ts: OffsetDateTime) -> i64 {
    (ts.unix_timestamp_nanos() / 1_000_000) as i64
}

/// Source table discriminator for unified memory recall results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    /// Keyed preference entry from `preferences`.
    Preference,
    /// Workspace or session fact from `facts`.
    Fact,
    /// Distilled or curated team lesson from `team_lessons`.
    TeamLesson,
    /// Architectural rule from `arch_rules`.
    ArchRule,
}

/// Clean domain representation of a persisted preference memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreferenceRecord {
    /// External UUID identifier (`preferences.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Optional owning team UUID.
    pub team_public_id: Option<Uuid>,
    /// Optional owning user UUID.
    pub owner_user_public_id: Option<Uuid>,
    /// Canonical repository root path (empty for cross-repo User+EA items).
    #[serde(default)]
    pub workspace_path: String,
    /// Visibility scope code.
    pub scope_code: ScopeCode,
    /// Functional domain classification.
    pub domain_code: DomainCode,
    /// Lifecycle status code.
    pub status_code: RecordStatus,
    /// Normalized preference key.
    pub key: String,
    /// Short human-readable title.
    pub title: String,
    /// Preference body text (sanitized outside user/session scopes).
    pub content: String,
    /// Number of times recalled into prompts.
    pub recall_count: i32,
    /// Distinct session count observing this preference.
    pub session_count: i32,
    /// UUID of newer preference that superseded this one, if deprecated.
    pub superseded_by_public_id: Option<Uuid>,
    /// SHA-256 hex digest of normalized content.
    pub content_hash: String,
    /// Structured JSON metadata.
    pub metadata: serde_json::Value,
    /// Whether PII/secret sanitization was applied.
    pub sanitized: bool,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
    /// Last modification timestamp (UTC).
    pub updated_at: OffsetDateTime,
}

/// Input payload for creating or updating a preference memory.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpsertPreferenceInput {
    /// Target visibility scope (`User`, `Team`, `Tenant`, `Workspace`, `Session`).
    pub scope_code: Option<ScopeCode>,
    /// Optional team UUID when `scope_code == Team`.
    pub team_public_id: Option<Uuid>,
    /// Canonical repository root path scoping non-`User+EA` preferences.
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// Functional domain code (`General`, `Ea`, `Tpm`, ...).
    pub domain_code: Option<DomainCode>,
    /// Stable preference key/topic used for contradiction matching.
    pub key: String,
    /// Short preference title.
    pub title: String,
    /// Preference content body.
    pub content: String,
    /// Optional 768-dimensional embedding vector.
    pub embedding: Option<Vec<f32>>,
    /// Structured JSON metadata.
    pub metadata: Option<serde_json::Value>,
}

/// Clean domain representation of a persisted fact memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactRecord {
    /// External UUID identifier (`facts.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Optional owning team UUID.
    pub team_public_id: Option<Uuid>,
    /// Optional owning user UUID.
    pub owner_user_public_id: Option<Uuid>,
    /// Canonical repository root path (empty for cross-repo User+EA notes).
    #[serde(default)]
    pub workspace_path: String,
    /// Visibility scope code.
    pub scope_code: ScopeCode,
    /// Functional domain classification.
    pub domain_code: DomainCode,
    /// Lifecycle status code.
    pub status_code: RecordStatus,
    /// Source coding harness that captured the fact.
    pub source_harness: HarnessKind,
    /// Topic/key used for contradiction matching.
    pub key: String,
    /// Short fact title.
    pub title: String,
    /// Fact content body.
    pub content: String,
    /// Classification tags.
    pub tags: Vec<String>,
    /// Referenced workspace file paths.
    pub file_refs: Vec<String>,
    /// Number of times recalled.
    pub recall_count: i32,
    /// Distinct session count observing this fact.
    pub session_count: i32,
    /// UUID of newer fact that superseded this one, if deprecated.
    pub superseded_by_public_id: Option<Uuid>,
    /// SHA-256 hex digest of normalized content.
    pub content_hash: String,
    /// Structured JSON metadata.
    pub metadata: serde_json::Value,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
    /// Last modification timestamp (UTC).
    pub updated_at: OffsetDateTime,
}

/// Input payload for creating a fact memory with contradiction detection.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateFactInput {
    /// Target visibility scope (`User`, `Team`, `Tenant`, `Workspace`, `Session`).
    pub scope_code: Option<ScopeCode>,
    /// Optional team UUID when `scope_code == Team`.
    pub team_public_id: Option<Uuid>,
    /// Canonical repository root path scoping non-`User+EA` facts.
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// Functional domain code.
    pub domain_code: Option<DomainCode>,
    /// Source coding harness.
    pub source_harness: Option<HarnessKind>,
    /// Optional topic key used for contradiction matching (defaults to normalized title).
    pub key: Option<String>,
    /// Fact title.
    pub title: String,
    /// Fact body content.
    pub content: String,
    /// Classification tags.
    pub tags: Vec<String>,
    /// Related file references.
    pub file_refs: Vec<String>,
    /// Optional 768-dimensional embedding vector.
    pub embedding: Option<Vec<f32>>,
    /// Structured JSON metadata.
    pub metadata: Option<serde_json::Value>,
}

/// Clean domain representation of a persisted team engineering lesson.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamLessonRecord {
    /// External UUID identifier (`team_lessons.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Optional owning team UUID.
    pub team_public_id: Option<Uuid>,
    /// Optional owning user UUID.
    pub owner_user_public_id: Option<Uuid>,
    /// Canonical repository root path (strictly intra-repo).
    #[serde(default)]
    pub workspace_path: String,
    /// Visibility scope code.
    pub scope_code: ScopeCode,
    /// Functional domain code.
    pub domain_code: DomainCode,
    /// Lesson category.
    pub lesson_kind: LessonKindCode,
    /// Short lesson title.
    pub title: String,
    /// Lesson guidance body.
    pub content: String,
    /// Classification tags.
    pub tags: Vec<String>,
    /// Related file paths.
    pub file_refs: Vec<String>,
    /// Number of times recalled.
    pub recall_count: i32,
    /// Distinct session count.
    pub session_count: i32,
    /// UUID of newer lesson that superseded this one, if deprecated.
    pub superseded_by_public_id: Option<Uuid>,
    /// Lifecycle status code.
    pub status_code: RecordStatus,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
    /// Last modification timestamp (UTC).
    pub updated_at: OffsetDateTime,
}

/// Input payload for creating a distilled or curated team lesson.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateTeamLessonInput {
    /// Visibility scope code (defaults to `Team`).
    pub scope_code: Option<ScopeCode>,
    /// Optional team UUID when `scope_code == Team`.
    pub team_public_id: Option<Uuid>,
    /// Canonical repository root path isolating team lessons per repo.
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// Functional domain code.
    pub domain_code: Option<DomainCode>,
    /// Lesson category.
    pub lesson_kind: Option<LessonKindCode>,
    /// Lesson title.
    pub title: String,
    /// Lesson guidance content.
    pub content: String,
    /// Classification tags.
    pub tags: Vec<String>,
    /// Related file references.
    pub file_refs: Vec<String>,
    /// Optional 768-dimensional embedding vector.
    pub embedding: Option<Vec<f32>>,
}

/// Outcome returned when inserting a preference, fact, or lesson with
/// semantic contradiction detection enabled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpsertMemoryOutcome<T> {
    /// Active persisted record.
    pub record: T,
    /// True when an identical active record already existed and was reused.
    pub deduplicated: bool,
    /// External UUIDs of prior active records marked `RecordStatus::Deprecated`.
    pub superseded_public_ids: Vec<Uuid>,
}

/// Clean domain representation of a knowledge-graph entity node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityRecord {
    /// External UUID identifier (`entities.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Optional owning team UUID.
    pub team_public_id: Option<Uuid>,
    /// Optional owning user UUID.
    pub owner_user_public_id: Option<Uuid>,
    /// Canonical repository root path isolating DEV graph entities per repo.
    #[serde(default)]
    pub workspace_path: String,
    /// Visibility scope code.
    pub scope_code: ScopeCode,
    /// Entity classification (e.g. `service`, `crate`, `module`, `decision`).
    pub kind: String,
    /// Entity display name.
    pub name: String,
    /// Short summary text.
    pub summary: String,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
    /// Last modification timestamp (UTC).
    pub updated_at: OffsetDateTime,
}

/// Input payload for creating a knowledge-graph entity node.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateEntityInput {
    /// Visibility scope code.
    pub scope_code: Option<ScopeCode>,
    /// Optional team UUID when `scope_code == Team`.
    pub team_public_id: Option<Uuid>,
    /// Canonical repository root path isolating DEV graph entities per repo.
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// Entity classification label.
    pub kind: String,
    /// Entity display name.
    pub name: String,
    /// Summary description.
    pub summary: String,
    /// Optional 768-dimensional embedding vector.
    pub embedding: Option<Vec<f32>>,
}

/// Clean domain representation of a knowledge-graph relationship edge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelationshipRecord {
    /// External UUID identifier (`relationships.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Canonical repository root path isolating DEV graph edges per repo.
    #[serde(default)]
    pub workspace_path: String,
    /// Visibility scope code.
    pub scope_code: ScopeCode,
    /// Source entity UUID.
    pub from_entity_public_id: Uuid,
    /// Target entity UUID.
    pub to_entity_public_id: Uuid,
    /// Relationship predicate label (e.g. `depends_on`, `enforces`).
    pub relation: String,
    /// Edge traversal weight.
    pub weight: f32,
    /// Lifecycle status code.
    pub status_code: RecordStatus,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
}

/// Input payload for creating a knowledge-graph relationship between two entities.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRelationshipInput {
    /// Visibility scope code.
    pub scope_code: Option<ScopeCode>,
    /// Optional team UUID when `scope_code == Team`.
    pub team_public_id: Option<Uuid>,
    /// Canonical repository root path isolating DEV graph edges per repo.
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// Source entity UUID.
    pub from_entity_public_id: Uuid,
    /// Target entity UUID.
    pub to_entity_public_id: Uuid,
    /// Relationship verb/label.
    pub relation: String,
    /// Optional edge weight (defaults to `1.0`).
    pub weight: Option<f32>,
}

/// Clean domain representation of a Kanban board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardRecord {
    /// External UUID identifier (`boards.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Workspace root path associated with this board.
    pub workspace_path: String,
    /// Human-readable board name.
    pub name: String,
    /// Optional GitHub `owner/repo` slug.
    pub repo: Option<String>,
    /// Optional GitHub organization login.
    pub gh_org: Option<String>,
    /// Optional linked GitHub Projects v2 number.
    pub gh_project_number: Option<i64>,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
    /// Last modification timestamp (UTC).
    pub updated_at: OffsetDateTime,
}

/// Input payload for creating a Kanban board.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateBoardInput {
    /// Workspace root path associated with this board.
    pub workspace_path: Option<String>,
    /// Human-readable board title.
    pub name: String,
    /// Optional GitHub `owner/repo` slug.
    pub repo: Option<String>,
    /// Optional GitHub organization login.
    pub gh_org: Option<String>,
    /// Optional GitHub Projects v2 number.
    pub gh_project_number: Option<i64>,
}

/// Clean domain representation of a Kanban task card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    /// External UUID identifier (`tasks.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Parent board UUID.
    pub board_public_id: Uuid,
    /// Task title.
    pub title: String,
    /// Task description markdown.
    pub description: String,
    /// Structured implementation plan markdown.
    pub plan: String,
    /// Workflow column status code.
    pub status_code: TaskStatusCode,
    /// Task priority code.
    pub priority_code: PriorityCode,
    /// Functional domain code (used for EA/TPM filtering).
    pub domain_code: DomainCode,
    /// Assigned agent/user identifier or `"unassigned"`.
    pub assigned_to: String,
    /// Active git branch linked to this task.
    pub branch: Option<String>,
    /// Workspace file paths touched while executing this task.
    pub touched_paths: Vec<String>,
    /// Remote GitHub Projects v2 item node ID.
    pub gh_item_id: Option<String>,
    /// Linked GitHub issue number if converted from draft.
    pub gh_issue_number: Option<i64>,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
    /// Last modification timestamp (UTC).
    pub updated_at: OffsetDateTime,
}

impl TaskRecord {
    /// Converts this task into the wire `assistant.v1.TaskRecord` message.
    pub fn to_proto(&self, workspace_id: &str) -> proto::TaskRecord {
        proto::TaskRecord {
            id: self.public_id.to_string(),
            tenant_id: self.tenant_public_id.to_string(),
            workspace_id: workspace_id.to_string(),
            title: self.title.clone(),
            description: self.description.clone(),
            task_status: self.status_code.as_i32(),
            priority_code: self.priority_code.as_i32(),
            domain_code: self.domain_code.as_i32(),
            assignee_user_id: self.assigned_to.clone(),
            tags: Vec::new(),
            linked_files: self.touched_paths.clone(),
            created_at_unix_ms: unix_ms(self.created_at),
            updated_at_unix_ms: unix_ms(self.updated_at),
        }
    }
}

/// Input payload for creating a Kanban task.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateTaskInput {
    /// Target parent board UUID.
    pub board_public_id: Uuid,
    /// Task title.
    pub title: String,
    /// Optional task description.
    pub description: Option<String>,
    /// Optional implementation plan.
    pub plan: Option<String>,
    /// Workflow status (defaults to `Todo`).
    pub status_code: Option<TaskStatusCode>,
    /// Task priority (defaults to `Medium`).
    pub priority_code: Option<PriorityCode>,
    /// Functional domain (defaults to `Ea`).
    pub domain_code: Option<DomainCode>,
    /// Assignee identifier (defaults to `"unassigned"`).
    pub assigned_to: Option<String>,
    /// Optional git branch name.
    pub branch: Option<String>,
    /// Optional initial touched file paths.
    pub touched_paths: Vec<String>,
    /// Optional GitHub Projects v2 item ID.
    pub gh_item_id: Option<String>,
    /// Optional GitHub issue number.
    pub gh_issue_number: Option<i64>,
}

/// Partial update payload for modifying an existing Kanban task.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateTaskInput {
    /// Updated title.
    pub title: Option<String>,
    /// Updated description.
    pub description: Option<String>,
    /// Updated implementation plan.
    pub plan: Option<String>,
    /// Updated workflow status.
    pub status_code: Option<TaskStatusCode>,
    /// Updated priority.
    pub priority_code: Option<PriorityCode>,
    /// Updated functional domain.
    pub domain_code: Option<DomainCode>,
    /// Updated assignee identifier.
    pub assigned_to: Option<String>,
    /// Updated git branch name.
    pub branch: Option<String>,
    /// Replacement list of touched file paths.
    pub touched_paths: Option<Vec<String>>,
}

/// Optional filter parameters for listing Kanban tasks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskFilter {
    /// Restrict to tasks belonging to a specific board UUID.
    pub board_public_id: Option<Uuid>,
    /// Restrict to tasks with a given status.
    pub status_code: Option<TaskStatusCode>,
    /// Restrict to tasks assigned to a specific identifier.
    pub assigned_to: Option<String>,
    /// Restrict to tasks in a specific domain.
    pub domain_code: Option<DomainCode>,
}

/// Payload used by `aa-sync` to upsert a remote GitHub Projects v2 item.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GithubTaskUpsert {
    /// Local board UUID.
    pub board_public_id: Uuid,
    /// GitHub Projects v2 item node ID.
    pub gh_item_id: String,
    /// Optional GitHub issue number.
    pub gh_issue_number: Option<i64>,
    /// Remote item title.
    pub title: String,
    /// Remote item body/description.
    pub description: String,
    /// Mapped task status.
    pub status_code: TaskStatusCode,
    /// Optional priority override.
    pub priority_code: Option<PriorityCode>,
    /// Optional assignee override.
    pub assigned_to: Option<String>,
}

/// Result returned by [`crate::ScopedDb::upsert_task_from_github`] indicating
/// whether the task was created or modified so sync callers emit live events only on change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubUpsertOutcome {
    /// Persisted task record after upsert.
    pub task: TaskRecord,
    /// True when the row was inserted or any tracked field changed.
    pub changed: bool,
}

/// Clean domain representation of a Kanban task note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskNoteRecord {
    /// External UUID identifier (`task_notes.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Parent task UUID.
    pub task_public_id: Uuid,
    /// Author label (agent or user UUID/slug).
    pub author: String,
    /// Note category code.
    pub kind_code: NoteKindCode,
    /// Note content body.
    pub content: String,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
}

/// Input payload for appending a note to a Kanban task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateTaskNoteInput {
    /// Target task UUID.
    pub task_public_id: Uuid,
    /// Author identifier.
    pub author: String,
    /// Optional note kind (defaults to `Handoff`).
    pub kind_code: Option<NoteKindCode>,
    /// Note markdown body.
    pub content: String,
}

/// Clean domain representation of an architectural/governance rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchRuleRecord {
    /// External UUID identifier (`arch_rules.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Optional owning team UUID.
    pub team_public_id: Option<Uuid>,
    /// Optional owning user UUID.
    pub owner_user_public_id: Option<Uuid>,
    /// Optional workspace identifier.
    pub workspace_id: String,
    /// Visibility scope code.
    pub scope_code: ScopeCode,
    /// Functional domain code.
    pub domain_code: DomainCode,
    /// Diagnostic severity code.
    pub severity_code: SeverityCode,
    /// Lifecycle status code.
    pub status_code: RecordStatus,
    /// Unique rule code (e.g. `PT-RUST-NO-UNWRAP`).
    pub code: String,
    /// Human-readable title.
    pub title: String,
    /// Detailed rationale and remediation description.
    pub description: String,
    /// File path glob pattern matched by `aa-guardrails`.
    pub pattern_glob: String,
    /// Regular expression pattern matched against file contents.
    pub match_expression: String,
    /// Whether matches block pre-stop/pre-tool hooks.
    pub blocking: bool,
    /// Classification tags.
    pub tags: Vec<String>,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
    /// Last modification timestamp (UTC).
    pub updated_at: OffsetDateTime,
}

impl ArchRuleRecord {
    /// Converts this database record into the wire `assistant.v1.RuleRecord`.
    pub fn to_proto(&self) -> proto::RuleRecord {
        proto::RuleRecord {
            id: self.public_id.to_string(),
            tenant_id: self.tenant_public_id.to_string(),
            team_id: self
                .team_public_id
                .map(|id| id.to_string())
                .unwrap_or_default(),
            workspace_id: self.workspace_id.clone(),
            code: self.code.clone(),
            title: self.title.clone(),
            description: self.description.clone(),
            pattern_glob: self.pattern_glob.clone(),
            match_expression: self.match_expression.clone(),
            scope_code: self.scope_code.as_i32(),
            domain_code: self.domain_code.as_i32(),
            severity_code: self.severity_code.as_i32(),
            status_code: self.status_code.as_i32(),
            blocking: self.blocking,
            tags: self.tags.clone(),
            updated_at_unix_ms: unix_ms(self.updated_at),
        }
    }
}

/// Input payload for creating an architectural rule.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateArchRuleInput {
    /// Visibility scope code (defaults to `Workspace`).
    pub scope_code: Option<ScopeCode>,
    /// Optional team UUID when `scope_code == Team`.
    pub team_public_id: Option<Uuid>,
    /// Workspace identifier (empty for tenant-wide rules).
    pub workspace_id: Option<String>,
    /// Functional domain code.
    pub domain_code: Option<DomainCode>,
    /// Diagnostic severity code.
    pub severity_code: Option<SeverityCode>,
    /// Unique rule code.
    pub code: String,
    /// Short rule title.
    pub title: String,
    /// Detailed explanation and fix guidance.
    pub description: String,
    /// Glob pattern targeting applicable files.
    pub pattern_glob: String,
    /// Regex matched against matching files.
    pub match_expression: String,
    /// Whether matches block hooks.
    pub blocking: bool,
    /// Classification tags.
    pub tags: Vec<String>,
    /// Optional 768-dimensional embedding vector.
    pub embedding: Option<Vec<f32>>,
}

/// Partial update payload for an architectural rule.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateArchRuleInput {
    /// Updated title.
    pub title: Option<String>,
    /// Updated description.
    pub description: Option<String>,
    /// Updated glob pattern.
    pub pattern_glob: Option<String>,
    /// Updated regex match expression.
    pub match_expression: Option<String>,
    /// Updated severity code.
    pub severity_code: Option<SeverityCode>,
    /// Updated lifecycle status.
    pub status_code: Option<RecordStatus>,
    /// Updated blocking toggle.
    pub blocking: Option<bool>,
    /// Replacement tag list.
    pub tags: Option<Vec<String>>,
}

/// Clean domain representation of a documentation staleness watch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocWatchRecord {
    /// External UUID identifier (`doc_watches.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Workspace path (empty for tenant-wide defaults).
    pub workspace_path: String,
    /// Watch title.
    pub title: String,
    /// Target documentation file path relative to workspace root.
    pub doc_path: String,
    /// Watched code glob patterns.
    pub watched_code_globs: Vec<String>,
    /// Expected section heading inside the target document.
    pub expected_section: String,
    /// Diagnostic severity code.
    pub severity_code: SeverityCode,
    /// Lifecycle status code.
    pub status_code: RecordStatus,
    /// Number of code touches since last doc verification.
    pub dirty_touches: i32,
    /// SHA-256 hex digest of last verified doc contents.
    pub last_doc_hash: String,
    /// SHA-256 hex digest of last touched watched code file.
    pub last_code_hash: String,
    /// Timestamp of last clean documentation verification.
    pub last_verified_at: Option<OffsetDateTime>,
    /// Last modification timestamp (UTC).
    pub updated_at: OffsetDateTime,
}

impl DocWatchRecord {
    /// Converts this record into the wire `assistant.v1.DocWatch` message.
    pub fn to_proto(&self) -> proto::DocWatch {
        proto::DocWatch {
            id: self.public_id.to_string(),
            tenant_id: self.tenant_public_id.to_string(),
            workspace_id: self.workspace_path.clone(),
            title: self.title.clone(),
            doc_path: self.doc_path.clone(),
            watched_code_globs: self.watched_code_globs.clone(),
            expected_section: self.expected_section.clone(),
            severity_code: self.severity_code.as_i32(),
            status_code: self.status_code.as_i32(),
            last_doc_hash: self.last_doc_hash.clone(),
            last_code_hash: self.last_code_hash.clone(),
            is_stale: self.dirty_touches > 0,
            last_verified_unix_ms: self.last_verified_at.map(unix_ms).unwrap_or(0),
        }
    }
}

/// Input payload for creating or updating a documentation watch.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpsertDocWatchInput {
    /// Workspace root path (empty for tenant-wide default).
    pub workspace_path: Option<String>,
    /// Human-readable title.
    pub title: String,
    /// Documentation path relative to workspace.
    pub doc_path: String,
    /// Code path globs watched for parity changes.
    pub watched_code_globs: Vec<String>,
    /// Expected Markdown heading or section anchor.
    pub expected_section: String,
    /// Alert severity code.
    pub severity_code: Option<SeverityCode>,
}

/// Clean domain representation of a distilled `SKILL.md` package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageRecord {
    /// External UUID identifier (`packages.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Optional owning team UUID.
    pub team_public_id: Option<Uuid>,
    /// Optional owning user UUID.
    pub owner_user_public_id: Option<Uuid>,
    /// Workspace path.
    pub workspace_path: String,
    /// Unique package slug within `(tenant, workspace, version)`.
    pub slug: String,
    /// Human-readable package name.
    pub name: String,
    /// Semantic version string.
    pub version: String,
    /// Short summary description.
    pub summary: String,
    /// Distilled `SKILL.md` markdown instructions.
    pub instructions_markdown: String,
    /// Visibility scope code.
    pub scope_code: ScopeCode,
    /// Functional domain code.
    pub domain_code: DomainCode,
    /// Package publication lifecycle status.
    pub package_status: PackageStatusCode,
    /// Trigger file globs activating this skill package.
    pub trigger_globs: Vec<String>,
    /// UUIDs of source memories distilled into this package.
    pub source_memory_ids: Vec<String>,
    /// UUIDs or codes of related architectural rules.
    pub rule_ids: Vec<String>,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
    /// Last modification timestamp (UTC).
    pub updated_at: OffsetDateTime,
}

impl PackageRecord {
    /// Converts this record into the wire `assistant.v1.SkillPackage` message.
    pub fn to_proto(&self) -> proto::SkillPackage {
        proto::SkillPackage {
            id: self.public_id.to_string(),
            tenant_id: self.tenant_public_id.to_string(),
            team_id: self
                .team_public_id
                .map(|id| id.to_string())
                .unwrap_or_default(),
            workspace_id: self.workspace_path.clone(),
            slug: self.slug.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            summary: self.summary.clone(),
            instructions_markdown: self.instructions_markdown.clone(),
            scope_code: self.scope_code.as_i32(),
            domain_code: self.domain_code.as_i32(),
            package_status: self.package_status.as_i32(),
            trigger_globs: self.trigger_globs.clone(),
            source_memory_ids: self.source_memory_ids.clone(),
            rule_ids: self.rule_ids.clone(),
            created_at_unix_ms: unix_ms(self.created_at),
            updated_at_unix_ms: unix_ms(self.updated_at),
        }
    }
}

/// Input payload for creating a distilled skill package.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreatePackageInput {
    /// Visibility scope code (defaults to `Team`).
    pub scope_code: Option<ScopeCode>,
    /// Optional team UUID when `scope_code == Team`.
    pub team_public_id: Option<Uuid>,
    /// Functional domain code.
    pub domain_code: Option<DomainCode>,
    /// Workspace path.
    pub workspace_path: Option<String>,
    /// Package slug.
    pub slug: String,
    /// Package display name.
    pub name: String,
    /// Package semantic version.
    pub version: Option<String>,
    /// Short summary.
    pub summary: String,
    /// Full `SKILL.md` instructions markdown.
    pub instructions_markdown: String,
    /// File trigger globs.
    pub trigger_globs: Vec<String>,
    /// Source memory UUID strings.
    pub source_memory_ids: Vec<String>,
    /// Associated rule UUID strings.
    pub rule_ids: Vec<String>,
}

/// Clean domain representation of a cross-pane/cross-session handoff package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffRecord {
    /// External UUID identifier (`handoffs.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Optional owning team UUID.
    pub team_public_id: Option<Uuid>,
    /// Optional owning user UUID.
    pub owner_user_public_id: Option<Uuid>,
    /// Visibility scope code.
    pub scope_code: ScopeCode,
    /// Workspace root path.
    pub workspace_path: String,
    /// Originating session identifier.
    pub from_session_id: String,
    /// Target session identifier, if known.
    pub to_session_id: String,
    /// Originating pane identifier.
    pub from_pane_id: String,
    /// Target pane identifier, if known.
    pub to_pane_id: String,
    /// Originating coding harness kind.
    pub from_harness: HarnessKind,
    /// Target coding harness kind.
    pub to_harness: HarnessKind,
    /// Lifecycle status code (`Active`, `Archived`, etc.).
    pub status_code: RecordStatus,
    /// Short handoff title.
    pub title: String,
    /// Structured handoff summary.
    pub summary: String,
    /// Open or modified files carried into the next session.
    pub open_files: Vec<String>,
    /// Ordered next action steps.
    pub next_steps: Vec<String>,
    /// Unresolved blocker notes.
    pub blocker_notes: Vec<String>,
    /// Referenced task UUIDs.
    pub task_ids: Vec<String>,
    /// Referenced memory UUIDs.
    pub memory_ids: Vec<String>,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
    /// Optional expiration timestamp (UTC).
    pub expires_at: Option<OffsetDateTime>,
}

impl HandoffRecord {
    /// Converts this record into the wire `assistant.v1.HandoffRecord` message.
    pub fn to_proto(&self) -> proto::HandoffRecord {
        proto::HandoffRecord {
            id: self.public_id.to_string(),
            tenant_id: self.tenant_public_id.to_string(),
            team_id: self
                .team_public_id
                .map(|id| id.to_string())
                .unwrap_or_default(),
            workspace_id: self.workspace_path.clone(),
            from_session_id: self.from_session_id.clone(),
            to_session_id: self.to_session_id.clone(),
            from_pane_id: self.from_pane_id.clone(),
            to_pane_id: self.to_pane_id.clone(),
            from_harness: self.from_harness.as_i32(),
            to_harness: self.to_harness.as_i32(),
            status_code: self.status_code.as_i32(),
            title: self.title.clone(),
            summary: self.summary.clone(),
            open_files: self.open_files.clone(),
            next_steps: self.next_steps.clone(),
            blocker_notes: self.blocker_notes.clone(),
            task_ids: self.task_ids.clone(),
            memory_ids: self.memory_ids.clone(),
            created_at_unix_ms: unix_ms(self.created_at),
            expires_at_unix_ms: self.expires_at.map(unix_ms).unwrap_or(0),
        }
    }
}

/// Input payload for creating a cross-pane or cross-session handoff.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateHandoffInput {
    /// Visibility scope code (defaults to `Workspace`).
    pub scope_code: Option<ScopeCode>,
    /// Optional team UUID when `scope_code == Team`.
    pub team_public_id: Option<Uuid>,
    /// Workspace root path.
    pub workspace_path: Option<String>,
    /// Source session identifier.
    pub from_session_id: String,
    /// Optional target session identifier.
    pub to_session_id: Option<String>,
    /// Source pane identifier.
    pub from_pane_id: Option<String>,
    /// Target pane identifier.
    pub to_pane_id: Option<String>,
    /// Source coding harness kind.
    pub from_harness: Option<HarnessKind>,
    /// Target coding harness kind.
    pub to_harness: Option<HarnessKind>,
    /// Handoff title.
    pub title: String,
    /// Handoff summary.
    pub summary: String,
    /// Open or active file paths.
    pub open_files: Vec<String>,
    /// Remaining next steps.
    pub next_steps: Vec<String>,
    /// Known blocker notes.
    pub blocker_notes: Vec<String>,
    /// Referenced task UUIDs.
    pub task_ids: Vec<String>,
    /// Referenced memory UUIDs.
    pub memory_ids: Vec<String>,
    /// Optional expiration timestamp.
    pub expires_at: Option<OffsetDateTime>,
}

/// Clean domain representation of a candidate rule proposal awaiting review.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleProposalRecord {
    /// External UUID identifier (`rule_proposals.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Optional owning team UUID.
    pub team_public_id: Option<Uuid>,
    /// Optional owning user UUID.
    pub owner_user_public_id: Option<Uuid>,
    /// Visibility scope code.
    pub scope_code: ScopeCode,
    /// Workspace root path.
    pub workspace_path: String,
    /// Proposal title.
    pub title: String,
    /// Rationale explaining why this rule should be enforced.
    pub rationale: String,
    /// Proposed rule code.
    pub proposed_rule_code: String,
    /// Proposed glob pattern.
    pub proposed_pattern_glob: String,
    /// Proposed regex expression.
    pub proposed_match_expression: String,
    /// Source lesson category.
    pub lesson_kind: LessonKindCode,
    /// Proposed enforcement severity.
    pub severity_code: SeverityCode,
    /// Proposal review lifecycle state.
    pub proposal_status: ProposalStatusCode,
    /// Source memory UUID strings.
    pub source_memory_ids: Vec<String>,
    /// Distillation confidence score in `[0.0, 1.0]`.
    pub confidence: f32,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
}

impl RuleProposalRecord {
    /// Converts this record into the wire `assistant.v1.RuleProposal` message.
    pub fn to_proto(&self) -> proto::RuleProposal {
        proto::RuleProposal {
            id: self.public_id.to_string(),
            tenant_id: self.tenant_public_id.to_string(),
            workspace_id: self.workspace_path.clone(),
            title: self.title.clone(),
            rationale: self.rationale.clone(),
            proposed_rule_code: self.proposed_rule_code.clone(),
            proposed_pattern_glob: self.proposed_pattern_glob.clone(),
            proposed_match_expression: self.proposed_match_expression.clone(),
            lesson_kind: self.lesson_kind.as_i32(),
            severity_code: self.severity_code.as_i32(),
            proposal_status: self.proposal_status.as_i32(),
            source_memory_ids: self.source_memory_ids.clone(),
            confidence: f64::from(self.confidence),
            created_at_unix_ms: unix_ms(self.created_at),
        }
    }
}

/// Input payload for creating a distilled rule proposal.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateRuleProposalInput {
    /// Visibility scope code (defaults to `Workspace`).
    pub scope_code: Option<ScopeCode>,
    /// Optional team UUID when `scope_code == Team`.
    pub team_public_id: Option<Uuid>,
    /// Workspace root path.
    pub workspace_path: Option<String>,
    /// Proposal title.
    pub title: String,
    /// Proposal rationale.
    pub rationale: String,
    /// Proposed rule code.
    pub proposed_rule_code: String,
    /// Proposed glob pattern.
    pub proposed_pattern_glob: String,
    /// Proposed regex expression.
    pub proposed_match_expression: String,
    /// Source lesson kind.
    pub lesson_kind: Option<LessonKindCode>,
    /// Proposed severity.
    pub severity_code: Option<SeverityCode>,
    /// Corroborating source memory UUIDs.
    pub source_memory_ids: Vec<String>,
    /// Distillation confidence in `[0.0, 1.0]`.
    pub confidence: f32,
}

/// Parameters controlling [`crate::ScopedDb::hybrid_recall`].
#[derive(Debug, Clone)]
pub struct HybridRecallQuery {
    /// Natural-language query string used for PostgreSQL `ts_rank_cd` FTS and entity matching.
    pub query_text: String,
    /// Optional 768-dimensional query vector used for `pgvector` HNSW cosine ranking.
    pub query_embedding: Option<Vec<f32>>,
    /// Independent EA and TPM operational mode toggles.
    pub modes: ModesConfig,
    /// Optional workspace path filter enforcing strict cross-repo isolation.
    pub workspace_path: Option<String>,
    /// Optional calling session ID for unicast handoff matching.
    pub session_id: Option<String>,
    /// Optional calling pane ID for unicast handoff matching.
    pub pane_id: Option<String>,
    /// Optional visibility scope filter.
    pub scope_filter: Option<ScopeCode>,
    /// Optional functional domain filter.
    pub domain_filter: Option<DomainCode>,
    /// Maximum ranked memories returned (defaults to `20`).
    pub limit: usize,
    /// Maximum recursive graph traversal depth (`1` or `2`, clamped to `2`).
    pub max_graph_hops: u8,
}

impl Default for HybridRecallQuery {
    fn default() -> Self {
        Self {
            query_text: String::new(),
            query_embedding: None,
            modes: ModesConfig::default(),
            workspace_path: None,
            session_id: None,
            pane_id: None,
            scope_filter: None,
            domain_filter: None,
            limit: 20,
            max_graph_hops: 2,
        }
    }
}

/// Ranked memory hit fused via Reciprocal Rank Fusion (`k = 60`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecalledMemory {
    /// External UUID identifier.
    pub public_id: Uuid,
    /// Source table discriminator.
    pub kind: MemoryKind,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Visibility scope code.
    pub scope_code: ScopeCode,
    /// Functional domain code.
    pub domain_code: DomainCode,
    /// Lifecycle status code.
    pub status_code: RecordStatus,
    /// Lesson kind when `kind == TeamLesson` (defaults to `Convention`).
    pub lesson_kind: LessonKindCode,
    /// Item title.
    pub title: String,
    /// Item content or rule description.
    pub content: String,
    /// Associated tags.
    pub tags: Vec<String>,
    /// Referenced workspace files.
    pub file_refs: Vec<String>,
    /// Historical recall count.
    pub recall_count: u32,
    /// Combined RRF score (`1/(60+vec_rank) + 1/(60+fts_rank)`).
    pub rrf_score: f64,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
    /// Last modification timestamp (UTC).
    pub updated_at: OffsetDateTime,
}

impl RecalledMemory {
    /// Converts this hit into the wire `assistant.v1.MemoryRecord` message.
    pub fn to_proto(&self) -> proto::MemoryRecord {
        proto::MemoryRecord {
            id: self.public_id.to_string(),
            tenant_id: self.tenant_public_id.to_string(),
            team_id: String::new(),
            workspace_id: String::new(),
            user_id: String::new(),
            scope_code: self.scope_code.as_i32(),
            domain_code: self.domain_code.as_i32(),
            status_code: self.status_code.as_i32(),
            lesson_kind: self.lesson_kind.as_i32(),
            title: self.title.clone(),
            content: self.content.clone(),
            tags: self.tags.clone(),
            file_refs: self.file_refs.clone(),
            relevance_score: self.rrf_score,
            recall_count: self.recall_count,
            created_at_unix_ms: unix_ms(self.created_at),
            updated_at_unix_ms: unix_ms(self.updated_at),
            sanitized: self.scope_code != ScopeCode::User && self.scope_code != ScopeCode::Session,
        }
    }
}

/// Knowledge-graph edge discovered during 1-2 hop tenant- and scope-filtered traversal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphEdgeHit {
    /// Source entity UUID.
    pub from_entity_public_id: Uuid,
    /// Source entity kind.
    pub from_kind: String,
    /// Source entity name.
    pub from_name: String,
    /// Target entity UUID.
    pub to_entity_public_id: Uuid,
    /// Target entity kind.
    pub to_kind: String,
    /// Target entity name.
    pub to_name: String,
    /// Relationship predicate label.
    pub relation: String,
    /// Edge weight.
    pub weight: f32,
    /// Hop distance from seed entity (`1` or `2`).
    pub hop: i32,
}

/// Aggregated result returned by [`crate::ScopedDb::hybrid_recall`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HybridRecallResult {
    /// Ranked RRF (`k = 60`) memories across active tables allowed by `modes`.
    pub memories: Vec<RecalledMemory>,
    /// 1-2 hop knowledge-graph edges matching query entities.
    pub graph_edges: Vec<GraphEdgeHit>,
    /// Active non-expired handoffs (populated when `modes.ea == true`).
    pub pending_handoffs: Vec<HandoffRecord>,
    /// Open Kanban tasks matching active EA/TPM mode domains.
    pub open_tasks: Vec<TaskRecord>,
    /// Active matching architectural rules (populated when `modes.tpm == true`).
    pub active_rules: Vec<ArchRuleRecord>,
}

/// Intra-repo forum topic record strictly scoped by `workspace_path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForumTopicRecord {
    /// External UUID identifier (`forum_topics.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Optional linked Kanban board UUID.
    pub board_public_id: Option<Uuid>,
    /// Canonical repository root path owning this topic.
    pub workspace_path: String,
    /// Stable per-repo topic slug (e.g. `"swarm"`, `"general"`, `"architecture"`).
    pub slug: String,
    /// Topic display title.
    pub title: String,
    /// Topic description.
    pub description: String,
    /// Record lifecycle status code.
    pub status_code: RecordStatus,
    /// Pinned topics sort first and signal operator emphasis.
    pub pinned: bool,
    /// Creator identifier (session/agent/operator label).
    pub created_by: String,
    /// Linked Kanban task UUIDs.
    pub linked_task_ids: Vec<String>,
    /// Linked memory UUIDs.
    pub linked_memory_ids: Vec<String>,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
    /// Last activity timestamp (UTC).
    pub updated_at: OffsetDateTime,
}

/// Input payload for creating or updating an intra-repo forum topic.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpsertForumTopicInput {
    /// Optional linked Kanban board UUID.
    pub board_public_id: Option<Uuid>,
    /// Required canonical repository root path.
    pub workspace_path: String,
    /// Stable per-repo slug.
    pub slug: String,
    /// Topic display title.
    pub title: String,
    /// Topic description.
    pub description: String,
    /// Whether this topic is pinned.
    pub pinned: bool,
    /// Creator identifier.
    pub created_by: String,
    /// Linked task UUIDs.
    pub linked_task_ids: Vec<String>,
    /// Linked memory UUIDs.
    pub linked_memory_ids: Vec<String>,
}

/// Intra-repo forum post record visible to repo agents and operators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForumPostRecord {
    /// External UUID identifier (`forum_posts.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Parent forum topic UUID.
    pub topic_public_id: Uuid,
    /// Parent topic slug.
    pub topic_slug: String,
    /// Parent topic title.
    pub topic_title: String,
    /// Canonical repository root path owning this post.
    pub workspace_path: String,
    /// Author category code (`agent`, `subagent`, `operator`, `system`).
    pub author_kind: aa_protocol::enums::AuthorKindCode,
    /// Author identifier (agent/subagent/operator ID).
    pub author_id: String,
    /// Originating coding harness kind.
    pub harness_kind: HarnessKind,
    /// Semantic post category code.
    pub post_kind: aa_protocol::enums::ForumPostKindCode,
    /// Post content body.
    pub body: String,
    /// Referenced workspace file paths.
    pub file_refs: Vec<String>,
    /// Referenced task UUIDs.
    pub task_ids: Vec<String>,
    /// Referenced memory UUIDs.
    pub memory_ids: Vec<String>,
    /// Pinned posts (e.g. operator directives) surface first in hook recall.
    pub pinned: bool,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
}

/// Input payload for publishing a post to an intra-repo forum topic.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateForumPostInput {
    /// Optional explicit topic UUID (must belong to `workspace_path`).
    pub topic_public_id: Option<Uuid>,
    /// Optional topic slug (auto-upserted in `workspace_path` when `topic_public_id` is `None`).
    pub topic_slug: Option<String>,
    /// Optional title used when auto-creating a topic by slug.
    pub topic_title: Option<String>,
    /// Required canonical repository root path.
    pub workspace_path: String,
    /// Author category code (defaults to `Agent`).
    pub author_kind: Option<aa_protocol::enums::AuthorKindCode>,
    /// Author identifier.
    pub author_id: String,
    /// Originating harness kind.
    pub harness_kind: Option<HarnessKind>,
    /// Semantic post category code (defaults to `Update`).
    pub post_kind: Option<aa_protocol::enums::ForumPostKindCode>,
    /// Post body text.
    pub body: String,
    /// Referenced workspace file paths.
    pub file_refs: Vec<String>,
    /// Referenced task UUIDs.
    pub task_ids: Vec<String>,
    /// Referenced memory UUIDs.
    pub memory_ids: Vec<String>,
    /// Whether this post is pinned.
    pub pinned: bool,
}

/// Unicast Direct Message (DM) record permitted both intra-repo and inter-repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectMessageRecord {
    /// External UUID identifier (`direct_messages.public_id`).
    pub public_id: Uuid,
    /// Tenant UUID boundary.
    pub tenant_public_id: Uuid,
    /// Sender session ID.
    pub from_session_id: String,
    /// Sender pane ID.
    pub from_pane_id: String,
    /// Sender canonical workspace path (empty when sent by operator).
    pub from_workspace_path: String,
    /// Sender harness kind.
    pub from_harness: HarnessKind,
    /// Sender author category code.
    pub author_kind: aa_protocol::enums::AuthorKindCode,
    /// Target session ID (unicast).
    pub to_session_id: String,
    /// Target pane ID (unicast).
    pub to_pane_id: String,
    /// Optional target canonical workspace path.
    pub to_workspace_path: String,
    /// Short subject line.
    pub subject: String,
    /// Message body (sanitized when non-operator cross-repo).
    pub body: String,
    /// Lifecycle status (`Active` = unread, `Archived` = acknowledged/read).
    pub status_code: RecordStatus,
    /// `true` when sender and recipient belong to different repositories.
    pub cross_repo: bool,
    /// Creation timestamp (UTC).
    pub created_at: OffsetDateTime,
    /// Read/acknowledged timestamp (UTC).
    pub read_at: Option<OffsetDateTime>,
}

/// Input payload for sending a unicast Direct Message.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SendDirectMessageInput {
    /// Sender session ID.
    pub from_session_id: String,
    /// Optional sender pane ID.
    pub from_pane_id: Option<String>,
    /// Optional sender canonical workspace path.
    pub from_workspace_path: Option<String>,
    /// Optional sender harness kind.
    pub from_harness: Option<HarnessKind>,
    /// Optional sender author kind (defaults to `Agent`).
    pub author_kind: Option<aa_protocol::enums::AuthorKindCode>,
    /// Optional target session ID (at least one of `to_session_id` or `to_pane_id` is required).
    pub to_session_id: Option<String>,
    /// Optional target pane ID (at least one of `to_session_id` or `to_pane_id` is required).
    pub to_pane_id: Option<String>,
    /// Optional target canonical workspace path.
    pub to_workspace_path: Option<String>,
    /// Optional subject line.
    pub subject: String,
    /// Required message body.
    pub body: String,
}
