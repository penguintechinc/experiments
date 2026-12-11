//! Fast sub-3ms document evaluation, atomic `RuleMatcher` hot-swap,
//! doc-watch matching, and cross-pane/task teammate file collision checks.

pub mod error;

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use aa_db::{ArchRuleRecord, DocWatchRecord, TaskRecord};
use aa_protocol::enums::{RecordStatus, TaskStatusCode};
use aa_protocol::proto::{
    CodeAction, Diagnostic, DocWatch, DocWatchHit, HoverInfo, PaneActivity, RuleRecord, TextEdit,
    TextPosition, TextRange,
};
use globset::{Glob, GlobSet, GlobSetBuilder};
use metrics::{counter, histogram};
use regex::{Regex, RegexSet};
use tokio::sync::RwLock;
use uuid::Uuid;

pub use error::GuardrailError;

/// Result returned by [`RuleMatcher::evaluate_document`] matching the
/// `EvaluateDocumentResponse` protobuf contract.
#[derive(Debug, Clone, Default)]
pub struct EvaluateDocumentOutcome {
    /// Normalized evaluated file path.
    pub file_path: String,
    /// Line- and UTF-16-column-accurate rule diagnostics.
    pub diagnostics: Vec<Diagnostic>,
    /// Optional contextual hover card when `include_hover` matches at `cursor`.
    pub hover: Option<HoverInfo>,
    /// Optional quick-fix and source code actions when `include_code_actions` is enabled.
    pub code_actions: Vec<CodeAction>,
    /// Deduplicated list of matched architectural rules.
    pub matched_rules: Vec<RuleRecord>,
    /// Triggered documentation watches whose `watched_code_globs` matched `file_path`.
    pub doc_watch_hits: Vec<DocWatchHit>,
    /// True when any matched diagnostic comes from a `blocking` rule.
    pub has_blocking_diagnostics: bool,
    /// Wall-clock evaluation latency in whole milliseconds.
    pub evaluation_ms: u64,
}

/// Source of a file collision detected against concurrent workspace activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollisionSource {
    /// Another active wrapper pane has this file open or touched.
    PeerPane,
    /// Another active Kanban task lists this file in `touched_paths`.
    ActiveTask,
}

/// Conflict detected when a candidate edit touches a file held by a peer pane or task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCollision {
    /// Normalized colliding workspace path.
    pub path: String,
    /// Whether the conflict originates from a peer pane or an open Kanban task.
    pub source: CollisionSource,
    /// Peer pane identifier when `source == PeerPane`.
    pub peer_pane_id: Option<String>,
    /// Peer session identifier when `source == PeerPane`.
    pub peer_session_id: Option<String>,
    /// Conflicting Kanban task UUID when `source == ActiveTask`.
    pub task_id: Option<String>,
    /// Conflicting Kanban task title when `source == ActiveTask`.
    pub task_title: Option<String>,
    /// Human-readable collision summary suitable for hook warnings.
    pub summary: String,
}

struct CompiledRule {
    record: RuleRecord,
    regex: Regex,
}

struct CompiledDocWatch {
    watch: DocWatch,
    glob_set: GlobSet,
}

struct CompiledSnapshot {
    generation: u64,
    rules: Vec<CompiledRule>,
    glob_set: GlobSet,
    regex_set: RegexSet,
    doc_watches: Vec<CompiledDocWatch>,
}

/// Thread-safe, atomically swappable rule and documentation-watch matcher
/// backed by compiled `GlobSet` + `RegexSet` DFAs and a generation counter.
pub struct RuleMatcher {
    generation: AtomicU64,
    snapshot: RwLock<Arc<CompiledSnapshot>>,
}

impl std::fmt::Debug for RuleMatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleMatcher")
            .field("generation", &self.generation.load(Ordering::Relaxed))
            .finish()
    }
}

impl RuleMatcher {
    /// Compiles an initial [`RuleMatcher`] from proto [`RuleRecord`] and [`DocWatch`] slices.
    pub fn new(rules: Vec<RuleRecord>, doc_watches: Vec<DocWatch>) -> Result<Self, GuardrailError> {
        let initial = compile_snapshot(1, rules, doc_watches)?;
        Ok(Self {
            generation: AtomicU64::new(1),
            snapshot: RwLock::new(Arc::new(initial)),
        })
    }

