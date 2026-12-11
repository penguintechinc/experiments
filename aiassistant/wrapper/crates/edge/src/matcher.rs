//! Sub-3ms local `GlobSet` + `RegexSet` rule evaluator, documentation-watch
//! matcher, and cross-pane/task collision radar operating directly against the L1 snapshot.

use std::collections::{BTreeSet, HashSet};
use std::time::Instant;

use aa_protocol::enums::{RecordStatus, TaskStatusCode};
use aa_protocol::proto::{
    CodeAction, Diagnostic, DocWatch, DocWatchHit, HoverInfo, MemoryRecord, PaneActivity,
    RuleRecord, TaskRecord, TextEdit, TextPosition, TextRange,
};
use globset::{Glob, GlobSet, GlobSetBuilder};
use metrics::{counter, histogram};
use regex::{Regex, RegexSet};
use uuid::Uuid;

use crate::error::EdgeError;

/// Outcome produced by [`LocalRuleMatcher::evaluate_document`].
#[derive(Debug, Clone, Default)]
pub struct LocalEvaluateOutcome {
    /// Normalized evaluated file path.
    pub file_path: String,
    /// Line- and UTF-16-column-accurate rule diagnostics.
    pub diagnostics: Vec<Diagnostic>,
    /// Optional contextual hover card enriched with peer pane/task owners and lessons.
    pub hover: Option<HoverInfo>,
    /// Suggested quick-fix and source code actions.
    pub code_actions: Vec<CodeAction>,
    /// Matched active rules.
    pub matched_rules: Vec<RuleRecord>,
    /// Triggered documentation watch alerts.
    pub doc_watch_hits: Vec<DocWatchHit>,
    /// True when any matched diagnostic came from a blocking rule.
    pub has_blocking_diagnostics: bool,
    /// Wall-clock evaluation duration in milliseconds.
    pub evaluation_ms: u64,
}

/// Optional contextual enrichment passed into local document evaluation so hover
/// cards surface active peer pane owners, open tasks, and matching team lessons.
#[derive(Debug, Clone, Default)]
pub struct EvaluationContext<'a> {
    /// Recent cross-pane activities cached on the edge.
    pub recent_activities: &'a [PaneActivity],
    /// Open Kanban tasks cached on the edge.
    pub open_tasks: &'a [TaskRecord],
    /// Pinned/cached team memories & lessons.
    pub pinned_memories: &'a [MemoryRecord],
    /// Current pane ID (excluded from peer-pane collision warnings).
    pub current_pane_id: Option<&'a str>,
    /// Current session ID (excluded from peer-pane collision warnings).
    pub current_session_id: Option<&'a str>,
    /// Optional cursor position in zero-based LSP coordinates for hover cards.
    pub cursor: Option<TextPosition>,
    /// Enables contextual hover card synthesis.
    pub include_hover: bool,
    /// Enables quick-fix and doc-watch code action synthesis.
    pub include_code_actions: bool,
    /// Enables documentation-watch staleness matching.
    pub check_doc_watches: bool,
}

/// Cross-pane or open-task file collision warning surfaced on `PreToolUse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalCollision {
    /// Normalized colliding file path.
    pub path: String,
    /// Peer pane ID if conflict originates from another pane.
    pub peer_pane_id: Option<String>,
    /// Task ID if conflict originates from an open task.
    pub task_id: Option<String>,
    /// Human-readable collision summary.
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

/// Pre-compiled immutable rule and doc-watch snapshot for `<3ms` local evaluation.
pub struct LocalRuleMatcher {
    generation: u64,
    rules: Vec<CompiledRule>,
    glob_set: GlobSet,
    regex_set: RegexSet,
    doc_watches: Vec<CompiledDocWatch>,
}

impl std::fmt::Debug for LocalRuleMatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalRuleMatcher")
            .field("generation", &self.generation)
            .field("rule_count", &self.rules.len())
            .field("doc_watch_count", &self.doc_watches.len())
            .finish()
    }
}

