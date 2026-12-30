//! Serialization DTOs for the WebUI REST/WS API and protobuf wire mappers.

use aa_db::{
    ArchRuleRecord, BoardRecord, DocWatchRecord, GraphEdgeHit, HandoffRecord, PackageRecord,
    RecalledMemory, RuleProposalRecord, TaskNoteRecord, TaskRecord,
};
use aa_distiller::{DistillationReport, completed_at_unix_ms};
use aa_protocol::enums::{
    DomainCode, HarnessKind, LessonKindCode, NoteKindCode, PackageStatusCode, PriorityCode,
    ProposalStatusCode, RecordStatus, ScopeCode, SeverityCode, TaskStatusCode,
};
use aa_protocol::proto;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::panes::PaneSnapshot;

/// Formats an `OffsetDateTime` as RFC-3339 string.
pub fn format_rfc3339(ts: OffsetDateTime) -> String {
    ts.format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

/// Converts an `OffsetDateTime` to Unix epoch milliseconds.
pub fn unix_ms(ts: OffsetDateTime) -> i64 {
    aa_db::models::unix_ms(ts)
}

/// Formats `TaskStatusCode` as lowercase WebUI status slug.
pub fn task_status_slug(code: TaskStatusCode) -> &'static str {
    match code {
        TaskStatusCode::Backlog => "backlog",
        TaskStatusCode::Todo => "todo",
        TaskStatusCode::InProgress => "in_progress",
        TaskStatusCode::Blocked => "blocked",
        TaskStatusCode::InReview => "review",
        TaskStatusCode::Done | TaskStatusCode::Cancelled => "done",
    }
}

/// Parses a WebUI or API task status string into `TaskStatusCode`.
pub fn parse_task_status(raw: &str) -> Option<TaskStatusCode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "backlog" => Some(TaskStatusCode::Backlog),
        "todo" | "to_do" => Some(TaskStatusCode::Todo),
        "in_progress" | "in-progress" | "active" => Some(TaskStatusCode::InProgress),
        "blocked" => Some(TaskStatusCode::Blocked),
        "review" | "in_review" | "in-review" => Some(TaskStatusCode::InReview),
        "done" | "completed" => Some(TaskStatusCode::Done),
        "cancelled" | "canceled" => Some(TaskStatusCode::Cancelled),
        _ => None,
    }
}

/// Formats `PriorityCode` as lowercase WebUI priority string.
pub fn priority_slug(code: PriorityCode) -> &'static str {
    code.as_str()
}

/// Parses a priority label string into `PriorityCode`.
pub fn parse_priority(raw: &str) -> Option<PriorityCode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "critical" | "p0" => Some(PriorityCode::Critical),
        "high" | "p1" => Some(PriorityCode::High),
        "medium" | "normal" | "p2" => Some(PriorityCode::Medium),
        "low" | "p3" => Some(PriorityCode::Low),
        _ => None,
    }
}

/// Formats `NoteKindCode` as WebUI note kind slug.
pub fn note_kind_slug(code: NoteKindCode) -> &'static str {
    match code {
        NoteKindCode::Handoff => "handoff",
        NoteKindCode::Decision => "plan",
        NoteKindCode::Warning => "blocker",
        NoteKindCode::Meeting => "review",
        NoteKindCode::Context | NoteKindCode::Reference => "note",
    }
}

/// Parses a WebUI note kind string into `NoteKindCode`.
pub fn parse_note_kind(raw: &str) -> Option<NoteKindCode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "handoff" => Some(NoteKindCode::Handoff),
        "plan" | "decision" => Some(NoteKindCode::Decision),
        "blocker" | "warning" => Some(NoteKindCode::Warning),
        "review" | "meeting" => Some(NoteKindCode::Meeting),
        "note" | "context" => Some(NoteKindCode::Context),
        "reference" => Some(NoteKindCode::Reference),
        _ => None,
    }
}

/// Formats `ScopeCode` as lowercase slug.
pub fn scope_slug(code: ScopeCode) -> &'static str {
    code.as_str()
}

/// Parses a scope string into `ScopeCode`.
pub fn parse_scope(raw: &str) -> Option<ScopeCode> {
    raw.trim().parse().ok()
}

/// Formats `DomainCode` as lowercase slug.
pub fn domain_slug(code: DomainCode) -> &'static str {
    code.as_str()
}