    /// Compiles an initial [`RuleMatcher`] directly from `aa-db` domain records.
    pub fn from_db_records(
        rules: &[ArchRuleRecord],
        doc_watches: &[DocWatchRecord],
    ) -> Result<Self, GuardrailError> {
        let proto_rules = rules.iter().map(ArchRuleRecord::to_proto).collect();
        let proto_watches = doc_watches.iter().map(DocWatchRecord::to_proto).collect();
        Self::new(proto_rules, proto_watches)
    }

    /// Returns the current atomic snapshot generation number.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Atomically compiles and swaps in a new set of rules and doc watches without
    /// blocking concurrent readers during DFA compilation, returning the new generation.
    pub async fn reload(
        &self,
        rules: Vec<RuleRecord>,
        doc_watches: Vec<DocWatch>,
    ) -> Result<u64, GuardrailError> {
        let next_gen = self.generation.load(Ordering::Acquire) + 1;
        let compiled = Arc::new(compile_snapshot(next_gen, rules, doc_watches)?);
        let mut guard = self.snapshot.write().await;
        let final_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        *guard = compiled;
        counter!("aa_guardrails_reloads_total").increment(1);
        Ok(final_gen)
    }

    /// Compiles and swaps a new snapshot only if `expected_generation` still matches
    /// the active generation, preventing out-of-order async DB reloads from clobbering
    /// newer rule updates. Returns `Ok(Some(new_gen))` on swap or `Ok(None)` if stale.
    pub async fn reload_if_generation(
        &self,
        expected_generation: u64,
        rules: Vec<RuleRecord>,
        doc_watches: Vec<DocWatch>,
    ) -> Result<Option<u64>, GuardrailError> {
        if self.generation.load(Ordering::Acquire) != expected_generation {
            return Ok(None);
        }
        let compiled = Arc::new(compile_snapshot(
            expected_generation + 1,
            rules,
            doc_watches,
        )?);
        let mut guard = self.snapshot.write().await;
        if self.generation.load(Ordering::Acquire) != expected_generation {
            return Ok(None);
        }
        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        *guard = compiled;
        counter!("aa_guardrails_reloads_total").increment(1);
        Ok(Some(next_gen))
    }

    /// Evaluates `content` at `file_path` against active compiled rules and doc watches
    /// in a lock-free snapshot pass, returning line- and UTF-16-column-accurate diagnostics.
    #[tracing::instrument(name = "aa_guardrails.evaluate_document", skip(self, content))]
    pub async fn evaluate_document(
        &self,
        file_path: &str,
        content: &str,
        cursor: Option<TextPosition>,
        include_hover: bool,
        include_code_actions: bool,
    ) -> EvaluateDocumentOutcome {
        let snapshot = {
            let guard = self.snapshot.read().await;
            Arc::clone(&*guard)
        };
        evaluate_against_snapshot(
            &snapshot,
            file_path,
            content,
            cursor,
            include_hover,
            include_code_actions,
            true,
        )
    }

    /// Synchronous fast-path document evaluation over the latest snapshot when the
    /// caller wishes to pass `check_doc_watches` explicitly.
    pub async fn evaluate_document_with_options(
        &self,
        file_path: &str,
        content: &str,
        cursor: Option<TextPosition>,
        include_hover: bool,
        include_code_actions: bool,
        check_doc_watches: bool,
    ) -> EvaluateDocumentOutcome {
        let snapshot = {
            let guard = self.snapshot.read().await;
            Arc::clone(&*guard)
        };
        evaluate_against_snapshot(
            &snapshot,
            file_path,
            content,
            cursor,
            include_hover,
            include_code_actions,
            check_doc_watches,
        )
    }

    /// Evaluates all `doc_watches` against a batch of changed workspace paths.
    pub async fn check_doc_watches(&self, changed_paths: &[String]) -> Vec<DocWatchHit> {
        let snapshot = {
            let guard = self.snapshot.read().await;
            Arc::clone(&*guard)
        };
        match_doc_watches(&snapshot.doc_watches, changed_paths)
    }
}

/// Validates a single `(pattern_glob, match_expression)` pair before persisting a rule.
pub fn validate_rule_pattern(
    rule_code: &str,
    pattern_glob: &str,
    match_expression: &str,
) -> Result<(), GuardrailError> {
    compile_glob(rule_code, pattern_glob)?;
    Regex::new(match_expression).map_err(|err| GuardrailError::InvalidRegex {
        code: rule_code.to_string(),
        expression: match_expression.to_string(),
        reason: err.to_string(),
    })?;
    Ok(())
}