impl Default for LocalRuleMatcher {
    fn default() -> Self {
        Self {
            generation: 0,
            rules: Vec::new(),
            glob_set: GlobSet::empty(),
            regex_set: RegexSet::empty(),
            doc_watches: Vec::new(),
        }
    }
}

impl LocalRuleMatcher {
    /// Compiles active [`RuleRecord`] and [`DocWatch`] lists into combined `GlobSet`
    /// and `RegexSet` DFAs. Invalid individual patterns are skipped with warnings
    /// only when compiling bulk snapshots, or rejected via [`Self::compile_strict`].
    pub fn compile_strict(
        generation: u64,
        rules: Vec<RuleRecord>,
        doc_watches: Vec<DocWatch>,
    ) -> Result<Self, EdgeError> {
        let active_status = RecordStatus::Active.as_i32();
        let mut compiled_rules = Vec::new();
        let mut glob_builder = GlobSetBuilder::new();
        let mut regex_patterns = Vec::new();

        for rule in rules {
            if rule.status_code != 0 && rule.status_code != active_status {
                continue;
            }
            let glob = compile_glob(&rule.code, &rule.pattern_glob)?;
            let regex = Regex::new(&rule.match_expression).map_err(|err| EdgeError::Pattern {
                label: rule.code.clone(),
                pattern: rule.match_expression.clone(),
                reason: err.to_string(),
            })?;
            glob_builder.add(glob);
            regex_patterns.push(rule.match_expression.clone());
            compiled_rules.push(CompiledRule {
                record: rule,
                regex,
            });
        }

        let glob_set = glob_builder.build().map_err(|err| EdgeError::Pattern {
            label: "rule_glob_set".to_string(),
            pattern: "<combined>".to_string(),
            reason: err.to_string(),
        })?;

        let regex_set = RegexSet::new(&regex_patterns).map_err(|err| EdgeError::Pattern {
            label: "rule_regex_set".to_string(),
            pattern: "<combined>".to_string(),
            reason: err.to_string(),
        })?;

        let mut compiled_watches = Vec::new();
        for watch in doc_watches {
            if watch.status_code != 0 && watch.status_code != active_status {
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
            let watch_glob_set = wb.build().map_err(|err| EdgeError::Pattern {
                label: watch.doc_path.clone(),
                pattern: "<watched_code_globs>".to_string(),
                reason: err.to_string(),
            })?;
            compiled_watches.push(CompiledDocWatch {
                watch,
                glob_set: watch_glob_set,
            });
        }

        Ok(Self {
            generation,
            rules: compiled_rules,
            glob_set,
            regex_set,
            doc_watches: compiled_watches,
        })
    }

    /// Compiles a snapshot resiliently for edge snapshots, logging and skipping any
    /// malformed regex/glob entry rather than dropping all remaining rules.
    pub fn compile_resilient(
        generation: u64,
        rules: Vec<RuleRecord>,
        doc_watches: Vec<DocWatch>,
    ) -> Self {
        let active_status = RecordStatus::Active.as_i32();
        let mut compiled_rules = Vec::new();
        let mut glob_builder = GlobSetBuilder::new();
        let mut regex_patterns = Vec::new();

        for rule in rules {
            if rule.status_code != 0 && rule.status_code != active_status {
                continue;
            }
            let Ok(glob) = compile_glob(&rule.code, &rule.pattern_glob) else {
                tracing::warn!(rule_code = %rule.code, glob = %rule.pattern_glob, "skipping invalid rule glob");
                continue;
            };
            let Ok(regex) = Regex::new(&rule.match_expression) else {
                tracing::warn!(rule_code = %rule.code, expr = %rule.match_expression, "skipping invalid rule regex");
                continue;
            };
            glob_builder.add(glob);
            regex_patterns.push(rule.match_expression.clone());
            compiled_rules.push(CompiledRule {
                record: rule,
                regex,
            });
        }

        let glob_set = glob_builder.build().unwrap_or_else(|err| {
            tracing::warn!(error = %err, "edge rule globset fallback empty");
            GlobSet::empty()
        });
        let regex_set = RegexSet::new(&regex_patterns).unwrap_or_else(|err| {
            tracing::warn!(error = %err, "edge rule regexset fallback empty");
            RegexSet::empty()
        });

        let mut compiled_watches = Vec::new();
        for watch in doc_watches {
            if watch.status_code != 0 && watch.status_code != active_status {
                continue;
            }
            let mut wb = GlobSetBuilder::new();
            let mut added = 0_usize;
            for raw_glob in &watch.watched_code_globs {
                let trimmed = raw_glob.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(g) = compile_glob(&watch.doc_path, trimmed) {
                    wb.add(g);
                    added += 1;
                }
            }
            if added > 0
                && let Ok(watch_glob_set) = wb.build()
            {
                compiled_watches.push(CompiledDocWatch {
                    watch,
                    glob_set: watch_glob_set,
                });
            }
        }

        Self {
            generation,
            rules: compiled_rules,
            glob_set,
            regex_set,
            doc_watches: compiled_watches,
        }
    }

    /// Returns the snapshot generation number compiled into this matcher.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the number of active compiled rules.
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// Returns the number of active compiled documentation watches.
    pub fn doc_watch_count(&self) -> usize {
        self.doc_watches.len()
    }

    /// Evaluates a document against compiled rules, doc watches, active peer panes/tasks,
    /// and matching team lessons in a single lock-free `<3ms` pass.
    pub fn evaluate_document(
        &self,
        file_path: &str,
        content: &str,
        ctx: &EvaluationContext<'_>,
    ) -> LocalEvaluateOutcome {
        let cursor = ctx.cursor;
        let include_hover = ctx.include_hover;
        let include_code_actions = ctx.include_code_actions;
        let check_doc_watches = ctx.check_doc_watches;
        let start = Instant::now();
        let normalized_path = normalize_path(file_path);

        let glob_matches: HashSet<usize> = self
            .glob_set
            .matches(&normalized_path)
            .into_iter()
            .collect();

        let mut diagnostics = Vec::new();
        let mut matched_rules = Vec::new();
        let mut code_actions = Vec::new();
        let mut has_blocking_diagnostics = false;

        if !glob_matches.is_empty() && !content.is_empty() {
            let regex_matches = self.regex_set.matches(content);
            let mut candidate_indices: Vec<usize> = regex_matches
                .into_iter()
                .filter(|idx| glob_matches.contains(idx))
                .collect();
            candidate_indices.sort_unstable();

            if !candidate_indices.is_empty() {
                let line_index = LineIndex::new(content);
                let test_block_byte = find_cfg_test_start_byte(content);

                for idx in candidate_indices {
                    let compiled = &self.rules[idx];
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
                            source: "aa-edge".to_string(),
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
            self.check_doc_watches(std::slice::from_ref(&normalized_path))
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
            build_hover_info(
                &normalized_path,
                cursor,
                &diagnostics,
                &matched_rules,
                &doc_watch_hits,
                ctx,
            )
        } else {
            None
        };

        let elapsed = start.elapsed();
        let evaluation_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        histogram!("aa_edge_evaluate_seconds").record(elapsed.as_secs_f64());
        counter!("aa_edge_evaluations_total").increment(1);

        LocalEvaluateOutcome {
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

    /// Matches changed workspace paths against compiled documentation watches.
    pub fn check_doc_watches(&self, changed_paths: &[String]) -> Vec<DocWatchHit> {
        let normalized_changed: Vec<String> = changed_paths
            .iter()
            .map(|p| normalize_path(p))
            .filter(|p| !p.is_empty())
            .collect();
        if normalized_changed.is_empty() {
            return Vec::new();
        }

        let mut hits = Vec::new();
        for compiled in &self.doc_watches {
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

    /// Evaluates candidate file paths against compiled rules for path-only matching
    /// (used when `PreToolUse` does not yet have full document contents).
    pub fn matching_rules_for_paths(&self, paths: &[String]) -> Vec<RuleRecord> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for raw in paths {
            let norm = normalize_path(raw);
            if norm.is_empty() {
                continue;
            }
            for idx in self.glob_set.matches(&norm) {
                let rule = &self.rules[idx].record;
                if seen.insert(rule.id.clone()) {
                    out.push(rule.clone());
                }
            }
        }
        out
    }
}

/// Detects cross-pane and active-task file collisions directly from L1 cached state.
pub fn detect_file_collisions(
    candidate_paths: &[String],
    current_pane_id: Option<&str>,
    current_session_id: Option<&str>,
    peer_activities: &[PaneActivity],
    open_tasks: &[TaskRecord],
) -> Vec<LocalCollision> {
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
            if norm.is_empty() || !path_matches_any_candidate(&norm, &candidate_set) {
                continue;
            }
            let dedup_key = (norm.clone(), format!("pane:{}", peer.pane_id));
            if !seen_keys.insert(dedup_key) {
                continue;
            }
            collisions.push(LocalCollision {
                path: norm.clone(),
                peer_pane_id: Some(peer.pane_id.clone()),
                task_id: None,
                summary: format!(
                    "File `{norm}` is currently active in peer pane `{}` ({})",
                    peer.pane_id, peer.summary
                ),
            });
        }
    }

    for task in open_tasks {
        if let Ok(status) = TaskStatusCode::try_from(task.task_status)
            && matches!(status, TaskStatusCode::Done | TaskStatusCode::Cancelled)
        {
            continue;
        }
        for raw in &task.linked_files {
            let norm = normalize_path(raw);
            if norm.is_empty() || !path_matches_any_candidate(&norm, &candidate_set) {
                continue;
            }
            let dedup_key = (norm.clone(), format!("task:{}", task.id));
            if !seen_keys.insert(dedup_key) {
                continue;
            }
            let owner = if task.assignee_user_id.trim().is_empty() {
                "unassigned".to_string()
            } else {
                task.assignee_user_id.clone()
            };
            collisions.push(LocalCollision {
                path: norm.clone(),
                peer_pane_id: None,
                task_id: Some(task.id.clone()),
                summary: format!(
                    "File `{norm}` is linked to open task `{}` (owner: {owner})",
                    task.title
                ),
            });
        }
    }

    collisions
}

/// Normalizes a workspace or filesystem path for deterministic glob and collision matching.
pub fn normalize_path(raw: &str) -> String {
    let mut cleaned = raw.trim().replace('\\', "/");
    while let Some(stripped) = cleaned.strip_prefix("./") {
        cleaned = stripped.to_string();
    }
    cleaned.trim_start_matches('/').to_string()
}

fn path_matches_any_candidate(norm: &str, candidates: &BTreeSet<&str>) -> bool {
    if candidates.contains(norm) {
        return true;
    }
    candidates
        .iter()
        .any(|cand| cand.ends_with(&format!("/{norm}")) || norm.ends_with(&format!("/{cand}")))
}

fn compile_glob(label: &str, raw_glob: &str) -> Result<Glob, EdgeError> {
    let normalized = raw_glob.trim().replace('\\', "/");
    Glob::new(&normalized).map_err(|err| EdgeError::Pattern {
        label: label.to_string(),
        pattern: raw_glob.to_string(),
        reason: err.to_string(),
    })
}

fn build_hover_info(
    normalized_path: &str,
    cursor: Option<TextPosition>,
    diagnostics: &[Diagnostic],
    matched_rules: &[RuleRecord],
    doc_watch_hits: &[DocWatchHit],
    ctx: &EvaluationContext<'_>,
) -> Option<HoverInfo> {
    let pos = cursor?;

    let mut owner_notes = Vec::new();
    for peer in ctx.recent_activities {
        let same_pane = ctx
            .current_pane_id
            .filter(|p| !p.is_empty())
            .is_some_and(|p| p == peer.pane_id);
        if same_pane {
            continue;
        }
        let matches_peer = std::iter::once(&peer.active_file_path)
            .chain(peer.touched_paths.iter())
            .map(|p| normalize_path(p))
            .any(|p| {
                !p.is_empty()
                    && (p == normalized_path || normalized_path.ends_with(&format!("/{p}")))
            });
        if matches_peer {
            owner_notes.push(format!(
                "- **Peer Pane `{}`**: {}",
                peer.pane_id, peer.summary
            ));
        }
    }

    for task in ctx.open_tasks {
        let matches_task = task
            .linked_files
            .iter()
            .map(|p| normalize_path(p))
            .any(|p| {
                !p.is_empty()
                    && (p == normalized_path || normalized_path.ends_with(&format!("/{p}")))
            });
        if matches_task {
            let owner = if task.assignee_user_id.trim().is_empty() {
                "unassigned"
            } else {
                task.assignee_user_id.as_str()
            };
            owner_notes.push(format!("- **Task `{}`** (owner: `{owner}`)", task.title));
        }
    }

    let matching_lessons: Vec<&MemoryRecord> = ctx
        .pinned_memories
        .iter()
        .filter(|mem| {
            mem.file_refs.iter().any(|r| {
                let norm = normalize_path(r);
                !norm.is_empty()
                    && (norm == normalized_path || normalized_path.ends_with(&format!("/{norm}")))
            })
        })
        .take(3)
        .collect();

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
        let mut body = format!(
            "**{}** (`{}`)\n\n{}\n\nSource: `{}`",
            diag.rule_code, diag.source, desc, diag.file_path
        );
        if !owner_notes.is_empty() {
            body.push_str("\n\n**Active Ownership:**\n");
            body.push_str(&owner_notes.join("\n"));
        }
        if !matching_lessons.is_empty() {
            body.push_str("\n\n**Team Lessons:**\n");
            for mem in &matching_lessons {
                body.push_str(&format!("- **{}**: {}\n", mem.title, mem.content));
            }
        }
        return Some(HoverInfo {
            title: diag.message.clone(),
            markdown_body: body,
            range: diag.range,
            rule_id: diag.rule_id.clone(),
            rule_code: diag.rule_code.clone(),
            severity_code: diag.severity_code,
            related_memory_ids: matching_lessons.iter().map(|m| m.id.clone()).collect(),
            doc_watch_ids: doc_watch_hits.iter().map(|h| h.watch_id.clone()).collect(),
        });
    }

    if !owner_notes.is_empty() || !matching_lessons.is_empty() || !doc_watch_hits.is_empty() {
        let mut sections = Vec::new();
        if !owner_notes.is_empty() {
            sections.push(format!("**Active Ownership:**\n{}", owner_notes.join("\n")));
        }
        if !matching_lessons.is_empty() {
            let lessons = matching_lessons
                .iter()
                .map(|m| format!("- **{}**: {}", m.title, m.content))
                .collect::<Vec<_>>()
                .join("\n");
            sections.push(format!("**Team Lessons:**\n{lessons}"));
        }
        if let Some(first_watch) = doc_watch_hits.first() {
            sections.push(format!("**Doc Watch:** {}", first_watch.reason));
        }
        return Some(HoverInfo {
            title: format!("Agentic Assistant: {normalized_path}"),
            markdown_body: sections.join("\n\n"),
            range: Some(TextRange {
                start: Some(pos),
                end: Some(pos),
            }),
            rule_id: String::new(),
            rule_code: doc_watch_hits
                .first()
                .map(|_| "DOC-WATCH".to_string())
                .unwrap_or_else(|| "AA-CONTEXT".to_string()),
            severity_code: doc_watch_hits.first().map(|h| h.severity_code).unwrap_or(2),
            related_memory_ids: matching_lessons.iter().map(|m| m.id.clone()).collect(),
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
        "PT-RUST-NO-UNWRAP" if matched_text.starts_with(".unwrap") => {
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
        return (cursor.character >= start.character && cursor.character <= end.character)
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