/// Parses a domain string into `DomainCode`.
pub fn parse_domain(raw: &str) -> Option<DomainCode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "shared" | "both" => Some(DomainCode::General),
        other => other.parse().ok(),
    }
}

/// Formats `SeverityCode` as lowercase WebUI severity string (`error`, `warning`, `info`).
pub fn severity_slug(code: SeverityCode) -> &'static str {
    match code {
        SeverityCode::Critical | SeverityCode::Error => "error",
        SeverityCode::Warning => "warning",
        SeverityCode::Info | SeverityCode::Hint => "info",
    }
}

/// Parses a severity string into `SeverityCode`.
pub fn parse_severity(raw: &str) -> Option<SeverityCode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "critical" => Some(SeverityCode::Critical),
        "error" | "blocking" => Some(SeverityCode::Error),
        "warning" | "warn" => Some(SeverityCode::Warning),
        "info" => Some(SeverityCode::Info),
        "hint" => Some(SeverityCode::Hint),
        _ => None,
    }
}

/// Formats `PackageStatusCode` as WebUI package status string (`candidate`, `approved`, `dismissed`).
pub fn package_status_slug(code: PackageStatusCode) -> &'static str {
    match code {
        PackageStatusCode::Candidate | PackageStatusCode::Staging => "candidate",
        PackageStatusCode::Published => "approved",
        PackageStatusCode::Deprecated | PackageStatusCode::Revoked => "dismissed",
    }
}

/// Formats `ProposalStatusCode` as lowercase status string.
pub fn proposal_status_slug(code: ProposalStatusCode) -> &'static str {
    code.as_str()
}

/// Formats `LessonKindCode` (and `"worked_well"` tag) as lowercase WebUI lesson kind string.
pub fn lesson_kind_slug(code: LessonKindCode, tags: &[String]) -> &'static str {
    if tags.iter().any(|t| t == "worked_well") {
        return "worked_well";
    }
    code.as_str()
}

/// Parses WebUI lesson kind string into `(LessonKindCode, optional extra tag)`.
pub fn parse_lesson_kind_with_tag(raw: &str) -> Option<(LessonKindCode, Option<&'static str>)> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "worked_well" | "worked-well" => Some((LessonKindCode::Convention, Some("worked_well"))),
        "anti_pattern" | "anti-pattern" => Some((LessonKindCode::AntiPattern, None)),
        "debugging" | "debug" => Some((LessonKindCode::Debugging, None)),
        "architecture" | "arch" => Some((LessonKindCode::Architecture, None)),
        "security" => Some((LessonKindCode::Security, None)),
        "convention" => Some((LessonKindCode::Convention, None)),
        "workflow" => Some((LessonKindCode::Workflow, None)),
        "preference" => Some((LessonKindCode::Preference, None)),
        _ => None,
    }
}

/// Formats `HarnessKind` into human-readable display string.
pub fn harness_slug(code: HarnessKind) -> &'static str {
    match code {
        HarnessKind::ClaudeCode => "claude",
        HarnessKind::GeminiCli => "gemini",
        HarnessKind::Codex => "codex",
        HarnessKind::OpenCode => "opencode",
        HarnessKind::Cursor => "cursor",
        HarnessKind::Windsurf => "windsurf",
        HarnessKind::Zed => "zed",
        HarnessKind::VsCode => "vscode",
        HarnessKind::GenericMcp => "cli",
    }
}

/// Parses a string harness identifier (including `orca` alias) into `HarnessKind`.
pub fn parse_harness_name(raw: &str) -> Option<HarnessKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude_code" | "claude-code" => Some(HarnessKind::ClaudeCode),
        "gemini" | "gemini_cli" | "gemini-cli" => Some(HarnessKind::GeminiCli),
        "codex" => Some(HarnessKind::Codex),
        "opencode" => Some(HarnessKind::OpenCode),
        "cursor" => Some(HarnessKind::Cursor),
        "windsurf" => Some(HarnessKind::Windsurf),
        "zed" => Some(HarnessKind::Zed),
        "vscode" | "vs_code" | "vs-code" => Some(HarnessKind::VsCode),
        "orca" | "cli" | "manual" | "manual_cli" | "generic_mcp" => Some(HarnessKind::GenericMcp),
        _ => None,
    }
}