/// Detects teammate file collisions across peer [`PaneActivity`] snapshots and
/// open [`TaskRecord::touched_paths`] entries.
pub fn check_file_collisions(
    candidate_paths: &[String],
    current_pane_id: Option<&str>,
    current_session_id: Option<&str>,
    peer_activities: &[PaneActivity],
    active_tasks: &[TaskRecord],
) -> Vec<FileCollision> {
    let normalized_candidates: Vec<String> = candidate_paths
        .iter()
        .map(|p| normalize_path(p))
        .filter(|p| !p.is_empty())
        .collect();
    if normalized_candidates.is_empty() {
        return Vec::new();
    }
    let candidate_set: BTreeSet<&str> = normalized_candidates.iter().map(String::as_str).collect();

    let mut collisions = Vec::new();
    let mut seen_keys: HashSet<(String, String)> = HashSet::new();

    for peer in peer_activities {
        let same_pane = current_pane_id
            .filter(|p| !p.is_empty())
            .is_some_and(|p| p == peer.pane_id);
        let same_session = current_session_id
            .filter(|s| !s.is_empty())
            .is_some_and(|s| s == peer.session_id);
        if same_pane || same_session {
            continue;
        }

        let peer_paths = std::iter::once(&peer.active_file_path).chain(peer.touched_paths.iter());
        for raw in peer_paths {
            let norm = normalize_path(raw);
            if norm.is_empty() || !candidate_set.contains(norm.as_str()) {
                continue;
            }
            let dedup_key = (norm.clone(), format!("pane:{}", peer.pane_id));
            if !seen_keys.insert(dedup_key) {
                continue;
            }
            collisions.push(FileCollision {
                path: norm.clone(),
                source: CollisionSource::PeerPane,
                peer_pane_id: Some(peer.pane_id.clone()),
                peer_session_id: Some(peer.session_id.clone()),
                task_id: None,
                task_title: None,
                summary: format!(
                    "File `{norm}` is currently active in peer pane `{}` ({})",
                    peer.pane_id, peer.summary
                ),
            });
        }
    }

    for task in active_tasks {
        if matches!(
            task.status_code,
            TaskStatusCode::Done | TaskStatusCode::Cancelled
        ) {
            continue;
        }
        for raw in &task.touched_paths {
            let norm = normalize_path(raw);
            if norm.is_empty() || !candidate_set.contains(norm.as_str()) {
                continue;
            }
            let task_id_str = task.public_id.to_string();
            let dedup_key = (norm.clone(), format!("task:{task_id_str}"));
            if !seen_keys.insert(dedup_key) {
                continue;
            }
            collisions.push(FileCollision {
                path: norm.clone(),
                source: CollisionSource::ActiveTask,
                peer_pane_id: None,
                peer_session_id: None,
                task_id: Some(task_id_str),
                task_title: Some(task.title.clone()),
                summary: format!(
                    "File `{norm}` is referenced by open task `{}` (assigned to {})",
                    task.title, task.assigned_to
                ),
            });
        }
    }

    collisions
}

fn compile_snapshot(
    generation: u64,
    rules: Vec<RuleRecord>,
    doc_watches: Vec<DocWatch>,
) -> Result<CompiledSnapshot, GuardrailError> {
    let active_status = RecordStatus::Active.as_i32();
    let mut compiled_rules = Vec::new();
    let mut glob_builder = GlobSetBuilder::new();
    let mut regex_patterns = Vec::new();

    for rule in rules {
        if rule.status_code != active_status {
            continue;
        }
        let glob = compile_glob(&rule.code, &rule.pattern_glob)?;
        let regex =
            Regex::new(&rule.match_expression).map_err(|err| GuardrailError::InvalidRegex {
                code: rule.code.clone(),
                expression: rule.match_expression.clone(),
                reason: err.to_string(),
            })?;
        glob_builder.add(glob);
        regex_patterns.push(rule.match_expression.clone());
        compiled_rules.push(CompiledRule {
            record: rule,
            regex,
        });
    }

    let glob_set = glob_builder
        .build()
        .map_err(|err| GuardrailError::InvalidGlob {
            label: "rule_glob_set".to_string(),
            pattern: "<combined>".to_string(),
            reason: err.to_string(),
        })?;

    let regex_set = RegexSet::new(&regex_patterns).map_err(|err| GuardrailError::InvalidRegex {
        code: "rule_regex_set".to_string(),
        expression: "<combined>".to_string(),
        reason: err.to_string(),
    })?;

    let mut compiled_watches = Vec::new();
    for watch in doc_watches {
        if watch.status_code != active_status {
            continue;
        }
        let mut wb = GlobSetBuilder::new();
        for raw_glob in &watch.watched_code_globs {
            let trimmed = raw_glob.trim();
            if trimmed.is_empty() {
                continue;
            }
            wb.add(compile_glob(&watch.doc_path, trimmed)?);
        }
        let watch_glob_set = wb.build().map_err(|err| GuardrailError::InvalidGlob {
            label: watch.doc_path.clone(),
            pattern: "<watched_code_globs>".to_string(),
            reason: err.to_string(),
        })?;
        compiled_watches.push(CompiledDocWatch {
            watch,
            glob_set: watch_glob_set,
        });
    }

    Ok(CompiledSnapshot {
        generation,
        rules: compiled_rules,
        glob_set,
        regex_set,
        doc_watches: compiled_watches,
    })
}