/// WebUI DTO for Kanban boards.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardDto {
    /// Board public UUID.
    pub id: Uuid,
    /// Board display name.
    pub name: String,
    /// Associated local workspace directory path.
    pub workspace_path: String,
    /// Optional `owner/repo` slug.
    pub repo: Option<String>,
    /// Optional GitHub organization login.
    pub gh_org: Option<String>,
    /// Optional GitHub Projects v2 board number.
    pub gh_project_number: Option<i64>,
    /// RFC-3339 creation timestamp.
    pub created_at: String,
    /// RFC-3339 last update timestamp.
    pub updated_at: String,
}

impl From<&BoardRecord> for BoardDto {
    fn from(b: &BoardRecord) -> Self {
        Self {
            id: b.public_id,
            name: b.name.clone(),
            workspace_path: b.workspace_path.clone(),
            repo: b.repo.clone(),
            gh_org: b.gh_org.clone(),
            gh_project_number: b.gh_project_number,
            created_at: format_rfc3339(b.created_at),
            updated_at: format_rfc3339(b.updated_at),
        }
    }
}

/// WebUI DTO for Kanban tasks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskDto {
    /// Task public UUID.
    pub id: Uuid,
    /// Parent board public UUID.
    pub board_id: Uuid,
    /// Short task title.
    pub title: String,
    /// Detailed markdown description.
    pub description: String,
    /// Optional implementation plan markdown.
    pub plan: String,
    /// Lowercase task column (`backlog`, `todo`, `in_progress`, `review`, `done`).
    pub status: String,
    /// Numeric status code.
    pub status_code: i16,
    /// Lowercase priority string (`critical`, `high`, `medium`, `low`).
    pub priority: String,
    /// Numeric priority code.
    pub priority_code: i16,
    /// Assignee label (user or harness identifier).
    pub assigned_to: Option<String>,
    /// Active git branch linked to this task.
    pub branch: Option<String>,
    /// Files touched during work on this task.
    pub touched_paths: Vec<String>,
    /// Linked reference files (mirrors `touched_paths` for UI compatibility).
    pub linked_files: Vec<String>,
    /// Optional GitHub Projects v2 item ID.
    pub gh_item_id: Option<String>,
    /// Optional linked GitHub issue number.
    pub gh_issue_number: Option<i64>,
    /// Elapsed whole seconds since a `done`/`cancelled` task entered completion.
    pub completed_age_secs: Option<i64>,
    /// Remaining whole seconds before a `done`/`cancelled` task ages off (`None` when not done or retention disabled).
    pub expires_in_secs: Option<i64>,
    /// RFC-3339 creation timestamp.
    pub created_at: String,
    /// RFC-3339 last update timestamp.
    pub updated_at: String,
}

impl TaskDto {
    /// Builds a [`TaskDto`] computing `completed_age_secs` and `expires_in_secs` relative to `now`.
    pub fn from_record_with_retention(
        t: &TaskRecord,
        now: OffsetDateTime,
        done_retention_secs: u64,
    ) -> Self {
        let (completed_age_secs, expires_in_secs) = if task_status_slug(t.status_code) == "done" {
            let age = (now - t.updated_at).whole_seconds().max(0);
            let expires = if done_retention_secs == 0 {
                None
            } else {
                let retention = i64::try_from(done_retention_secs).unwrap_or(i64::MAX);
                Some(retention.saturating_sub(age).max(0))
            };
            (Some(age), expires)
        } else {
            (None, None)
        };

        Self {
            id: t.public_id,
            board_id: t.board_public_id,
            title: t.title.clone(),
            description: t.description.clone(),
            plan: t.plan.clone(),
            status: task_status_slug(t.status_code).to_string(),
            status_code: t.status_code.as_i16(),
            priority: priority_slug(t.priority_code).to_string(),
            priority_code: t.priority_code.as_i16(),
            assigned_to: (!t.assigned_to.trim().is_empty() && t.assigned_to != "unassigned")
                .then(|| t.assigned_to.clone()),
            branch: t.branch.clone(),
            touched_paths: t.touched_paths.clone(),
            linked_files: t.touched_paths.clone(),
            gh_item_id: t.gh_item_id.clone(),
            gh_issue_number: t.gh_issue_number,
            completed_age_secs,
            expires_in_secs,
            created_at: format_rfc3339(t.created_at),
            updated_at: format_rfc3339(t.updated_at),
        }
    }
}

impl From<&TaskRecord> for TaskDto {
    fn from(t: &TaskRecord) -> Self {
        Self::from_record_with_retention(t, OffsetDateTime::now_utc(), 300)
    }
}