fn compile_glob(label: &str, raw_glob: &str) -> Result<Glob, GuardrailError> {
    let normalized = raw_glob.trim().replace('\\', "/");
    Glob::new(&normalized).map_err(|err| GuardrailError::InvalidGlob {
        label: label.to_string(),
        pattern: raw_glob.to_string(),
        reason: err.to_string(),
    })
}

fn evaluate_against_snapshot(
    snapshot: &CompiledSnapshot,
    file_path: &str,
    content: &str,
    cursor: Option<TextPosition>,
    include_hover: bool,
    include_code_actions: bool,
    check_doc_watches: bool,
) -> EvaluateDocumentOutcome {
    let start = Instant::now();
    let _gen = snapshot.generation;
    let normalized_path = normalize_path(file_path);

    let glob_matches: HashSet<usize> = snapshot
        .glob_set
        .matches(&normalized_path)
        .into_iter()
        .collect();

    let mut diagnostics = Vec::new();
    let mut matched_rules = Vec::new();
    let mut code_actions = Vec::new();
    let mut has_blocking_diagnostics = false;

    if !glob_matches.is_empty() && !content.is_empty() {
        let regex_matches = snapshot.regex_set.matches(content);
        let mut candidate_indices: Vec<usize> = regex_matches
            .into_iter()
            .filter(|idx| glob_matches.contains(idx))
            .collect();
        candidate_indices.sort_unstable();

        if !candidate_indices.is_empty() {
            let line_index = LineIndex::new(content);
            let test_block_byte = find_cfg_test_start_byte(content);

            for idx in candidate_indices {
                let compiled = &snapshot.rules[idx];
                let rule = &compiled.record;
                let mut rule_matched_any = false;

                for mat in compiled.regex.find_iter(content) {
                    if rule.code == "PT-RUST-NO-UNWRAP"
                        && let Some(test_start) = test_block_byte
                        && mat.start() >= test_start
                    {
                        continue;
                    }
                    rule_matched_any = true;
                    let range = TextRange {
                        start: Some(line_index.position(content, mat.start())),
                        end: Some(line_index.position(content, mat.end())),
                    };
                    let diag_id = Uuid::new_v4().to_string();

                    let quick_fixes = if include_code_actions {
                        let fixes = build_rule_code_actions(
                            rule,
                            &diag_id,
                            &normalized_path,
                            &range,
                            mat.as_str(),
                        );
                        code_actions.extend(fixes.clone());
                        fixes
                    } else {
                        Vec::new()
                    };

                    if rule.blocking {
                        has_blocking_diagnostics = true;
                    }

                    diagnostics.push(Diagnostic {
                        id: diag_id,
                        rule_id: rule.id.clone(),
                        rule_code: rule.code.clone(),
                        file_path: normalized_path.clone(),
                        range: Some(range),
                        severity_code: rule.severity_code,
                        domain_code: rule.domain_code,
                        source: "aa-guardrails".to_string(),
                        message: format!("[{}] {}", rule.code, rule.title),
                        rationale: rule.description.clone(),
                        tags: rule.tags.clone(),
                        quick_fixes,
                    });
                }

                if rule_matched_any {
                    matched_rules.push(rule.clone());
                }
            }
        }
    }

    let doc_watch_hits = if check_doc_watches {
        match_doc_watches(
            &snapshot.doc_watches,
            std::slice::from_ref(&normalized_path),
        )
    } else {
        Vec::new()
    };

    if include_code_actions {
        for hit in &doc_watch_hits {
            code_actions.push(CodeAction {
                id: Uuid::new_v4().to_string(),
                title: format!("Review & mark `{}` verified", hit.doc_path),
                kind: "source".to_string(),
                is_preferred: false,
                diagnostic_ids: Vec::new(),
                edits: Vec::new(),
                command_name: "aa.markDocVerified".to_string(),
                command_args: vec![hit.watch_id.clone(), hit.doc_path.clone()],
                rationale: hit.reason.clone(),
            });
        }
    }

    let hover = if include_hover {
        build_hover_info(cursor, &diagnostics, &matched_rules, &doc_watch_hits)
    } else {
        None
    };

    let elapsed = start.elapsed();
    let evaluation_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    histogram!("aa_guardrails_evaluate_seconds").record(elapsed.as_secs_f64());
    counter!("aa_guardrails_evaluations_total").increment(1);

    EvaluateDocumentOutcome {
        file_path: normalized_path,
        diagnostics,
        hover,
        code_actions,
        matched_rules,
        doc_watch_hits,
        has_blocking_diagnostics,
        evaluation_ms,
    }
}

fn match_doc_watches(watches: &[CompiledDocWatch], changed_paths: &[String]) -> Vec<DocWatchHit> {
    let normalized_changed: Vec<String> = changed_paths
        .iter()
        .map(|p| normalize_path(p))
        .filter(|p| !p.is_empty())
        .collect();
    if normalized_changed.is_empty() {
        return Vec::new();
    }

    let mut hits = Vec::new();
    for compiled in watches {
        let watch = &compiled.watch;
        let doc_norm = normalize_path(&watch.doc_path);
        let doc_also_touched = normalized_changed.iter().any(|p| p == &doc_norm);

        for changed in &normalized_changed {
            if compiled.glob_set.is_match(changed) {
                let is_stale = watch.is_stale || !doc_also_touched;
                let section_note = if watch.expected_section.trim().is_empty() {
                    String::new()
                } else {
                    format!(" (verify section `{}`)", watch.expected_section)
                };
                hits.push(DocWatchHit {
                    watch_id: watch.id.clone(),
                    doc_path: watch.doc_path.clone(),
                    trigger_file_path: changed.clone(),
                    severity_code: watch.severity_code,
                    reason: format!(
                        "Change to `{changed}` matches `{}` doc watch `{}`{section_note}",
                        watch.doc_path, watch.title
                    ),
                    is_stale,
                });
                break;
            }
        }
    }
    hits
}

fn build_hover_info(
    cursor: Option<TextPosition>,
    diagnostics: &[Diagnostic],
    matched_rules: &[RuleRecord],
    doc_watch_hits: &[DocWatchHit],
) -> Option<HoverInfo> {
    let pos = cursor?;
    let matching_diag = diagnostics.iter().find(|diag| {
        diag.range
            .as_ref()
            .is_some_and(|r| range_contains_or_same_line(r, pos))
    });

    if let Some(diag) = matching_diag {
        let desc = matched_rules
            .iter()
            .find(|r| r.id == diag.rule_id)
            .map(|r| r.description.as_str())
            .unwrap_or(&diag.rationale);
        let doc_ids: Vec<String> = doc_watch_hits.iter().map(|h| h.watch_id.clone()).collect();
        return Some(HoverInfo {
            title: diag.message.clone(),
            markdown_body: format!(
                "**{}** (`{}`)\n\n{}\n\nSource: `{}`",
                diag.rule_code, diag.source, desc, diag.file_path
            ),
            range: diag.range,
            rule_id: diag.rule_id.clone(),
            rule_code: diag.rule_code.clone(),
            severity_code: diag.severity_code,
            related_memory_ids: Vec::new(),
            doc_watch_ids: doc_ids,
        });
    }

    if let Some(first_watch) = doc_watch_hits.first() {
        return Some(HoverInfo {
            title: format!("Doc watch: {}", first_watch.doc_path),
            markdown_body: first_watch.reason.clone(),
            range: Some(TextRange {
                start: Some(pos),
                end: Some(pos),
            }),
            rule_id: String::new(),
            rule_code: "DOC-WATCH".to_string(),
            severity_code: first_watch.severity_code,
            related_memory_ids: Vec::new(),
            doc_watch_ids: doc_watch_hits.iter().map(|h| h.watch_id.clone()).collect(),
        });
    }

    None
}