/// Returns `true` when `t` should appear on active board queries under `done_retention_secs`.
pub fn is_task_visible_on_board(
    t: &TaskRecord,
    now: OffsetDateTime,
    done_retention_secs: u64,
) -> bool {
    match t.status_code {
        TaskStatusCode::Backlog
        | TaskStatusCode::Todo
        | TaskStatusCode::InProgress
        | TaskStatusCode::Blocked
        | TaskStatusCode::InReview => true,
        TaskStatusCode::Done | TaskStatusCode::Cancelled => {
            if done_retention_secs == 0 {
                true
            } else {
                let retention = i64::try_from(done_retention_secs).unwrap_or(300);
                (now - t.updated_at).whole_seconds() < retention
            }
        }
    }
}

/// WebUI DTO for task notes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskNoteDto {
    /// Note public UUID.
    pub id: Uuid,
    /// Parent task public UUID.
    pub task_id: Uuid,
    /// Note author label.
    pub author: String,
    /// Note kind slug (`handoff`, `plan`, `blocker`, `review`, `note`).
    pub kind: String,
    /// Note markdown content.
    pub content: String,
    /// RFC-3339 creation timestamp.
    pub created_at: String,
}

impl From<&TaskNoteRecord> for TaskNoteDto {
    fn from(n: &TaskNoteRecord) -> Self {
        Self {
            id: n.public_id,
            task_id: n.task_public_id,
            author: n.author.clone(),
            kind: note_kind_slug(n.kind_code).to_string(),
            content: n.content.clone(),
            created_at: format_rfc3339(n.created_at),
        }
    }
}

/// WebUI DTO for cross-pane session handoffs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffDto {
    /// Handoff public UUID.
    pub id: Uuid,
    /// Originating harness slug.
    pub from_harness: String,
    /// Target harness slug if specified.
    pub to_harness: String,
    /// Originating pane identifier.
    pub from_pane_id: String,
    /// Target or claiming pane identifier.
    pub to_pane_id: Option<String>,
    /// Lifecycle status slug (`pending`, `claimed`, `acknowledged`, `expired`).
    pub status: String,
    /// Numeric `RecordStatus` code.
    pub status_code: i16,
    /// Claiming agent or pane label when `status == "claimed"`.
    pub claimed_by: Option<String>,
    /// Short handoff title.
    pub title: String,
    /// Handoff narrative summary.
    pub summary: String,
    /// Open workspace file paths included in the handoff.
    pub open_files: Vec<String>,
    /// Concrete next steps.
    pub next_steps: Vec<String>,
    /// Current blocker notes.
    pub blocker_notes: Vec<String>,
    /// Linked task UUIDs.
    pub task_ids: Vec<String>,
    /// Linked memory UUIDs.
    pub memory_ids: Vec<String>,
    /// RFC-3339 creation timestamp.
    pub created_at: String,
    /// Optional RFC-3339 expiration timestamp.
    pub expires_at: Option<String>,
}

impl From<&HandoffRecord> for HandoffDto {
    fn from(h: &HandoffRecord) -> Self {
        let to_pane = (!h.to_pane_id.trim().is_empty()).then(|| h.to_pane_id.clone());
        let (status, claimed_by) = match h.status_code {
            RecordStatus::Draft => ("claimed", to_pane.clone()),
            RecordStatus::Archived => ("acknowledged", to_pane.clone()),
            RecordStatus::Deprecated | RecordStatus::Deleted => ("expired", to_pane.clone()),
            RecordStatus::Active => ("pending", None),
        };
        Self {
            id: h.public_id,
            from_harness: harness_slug(h.from_harness).to_string(),
            to_harness: harness_slug(h.to_harness).to_string(),
            from_pane_id: h.from_pane_id.clone(),
            to_pane_id: to_pane,
            status: status.to_string(),
            status_code: h.status_code.as_i16(),
            claimed_by,
            title: h.title.clone(),
            summary: h.summary.clone(),
            open_files: h.open_files.clone(),
            next_steps: h.next_steps.clone(),
            blocker_notes: h.blocker_notes.clone(),
            task_ids: h.task_ids.clone(),
            memory_ids: h.memory_ids.clone(),
            created_at: format_rfc3339(h.created_at),
            expires_at: h.expires_at.map(format_rfc3339),
        }
    }
}