fn build_rule_code_actions(
    rule: &RuleRecord,
    diag_id: &str,
    file_path: &str,
    range: &TextRange,
    matched_text: &str,
) -> Vec<CodeAction> {
    let mut actions = Vec::new();
    match rule.code.as_str() {
        "PT-RUST-NO-UNWRAP" => {
            if matched_text.starts_with(".unwrap") {
                actions.push(CodeAction {
                    id: Uuid::new_v4().to_string(),
                    title: "Propagate error with `?` instead of `unwrap`".to_string(),
                    kind: "quickfix".to_string(),
                    is_preferred: true,
                    diagnostic_ids: vec![diag_id.to_string()],
                    edits: vec![TextEdit {
                        file_path: file_path.to_string(),
                        range: Some(*range),
                        new_text: "?".to_string(),
                    }],
                    command_name: String::new(),
                    command_args: Vec::new(),
                    rationale: rule.description.clone(),
                });
            }
        }
        "PT-NO-SILENT-FALLBACK" => {
            actions.push(CodeAction {
                id: Uuid::new_v4().to_string(),
                title: "Remove silent failure masking (`|| true` / `|| :`)".to_string(),
                kind: "quickfix".to_string(),
                is_preferred: true,
                diagnostic_ids: vec![diag_id.to_string()],
                edits: vec![TextEdit {
                    file_path: file_path.to_string(),
                    range: Some(*range),
                    new_text: String::new(),
                }],
                command_name: String::new(),
                command_args: Vec::new(),
                rationale: rule.description.clone(),
            });
        }
        _ => {}
    }

    if actions.is_empty() {
        actions.push(CodeAction {
            id: Uuid::new_v4().to_string(),
            title: format!("View remediation for {}", rule.code),
            kind: "quickfix".to_string(),
            is_preferred: false,
            diagnostic_ids: vec![diag_id.to_string()],
            edits: Vec::new(),
            command_name: "aa.showRuleGuidance".to_string(),
            command_args: vec![rule.code.clone()],
            rationale: rule.description.clone(),
        });
    }
    actions
}

fn range_contains_or_same_line(range: &TextRange, cursor: TextPosition) -> bool {
    let (Some(start), Some(end)) = (range.start, range.end) else {
        return false;
    };
    if cursor.line == start.line && cursor.line == end.line {
        return cursor.character >= start.character && cursor.character <= end.character
            || cursor.line == start.line;
    }
    cursor.line >= start.line && cursor.line <= end.line
}