/// WebUI DTO for live pane activity snapshots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaneActivityDto {
    /// Activity identifier.
    pub id: Uuid,
    /// Pane identifier (`ORCA_PANE_KEY` or editor pane ID).
    pub pane_id: String,
    /// Workspace root path the pane reported (empty when unknown).
    pub workspace_id: String,
    /// Session identifier.
    pub session_id: String,
    /// Harness slug (`claude`, `opencode`, `codex`, `cli`).
    pub harness: String,
    /// Numeric `HarnessKind` code.
    pub harness_kind: i32,
    /// Activity category (`tool_use`, `prompt`, `edit`, etc.).
    pub activity_kind: String,
    /// Concise activity summary.
    pub summary: String,
    /// Active file path if available.
    pub active_file_path: Option<String>,
    /// Tool name if available.
    pub tool_name: Option<String>,
    /// Active git branch if available.
    pub git_branch: Option<String>,
    /// Recently touched files.
    pub touched_paths: Vec<String>,
    /// RFC-3339 timestamp of the last activity update.
    pub occurred_at: String,
    /// Unix epoch milliseconds timestamp.
    pub occurred_at_unix_ms: i64,
}

impl From<&PaneSnapshot> for PaneActivityDto {
    fn from(p: &PaneSnapshot) -> Self {
        Self {
            id: p.id,
            pane_id: p.pane_id.clone(),
            workspace_id: p.workspace_id.clone(),
            session_id: p.session_id.clone(),
            harness: harness_slug(p.harness).to_string(),
            harness_kind: p.harness.as_i32(),
            activity_kind: p.activity_kind.clone(),
            summary: p.summary.clone(),
            active_file_path: p.active_file_path.clone(),
            tool_name: p.tool_name.clone(),
            git_branch: p.git_branch.clone(),
            touched_paths: p.touched_paths.clone(),
            occurred_at: p.occurred_at_rfc3339.clone(),
            occurred_at_unix_ms: p.occurred_at_unix_ms,
        }
    }
}

/// WebUI DTO for preference, fact, note, and lesson memories.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryDto {
    /// Memory public UUID.
    pub id: Uuid,
    /// Scope slug (`user`, `team`, `workspace`, `global`).
    pub scope: String,
    /// Numeric `ScopeCode` value.
    pub scope_code: i16,
    /// Domain slug (`ea`, `tpm`, `general`).
    pub domain: String,
    /// Numeric `DomainCode` value.
    pub domain_code: i16,
    /// Status slug (`active`, `deprecated`, `archived`).
    pub status: String,
    /// Memory category (`preference`, `fact`, `worked_well`, `debugging`, etc.).
    pub kind: String,
    /// Concise title.
    pub title: String,
    /// Sanitized memory content.
    pub content: String,
    /// Classification tags.
    pub tags: Vec<String>,
    /// Linked source file paths.
    pub file_refs: Vec<String>,
    /// Total recall hits recorded.
    pub recall_count: i32,
    /// Optional hybrid search relevance score (`None` when browsing without query).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relevance_score: Option<f64>,
    /// Whether PII/secret sanitization modified content on ingest.
    pub sanitized: bool,
    /// RFC-3339 creation timestamp.
    pub created_at: String,
    /// RFC-3339 update timestamp.
    pub updated_at: String,
}

impl From<&RecalledMemory> for MemoryDto {
    fn from(m: &RecalledMemory) -> Self {
        let kind = match m.kind {
            aa_db::MemoryKind::Preference => "preference",
            aa_db::MemoryKind::Fact => "fact",
            aa_db::MemoryKind::TeamLesson => lesson_kind_slug(m.lesson_kind, &m.tags),
            aa_db::MemoryKind::ArchRule => "rule",
        };
        Self {
            id: m.public_id,
            scope: scope_slug(m.scope_code).to_string(),
            scope_code: m.scope_code.as_i16(),
            domain: domain_slug(m.domain_code).to_string(),
            domain_code: m.domain_code.as_i16(),
            status: m.status_code.as_str().to_string(),
            kind: kind.to_string(),
            title: m.title.clone(),
            content: m.content.clone(),
            tags: m.tags.clone(),
            file_refs: m.file_refs.clone(),
            recall_count: i32::try_from(m.recall_count).unwrap_or(i32::MAX),
            relevance_score: Some(m.rrf_score),
            sanitized: m.scope_code != ScopeCode::User && m.scope_code != ScopeCode::Session,
            created_at: format_rfc3339(m.created_at),
            updated_at: format_rfc3339(m.updated_at),
        }
    }
}

/// WebUI DTO for knowledge graph relationship edges.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEdgeDto {
    /// Edge identifier.
    pub id: String,
    /// Source entity label.
    pub source: String,
    /// Edge predicate / relation name.
    pub relation: String,
    /// Target entity label.
    pub target: String,
    /// Scope slug (`workspace`, `team`, `user`).
    pub scope: String,
    /// Numeric scope code.
    pub scope_code: i16,
    /// Edge confidence weight.
    pub confidence: f32,
    /// RFC-3339 timestamp.
    pub created_at: String,
}

impl From<&GraphEdgeHit> for GraphEdgeDto {
    fn from(e: &GraphEdgeHit) -> Self {
        Self {
            id: format!(
                "{}-{}-{}",
                e.from_entity_public_id, e.relation, e.to_entity_public_id
            ),
            source: e.from_name.clone(),
            relation: e.relation.clone(),
            target: e.to_name.clone(),
            scope: "workspace".to_string(),
            scope_code: ScopeCode::Workspace.as_i16(),
            confidence: e.weight,
            created_at: format_rfc3339(OffsetDateTime::now_utc()),
        }
    }
}

/// WebUI DTO for architectural rules.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleDto {
    /// Rule public UUID.
    pub id: Uuid,
    /// Rule code (for example `PT-DB-NO-AUTO-MIGRATE`).
    pub code: String,
    /// Human-readable rule title.
    pub title: String,
    /// Rule rationale/description.
    pub description: String,
    /// Glob pattern matching target file paths.
    pub pattern_glob: String,
    /// Regex pattern evaluated against file contents.
    pub match_expression: String,
    /// Severity slug (`error`, `warning`, `info`).
    pub severity: String,
    /// Numeric `SeverityCode`.
    pub severity_code: i16,
    /// Scope slug.
    pub scope: String,
    /// Numeric `ScopeCode`.
    pub scope_code: i16,
    /// Whether violations block operations/Stop hooks.
    pub blocking: bool,
    /// Classification tags.
    pub tags: Vec<String>,
    /// RFC-3339 last update timestamp.
    pub updated_at: String,
}

impl From<&ArchRuleRecord> for RuleDto {
    fn from(r: &ArchRuleRecord) -> Self {
        Self {
            id: r.public_id,
            code: r.code.clone(),
            title: r.title.clone(),
            description: r.description.clone(),
            pattern_glob: r.pattern_glob.clone(),
            match_expression: r.match_expression.clone(),
            severity: severity_slug(r.severity_code).to_string(),
            severity_code: r.severity_code.as_i16(),
            scope: scope_slug(r.scope_code).to_string(),
            scope_code: r.scope_code.as_i16(),
            blocking: r.blocking,
            tags: r.tags.clone(),
            updated_at: format_rfc3339(r.updated_at),
        }
    }
}

/// WebUI DTO for documentation watches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocWatchDto {
    /// Watch public UUID.
    pub id: Uuid,
    /// Watch title.
    pub title: String,
    /// Target documentation path.
    pub doc_path: String,
    /// Watched code path globs.
    pub watched_code_globs: Vec<String>,
    /// Expected section heading or identifier.
    pub expected_section: Option<String>,
    /// Severity slug.
    pub severity: String,
    /// Numeric `SeverityCode`.
    pub severity_code: i16,
    /// Whether doc is currently dirty/stale (`dirty_touches > 0`).
    pub is_stale: bool,
    /// Number of untouched code edits since doc verification.
    pub dirty: i32,
    /// Last recorded doc SHA256 digest.
    pub last_doc_hash: Option<String>,
    /// Last recorded code SHA256 digest.
    pub last_code_hash: Option<String>,
    /// RFC-3339 last verification timestamp.
    pub last_verified: Option<String>,
}

impl From<&DocWatchRecord> for DocWatchDto {
    fn from(w: &DocWatchRecord) -> Self {
        Self {
            id: w.public_id,
            title: w.title.clone(),
            doc_path: w.doc_path.clone(),
            watched_code_globs: w.watched_code_globs.clone(),
            expected_section: (!w.expected_section.trim().is_empty())
                .then(|| w.expected_section.clone()),
            severity: severity_slug(w.severity_code).to_string(),
            severity_code: w.severity_code.as_i16(),
            is_stale: w.dirty_touches > 0,
            dirty: w.dirty_touches,
            last_doc_hash: (!w.last_doc_hash.trim().is_empty()).then(|| w.last_doc_hash.clone()),
            last_code_hash: (!w.last_code_hash.trim().is_empty()).then(|| w.last_code_hash.clone()),
            last_verified: w.last_verified_at.map(format_rfc3339),
        }
    }
}