fn find_cfg_test_start_byte(content: &str) -> Option<usize> {
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        if line.trim_start().starts_with("#[cfg(test)]") {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

fn normalize_path(raw: &str) -> String {
    let mut cleaned = raw.trim().replace('\\', "/");
    while let Some(stripped) = cleaned.strip_prefix("./") {
        cleaned = stripped.to_string();
    }
    cleaned.trim_start_matches('/').to_string()
}

struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    fn new(text: &str) -> Self {
        let mut line_starts = vec![0];
        for (idx, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self { line_starts }
    }

    fn position(&self, text: &str, byte_offset: usize) -> TextPosition {
        let clamped = byte_offset.min(text.len());
        let line_idx = self
            .line_starts
            .partition_point(|&start| start <= clamped)
            .saturating_sub(1);
        let line_start = self.line_starts[line_idx];
        let utf16_col = text[line_start..clamped].encode_utf16().count();
        TextPosition {
            line: u32::try_from(line_idx).unwrap_or(u32::MAX),
            character: u32::try_from(utf16_col).unwrap_or(u32::MAX),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aa_protocol::enums::{DomainCode, SeverityCode};
    use std::time::Duration;

    fn sample_rule(code: &str, glob: &str, expr: &str, blocking: bool) -> RuleRecord {
        RuleRecord {
            id: Uuid::new_v4().to_string(),
            tenant_id: Uuid::new_v4().to_string(),
            team_id: String::new(),
            workspace_id: String::new(),
            code: code.to_string(),
            title: format!("Rule {code}"),
            description: format!("Description for {code}"),
            pattern_glob: glob.to_string(),
            match_expression: expr.to_string(),
            scope_code: 2,
            domain_code: DomainCode::Architecture.as_i32(),
            severity_code: SeverityCode::Error.as_i32(),
            status_code: RecordStatus::Active.as_i32(),
            blocking,
            tags: vec!["rust".to_string()],
            updated_at_unix_ms: 0,
        }
    }

    fn sample_watch() -> DocWatch {
        DocWatch {
            id: Uuid::new_v4().to_string(),
            tenant_id: Uuid::new_v4().to_string(),
            workspace_id: String::new(),
            title: "Architecture doc parity".to_string(),
            doc_path: "docs/ARCHITECTURE.md".to_string(),
            watched_code_globs: vec!["proto/**".to_string(), "crates/**/*.rs".to_string()],
            expected_section: "## Two-Plane Protocol".to_string(),
            severity_code: SeverityCode::Warning.as_i32(),
            status_code: RecordStatus::Active.as_i32(),
            last_doc_hash: String::new(),
            last_code_hash: String::new(),
            is_stale: false,
            last_verified_unix_ms: 0,
        }
    }

    #[tokio::test]
    async fn evaluates_line_accurate_utf16_diagnostics_hover_and_code_actions_under_3ms() {
        let rules = vec![
            sample_rule(
                "PT-RUST-NO-UNWRAP",
                "**/*.rs",
                r"\.(?:unwrap|expect)\(",
                true,
            ),
            sample_rule(
                "PT-RUST-NO-OPENSSL",
                "**/Cargo.toml",
                r"(?m)^\s*(?:openssl|native-tls|ring)\s*=",
                true,
            ),
            sample_rule(
                "PT-NO-SILENT-FALLBACK",
                "**/*.sh",
                r"\|\|\s*(?:true|:)\b",
                true,
            ),
            sample_rule(
                "PT-CONTAINER-DIGEST",
                "**/Dockerfile*",
                r"(?im)^\s*FROM\s+(?:[a-z0-9._/-]+:[^\s@]+)\s*(?:AS\s+\S+)?\s*$",
                true,
            ),
        ];
        let matcher = RuleMatcher::new(rules, vec![sample_watch()]).expect("compile matcher");

        // Line 0: clean; Line 1: multibyte prefix + .unwrap() -> verify exact UTF-16 column.
        // Line 4: #[cfg(test)] mod tests with .unwrap() must be ignored by PT-RUST-NO-UNWRAP.
        let src = "fn demo() {\n    let 🚀 = parse().unwrap();\n}\n\n#[cfg(test)]\nmod tests {\n    fn ok() { let _ = parse().unwrap(); }\n}\n";

        let outcome = matcher
            .evaluate_document(
                "crates/protocol/src/lib.rs",
                src,
                Some(TextPosition {
                    line: 1,
                    character: 18,
                }),
                true,
                true,
            )
            .await;

        assert!(outcome.has_blocking_diagnostics);
        assert_eq!(outcome.diagnostics.len(), 1);
        let diag = &outcome.diagnostics[0];
        assert_eq!(diag.rule_code, "PT-RUST-NO-UNWRAP");
        let range = diag.range.expect("range");
        let start = range.start.expect("start");
        let end = range.end.expect("end");
        assert_eq!(start.line, 1);
        // "    let 🚀 = parse()" -> 4 + 4 + 2 (UTF-16 surrogate pair for 🚀) + 10 = 20 UTF-16 code units!
        assert_eq!(start.character, 20);
        assert_eq!(end.character, 28);
        assert!(outcome.hover.is_some());
        assert_eq!(
            outcome.hover.as_ref().unwrap().rule_code,
            "PT-RUST-NO-UNWRAP"
        );
        assert!(!outcome.code_actions.is_empty());
        assert!(
            outcome
                .code_actions
                .iter()
                .any(|a| a.kind == "quickfix" && !a.edits.is_empty())
        );
        assert_eq!(outcome.doc_watch_hits.len(), 1);
        assert_eq!(outcome.doc_watch_hits[0].doc_path, "docs/ARCHITECTURE.md");

        // Verify sub-3ms evaluation latency on a 500-line file.
        let large_src = "fn clean_helper() -> i32 { 42 }\n".repeat(500) + "let bad = x.unwrap();\n";
        let t0 = Instant::now();
        let perf_outcome = matcher
            .evaluate_document("server/crates/db/src/lib.rs", &large_src, None, false, true)
            .await;
        let elapsed = t0.elapsed();
        assert_eq!(perf_outcome.diagnostics.len(), 1);
        assert!(
            elapsed < Duration::from_millis(3),
            "evaluation took {:?}, expected < 3ms",
            elapsed
        );

        // Verify Dockerfile digest check and Cargo.toml OpenSSL check.
        let df_hit = matcher
            .evaluate_document(
                "deploy/docker/Dockerfile.server",
                "FROM debian:bookworm-slim\n",
                None,
                false,
                false,
            )
            .await;
        assert_eq!(df_hit.diagnostics.len(), 1);
        assert_eq!(df_hit.diagnostics[0].rule_code, "PT-CONTAINER-DIGEST");

        let df_pinned = matcher
            .evaluate_document(
                "deploy/docker/Dockerfile.server",
                "FROM debian:bookworm-slim@sha256:dd467f03ca5c5581222490e5217e48a262864ccb659be559f8491bbafdc97da0 AS runtime\n",
                None,
                false,
                false,
            )
            .await;
        assert!(df_pinned.diagnostics.is_empty());
    }

    #[tokio::test]
    async fn atomic_reload_and_generation_cas_swap_cleanly() {
        let matcher = RuleMatcher::new(vec![], vec![]).expect("empty matcher");
        assert_eq!(matcher.generation(), 1);

        let new_rule = sample_rule("PT-CUSTOM", "**/*.rs", r"\bpanic!\(", true);
        let gen2 = matcher
            .reload(vec![new_rule.clone()], vec![])
            .await
            .expect("reload");
        assert_eq!(gen2, 2);

        // Stale generation CAS reload must return Ok(None) without overwriting.
        let stale = matcher
            .reload_if_generation(1, vec![], vec![])
            .await
            .expect("stale cas");
        assert_eq!(stale, None);
        assert_eq!(matcher.generation(), 2);

        let eval = matcher
            .evaluate_document("src/main.rs", "panic!(\"boom\");", None, false, false)
            .await;
        assert_eq!(eval.diagnostics.len(), 1);

        let invalid = validate_rule_pattern("BAD", "**/*.rs", "(unclosed");
        assert!(matches!(invalid, Err(GuardrailError::InvalidRegex { .. })));
    }

    #[test]
    fn detects_peer_pane_and_active_task_file_collisions() {
        let peer_other = PaneActivity {
            pane_id: "pane-2".to_string(),
            session_id: "sess-2".to_string(),
            summary: "Refactoring RLS queries".to_string(),
            active_file_path: "./server/crates/db/src/memory.rs".to_string(),
            touched_paths: vec!["server/crates/db/src/scope.rs".to_string()],
            ..Default::default()
        };
        let peer_self = PaneActivity {
            pane_id: "pane-1".to_string(),
            session_id: "sess-1".to_string(),
            active_file_path: "server/crates/db/src/memory.rs".to_string(),
            ..Default::default()
        };
        let open_task = TaskRecord {
            public_id: Uuid::new_v4(),
            tenant_public_id: Uuid::new_v4(),
            board_public_id: Uuid::new_v4(),
            title: "Wire auth interceptor".to_string(),
            description: String::new(),
            plan: String::new(),
            status_code: TaskStatusCode::InProgress,
            priority_code: aa_protocol::enums::PriorityCode::High,
            domain_code: DomainCode::Security,
            assigned_to: "codex".to_string(),
            branch: None,
            touched_paths: vec!["server/crates/auth/src/auth.rs".to_string()],
            gh_item_id: None,
            gh_issue_number: None,
            created_at: time::OffsetDateTime::now_utc(),
            updated_at: time::OffsetDateTime::now_utc(),
        };
        let done_task = TaskRecord {
            status_code: TaskStatusCode::Done,
            touched_paths: vec!["server/crates/db/src/memory.rs".to_string()],
            ..open_task.clone()
        };

        let collisions = check_file_collisions(
            &[
                "server/crates/db/src/memory.rs".to_string(),
                "./server/crates/auth/src/auth.rs".to_string(),
            ],
            Some("pane-1"),
            Some("sess-1"),
            &[peer_self, peer_other],
            &[open_task, done_task],
        );

        assert_eq!(collisions.len(), 2);
        assert!(
            collisions
                .iter()
                .any(|c| c.source == CollisionSource::PeerPane
                    && c.peer_pane_id.as_deref() == Some("pane-2"))
        );
        assert!(
            collisions
                .iter()
                .any(|c| c.source == CollisionSource::ActiveTask
                    && c.task_title.as_deref() == Some("Wire auth interceptor"))
        );
    }
}