/// WebUI DTO for distilled skill packages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillPackageDto {
    /// Package public UUID.
    pub id: Uuid,
    /// Safe kebab-case skill slug.
    pub slug: String,
    /// Human-readable package name.
    pub name: String,
    /// Package semver string.
    pub version: String,
    /// Short description.
    pub summary: String,
    /// Generated `SKILL.md` markdown content.
    pub instructions_markdown: String,
    /// Lifecycle status slug (`candidate`, `approved`, `dismissed`).
    pub status: String,
    /// Numeric `PackageStatusCode`.
    pub status_code: i16,
    /// Trigger path globs.
    pub trigger_globs: Vec<String>,
    /// Source memory UUID strings contributing to this skill.
    pub source_memory_ids: Vec<String>,
    /// Linked rule UUID strings.
    pub rule_ids: Vec<String>,
    /// RFC-3339 creation timestamp.
    pub created_at: String,
    /// RFC-3339 update timestamp.
    pub updated_at: String,
}

impl From<&PackageRecord> for SkillPackageDto {
    fn from(p: &PackageRecord) -> Self {
        Self {
            id: p.public_id,
            slug: p.slug.clone(),
            name: p.name.clone(),
            version: p.version.clone(),
            summary: p.summary.clone(),
            instructions_markdown: p.instructions_markdown.clone(),
            status: package_status_slug(p.package_status).to_string(),
            status_code: p.package_status.as_i16(),
            trigger_globs: p.trigger_globs.clone(),
            source_memory_ids: p.source_memory_ids.clone(),
            rule_ids: p.rule_ids.clone(),
            created_at: format_rfc3339(p.created_at),
            updated_at: format_rfc3339(p.updated_at),
        }
    }
}

/// WebUI DTO for rule proposals synthesized during distillation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleProposalDto {
    /// Proposal public UUID.
    pub id: Uuid,
    /// Proposal title.
    pub title: String,
    /// Rationale for promoting this guardrail rule.
    pub rationale: String,
    /// Proposed rule code.
    pub proposed_rule_code: String,
    /// Proposed target file glob.
    pub proposed_pattern_glob: String,
    /// Proposed regex expression.
    pub proposed_match_expression: String,
    /// Severity slug.
    pub severity: String,
    /// Proposal status slug (`pending`, `approved`, `rejected`, `applied`, `superseded`).
    pub status: String,
    /// Source memory UUID strings.
    pub source_memory_ids: Vec<String>,
    /// Confidence score in `[0.0, 1.0]`.
    pub confidence: f32,
    /// RFC-3339 creation timestamp.
    pub created_at: String,
}

impl From<&RuleProposalRecord> for RuleProposalDto {
    fn from(p: &RuleProposalRecord) -> Self {
        Self {
            id: p.public_id,
            title: p.title.clone(),
            rationale: p.rationale.clone(),
            proposed_rule_code: p.proposed_rule_code.clone(),
            proposed_pattern_glob: p.proposed_pattern_glob.clone(),
            proposed_match_expression: p.proposed_match_expression.clone(),
            severity: severity_slug(p.severity_code).to_string(),
            status: proposal_status_slug(p.proposal_status).to_string(),
            source_memory_ids: p.source_memory_ids.clone(),
            confidence: p.confidence,
            created_at: format_rfc3339(p.created_at),
        }
    }
}

/// REST DTO matching `DistillationReport` for `POST /api/v1/distill/run`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistillationReportDto {
    /// Distillation run UUID string.
    pub run_id: String,
    /// Count of candidate memories examined.
    pub examined_events: u32,
    /// Distilled memory projections.
    pub distilled_memories: Vec<MemoryDto>,
    /// Newly generated candidate packages.
    pub candidate_packages: Vec<SkillPackageDto>,
    /// Newly generated rule proposals.
    pub rule_proposals: Vec<RuleProposalDto>,
    /// Completion Unix epoch milliseconds.
    pub completed_at_unix_ms: i64,
}

impl From<&DistillationReport> for DistillationReportDto {
    fn from(r: &DistillationReport) -> Self {
        Self {
            run_id: r.run_id.to_string(),
            examined_events: u32::try_from(r.examined_events).unwrap_or(u32::MAX),
            distilled_memories: r.distilled_memories.iter().map(MemoryDto::from).collect(),
            candidate_packages: r
                .candidate_packages
                .iter()
                .map(SkillPackageDto::from)
                .collect(),
            rule_proposals: r.rule_proposals.iter().map(RuleProposalDto::from).collect(),
            completed_at_unix_ms: completed_at_unix_ms(r),
        }
    }
}

/// Converts a database `TaskNoteRecord` into protobuf `NoteRecord`.
pub fn note_to_proto(n: &TaskNoteRecord) -> proto::NoteRecord {
    proto::NoteRecord {
        id: n.public_id.to_string(),
        tenant_id: n.tenant_public_id.to_string(),
        workspace_id: n.task_public_id.to_string(),
        title: note_kind_slug(n.kind_code).to_string(),
        body: n.content.clone(),
        note_kind: n.kind_code.as_i32(),
        scope_code: ScopeCode::Workspace.as_i32(),
        domain_code: DomainCode::Tpm.as_i32(),
        status_code: RecordStatus::Active.as_i32(),
        tags: Vec::new(),
        created_at_unix_ms: unix_ms(n.created_at),
        updated_at_unix_ms: unix_ms(n.created_at),
    }
}

/// Converts a [`DistillationReport`] into a `RunDistillationResponse` protobuf message.
pub fn distillation_report_to_proto(report: &DistillationReport) -> proto::RunDistillationResponse {
    proto::RunDistillationResponse {
        run_id: report.run_id.to_string(),
        examined_events: u32::try_from(report.examined_events).unwrap_or(u32::MAX),
        distilled_memories: report
            .distilled_memories
            .iter()
            .map(RecalledMemory::to_proto)
            .collect(),
        candidate_packages: report
            .candidate_packages
            .iter()
            .map(PackageRecord::to_proto)
            .collect(),
        rule_proposals: report
            .rule_proposals
            .iter()
            .map(RuleProposalRecord::to_proto)
            .collect(),
        completed_at_unix_ms: completed_at_unix_ms(report),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Duration;

    fn sample_task(status_code: TaskStatusCode, updated_at: OffsetDateTime) -> TaskRecord {
        TaskRecord {
            public_id: Uuid::new_v4(),
            tenant_public_id: Uuid::new_v4(),
            board_public_id: Uuid::new_v4(),
            title: "Sample".to_string(),
            description: String::new(),
            plan: String::new(),
            status_code,
            priority_code: PriorityCode::Medium,
            domain_code: DomainCode::Tpm,
            assigned_to: "unassigned".to_string(),
            branch: None,
            touched_paths: Vec::new(),
            gh_item_id: None,
            gh_issue_number: None,
            created_at: updated_at,
            updated_at,
        }
    }

    #[test]
    fn done_task_retention_computes_age_expiry_and_visibility() {
        let now = OffsetDateTime::now_utc();
        let active = sample_task(TaskStatusCode::InProgress, now - Duration::seconds(900));
        assert!(is_task_visible_on_board(&active, now, 300));
        let active_dto = TaskDto::from_record_with_retention(&active, now, 300);
        assert_eq!(active_dto.completed_age_secs, None);
        assert_eq!(active_dto.expires_in_secs, None);

        let fresh_done = sample_task(TaskStatusCode::Done, now - Duration::seconds(42));
        assert!(is_task_visible_on_board(&fresh_done, now, 300));
        let fresh_dto = TaskDto::from_record_with_retention(&fresh_done, now, 300);
        assert_eq!(fresh_dto.completed_age_secs, Some(42));
        assert_eq!(fresh_dto.expires_in_secs, Some(258));

        let expired_done = sample_task(TaskStatusCode::Done, now - Duration::seconds(301));
        assert!(!is_task_visible_on_board(&expired_done, now, 300));
        let expired_dto = TaskDto::from_record_with_retention(&expired_done, now, 300);
        assert_eq!(expired_dto.completed_age_secs, Some(301));
        assert_eq!(expired_dto.expires_in_secs, Some(0));

        let cancelled = sample_task(TaskStatusCode::Cancelled, now - Duration::seconds(300));
        assert!(!is_task_visible_on_board(&cancelled, now, 300));

        // Retention disabled when 0.
        assert!(is_task_visible_on_board(&expired_done, now, 0));
        let disabled_dto = TaskDto::from_record_with_retention(&expired_done, now, 0);
        assert_eq!(disabled_dto.completed_age_secs, Some(301));
        assert_eq!(disabled_dto.expires_in_secs, None);
    }
}
