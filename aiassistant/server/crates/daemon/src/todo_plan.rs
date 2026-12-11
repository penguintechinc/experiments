//! Workspace `.TODO` and `.PLAN` markdown importer for Kanban boards.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use aa_db::{BoardRecord, CreateTaskInput, ScopedDb, TaskFilter, TaskRecord, UpdateTaskInput};
use aa_protocol::enums::{DomainCode, PriorityCode, TaskStatusCode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::DaemonError;

const MAX_PLAN_TITLE_CHARS: usize = 120;
const MAX_PLAN_DESCRIPTION_CHARS: usize = 320;
const MAX_TODO_TITLE_CHARS: usize = 110;

/// Summary report emitted after importing workspace `.PLAN` and `.TODO` files onto a board.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoPlanImportReport {
    /// Target Kanban board UUID.
    pub board_id: Uuid,
    /// Canonical filesystem paths of discovered `.PLAN` / `.TODO` sources.
    pub sources_found: Vec<String>,
    /// True when the board's `[PLAN]` task was created or updated during this run.
    pub plan_upserted: bool,
    /// Count of newly created tasks (`.PLAN` + `.TODO`).
    pub created_count: u32,
    /// Count of existing tasks updated (e.g. `[PLAN]` content refresh).
    pub updated_count: u32,
    /// Count of `.TODO` entries skipped because a matching task title already existed.
    pub skipped_duplicates: u32,
    /// Count of `- [x]` / `* [x]` completed entries skipped.
    pub skipped_completed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedPlan {
    pub title: String,
    pub description: String,
    pub plan_markdown: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedTodoItem {
    pub title: String,
    pub description: String,
    pub status: TaskStatusCode,
    pub priority: PriorityCode,
    pub assigned_to: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedTodoFile {
    pub items: Vec<ParsedTodoItem>,
    pub skipped_completed: u32,
}

/// Imports `.PLAN`/`.PLAN.md` and `.TODO`/`.TODO.md` files from `search_roots` into `board`.
pub async fn import_workspace_todo_plan(
    db: &ScopedDb,
    board: &BoardRecord,
    search_roots: &[&Path],
) -> Result<TodoPlanImportReport, DaemonError> {
    let canonical_roots = deduplicate_roots(search_roots).await;

    let mut report = TodoPlanImportReport {
        board_id: board.public_id,
        sources_found: Vec::new(),
        plan_upserted: false,
        created_count: 0,
        updated_count: 0,
        skipped_duplicates: 0,
        skipped_completed: 0,
    };

    let mut plan_files: Vec<(String, String)> = Vec::new();
    let mut todo_files: Vec<(String, String)> = Vec::new();

    for root in &canonical_roots {
        for name in [".PLAN", ".PLAN.md"] {
            let candidate = root.join(name);
            if let Some(content) = read_optional_markdown(&candidate).await? {
                let path_str = candidate.to_string_lossy().into_owned();
                report.sources_found.push(path_str.clone());
                if !content.trim().is_empty() {
                    plan_files.push((path_str, content));
                }
            }
        }
        for name in [".TODO", ".TODO.md"] {
            let candidate = root.join(name);
            if let Some(content) = read_optional_markdown(&candidate).await? {
                let path_str = candidate.to_string_lossy().into_owned();
                report.sources_found.push(path_str.clone());
                if !content.trim().is_empty() {
                    todo_files.push((path_str, content));
                }
            }
        }
    }

    let existing_tasks = db
        .list_tasks(TaskFilter {
            board_public_id: Some(board.public_id),
            ..Default::default()
        })
        .await?;

    let mut existing_plan_task: Option<TaskRecord> = existing_tasks
        .iter()
        .find(|t| {
            t.title
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("[plan]")
        })
        .cloned();

    let mut seen_titles: HashSet<String> = existing_tasks
        .iter()
        .map(|t| normalize_title_key(&t.title))
        .filter(|k| !k.is_empty())
        .collect();

    for (_path, markdown) in plan_files {
        let parsed = parse_plan_markdown(&markdown, &board.name);
        if let Some(ref existing) = existing_plan_task {
            let changed = existing.title != parsed.title
                || existing.description != parsed.description
                || existing.plan != parsed.plan_markdown;
            if changed {
                let updated = db
                    .update_task(
                        existing.public_id,
                        UpdateTaskInput {
                            title: Some(parsed.title.clone()),
                            description: Some(parsed.description.clone()),
                            plan: Some(parsed.plan_markdown.clone()),
                            ..Default::default()
                        },
                    )
                    .await?;
                seen_titles.insert(normalize_title_key(&updated.title));
                existing_plan_task = Some(updated);
                report.plan_upserted = true;
                report.updated_count = report.updated_count.saturating_add(1);
            }
        } else {
            let created = db
                .create_task(CreateTaskInput {
                    board_public_id: board.public_id,
                    title: parsed.title.clone(),
                    description: Some(parsed.description.clone()),
                    plan: Some(parsed.plan_markdown.clone()),
                    status_code: Some(TaskStatusCode::Todo),
                    priority_code: Some(PriorityCode::High),
                    domain_code: Some(DomainCode::Tpm),
                    assigned_to: Some("unassigned".to_string()),
                    ..Default::default()
                })
                .await?;
            seen_titles.insert(normalize_title_key(&created.title));
            existing_plan_task = Some(created);
            report.plan_upserted = true;
            report.created_count = report.created_count.saturating_add(1);
        }
    }

    for (_path, markdown) in todo_files {
        let parsed = parse_todo_markdown(&markdown);
        report.skipped_completed = report
            .skipped_completed
            .saturating_add(parsed.skipped_completed);

        for item in parsed.items {
            let key = normalize_title_key(&item.title);
            if key.is_empty() {
                continue;
            }
            if !seen_titles.insert(key) {
                report.skipped_duplicates = report.skipped_duplicates.saturating_add(1);
                continue;
            }
            db.create_task(CreateTaskInput {
                board_public_id: board.public_id,
                title: item.title,
                description: Some(item.description),
                status_code: Some(item.status),
                priority_code: Some(item.priority),
                domain_code: Some(DomainCode::Tpm),
                assigned_to: Some(item.assigned_to.unwrap_or_else(|| "unassigned".to_string())),
                ..Default::default()
            })
            .await?;
            report.created_count = report.created_count.saturating_add(1);
        }
    }

    Ok(report)
}

async fn deduplicate_roots(search_roots: &[&Path]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for &root in search_roots {
        if root.as_os_str().is_empty() {
            continue;
        }
        let canonical = tokio::fs::canonicalize(root)
            .await
            .unwrap_or_else(|_| root.to_path_buf());
        if seen.insert(canonical.clone()) && canonical.is_dir() {
            out.push(canonical);
        }
    }
    out
}

async fn read_optional_markdown(path: &Path) -> Result<Option<String>, DaemonError> {
    match tokio::fs::metadata(path).await {
        Ok(meta) if meta.is_file() => {
            let text = tokio::fs::read_to_string(path).await?;
            Ok(Some(text))
        }
        Ok(_) => Ok(None),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(DaemonError::Io(err)),
    }
}

pub(crate) fn parse_plan_markdown(markdown: &str, board_name: &str) -> ParsedPlan {
    let heading = markdown
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with('#') && !line.trim_start_matches('#').trim().is_empty())
        .map(|line| line.trim_start_matches('#').trim().to_string())
        .unwrap_or_else(|| format!("Execution Plan — {board_name}"));

    let title = cap_chars(&format!("[PLAN] {heading}"), MAX_PLAN_TITLE_CHARS);

    let mut summary_parts = Vec::new();
    let mut in_fence = false;
    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if is_horizontal_rule(trimmed) {
            continue;
        }
        summary_parts.push(trimmed);
        let joined = summary_parts.join(" ");
        if summary_parts.len() >= 3 || joined.chars().count() >= MAX_PLAN_DESCRIPTION_CHARS {
            break;
        }
    }

    let description = if summary_parts.is_empty() {
        heading
    } else {
        cap_chars(&summary_parts.join(" "), MAX_PLAN_DESCRIPTION_CHARS)
    };

    ParsedPlan {
        title,
        description,
        plan_markdown: markdown.to_string(),
    }
}

pub(crate) fn parse_todo_markdown(markdown: &str) -> ParsedTodoFile {
    let mut items = Vec::new();
    let mut skipped_completed = 0u32;
    let mut current_section = String::new();
    let mut in_fence = false;

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("##") {
            if !rest.starts_with('#') {
                current_section = rest.trim().to_string();
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#')
            && !rest.starts_with('#')
        {
            current_section.clear();
            continue;
        }

        if is_completed_checkbox(trimmed) {
            skipped_completed = skipped_completed.saturating_add(1);
            continue;
        }

        if let Some(bullet_body) = extract_open_checkbox_body(trimmed) {
            if bullet_body.is_empty() {
                continue;
            }
            let (status, priority) = map_section_status_priority(&current_section);
            let (title, assigned_to) = parse_todo_bullet(&bullet_body);
            if title.is_empty() {
                continue;
            }
            items.push(ParsedTodoItem {
                title,
                description: bullet_body,
                status,
                priority,
                assigned_to,
            });
        }
    }

    ParsedTodoFile {
        items,
        skipped_completed,
    }
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let non_space: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    non_space.len() >= 3
        && (non_space.chars().all(|c| c == '-')
            || non_space.chars().all(|c| c == '*')
            || non_space.chars().all(|c| c == '_'))
}

fn is_completed_checkbox(trimmed: &str) -> bool {
    for prefix in ["- [x]", "- [X]", "* [x]", "* [X]"] {
        if let Some(rest) = trimmed.strip_prefix(prefix)
            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
        {
            return true;
        }
    }
    false
}

fn extract_open_checkbox_body(trimmed: &str) -> Option<String> {
    for prefix in ["- [ ]", "* [ ]"] {
        if let Some(rest) = trimmed.strip_prefix(prefix)
            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
        {
            return Some(rest.trim().to_string());
        }
    }
    None
}

fn map_section_status_priority(section: &str) -> (TaskStatusCode, PriorityCode) {
    let lower = section.trim().to_ascii_lowercase();
    if lower.contains("blocked") || lower.contains("decision") {
        (TaskStatusCode::Blocked, PriorityCode::High)
    } else if lower.contains("in progress")
        || lower.contains("in_progress")
        || lower.contains("in-progress")
        || lower.contains("active")
    {
        (TaskStatusCode::InProgress, PriorityCode::High)
    } else if lower.contains("review") {
        (TaskStatusCode::InReview, PriorityCode::Medium)
    } else if lower.contains("later") || lower.contains("backlog") {
        (TaskStatusCode::Backlog, PriorityCode::Low)
    } else {
        (TaskStatusCode::Todo, PriorityCode::Medium)
    }
}

fn parse_todo_bullet(body: &str) -> (String, Option<String>) {
    let mut working = body.trim();
    let mut assigned_to = parse_trailing_owner(working);

    // Strip optional short item marker `(a)` / `(1)` if present.
    if let Some((marker, rest)) = strip_leading_paren(working)
        && is_short_item_marker(marker)
    {
        working = rest.trim_start();
    }

    // Parse leading `(claude, ...)` / `(codex, ...)` / `(agy)` assignee if present.
    if let Some((inner, rest)) = strip_leading_paren(working)
        && let Some(agent) = parse_leading_agent_tag(inner)
    {
        if assigned_to.is_none() {
            assigned_to = Some(agent);
        }
        let trimmed_rest = rest.trim_start();
        if !trimmed_rest.is_empty() {
            working = trimmed_rest;
        }
    }

    let before_owner = trim_owner_suffix(working);
    let clean_title = cap_chars(
        before_owner.trim().trim_end_matches(['—', '-', ' ']),
        MAX_TODO_TITLE_CHARS,
    );
    (clean_title, assigned_to)
}

fn strip_leading_paren(text: &str) -> Option<(&str, &str)> {
    let rest = text.trim_start().strip_prefix('(')?;
    let close_idx = rest.find(')')?;
    let inner = &rest[..close_idx];
    let after = &rest[close_idx + 1..];
    Some((inner, after))
}

fn is_short_item_marker(inner: &str) -> bool {
    let t = inner.trim();
    !t.is_empty() && t.len() <= 2 && t.chars().all(|c| c.is_ascii_alphanumeric())
}

fn parse_leading_agent_tag(inner: &str) -> Option<String> {
    let first = inner.split(',').next()?.trim().to_ascii_lowercase();
    match first.as_str() {
        "claude" | "claude-code" | "claude_code" => Some("claude".to_string()),
        "codex" | "codex-cli" | "codex_cli" => Some("codex".to_string()),
        "agy" | "antigravity" | "gemini" => Some("agy".to_string()),
        "opencode" | "open-code" | "open_code" => Some("opencode".to_string()),
        "orca" => Some("orca".to_string()),
        "human" => Some("human".to_string()),
        _ => None,
    }
}

fn parse_trailing_owner(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let idx = lower.rfind("owner:")?;
    let raw_after = text[idx + "owner:".len()..].trim();
    if raw_after.is_empty() {
        return None;
    }
    let candidate = raw_after
        .split(" — ")
        .next()
        .unwrap_or(raw_after)
        .split(" -- ")
        .next()
        .unwrap_or(raw_after)
        .split(['—', ',', ';'])
        .next()
        .unwrap_or(raw_after)
        .trim();
    if candidate.is_empty()
        || candidate.eq_ignore_ascii_case("unclaimed")
        || candidate.eq_ignore_ascii_case("none")
        || candidate.eq_ignore_ascii_case("tbd")
    {
        None
    } else {
        Some(candidate.to_string())
    }
}

fn trim_owner_suffix(text: &str) -> &str {
    let lower = text.to_ascii_lowercase();
    for sep in [
        " — owner:",
        "— owner:",
        "—owner:",
        " -- owner:",
        "-- owner:",
        " - owner:",
        "- owner:",
        " owner:",
    ] {
        if let Some(idx) = lower.find(sep) {
            return &text[..idx];
        }
    }
    text
}

fn normalize_title_key(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn cap_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars.saturating_sub(3)).collect();
    let clean_prefix = prefix.trim_end();
    format!("{clean_prefix}...")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plan_heading_summary_and_caps_title() {
        let md = "# Architecture & Delivery Plan: Multi-Worktree Orchestration With Very Long Extra Details Beyond One Hundred Twenty Characters Here\n\n---\nFirst paragraph describing goals.\nSecond line with details.\n";
        let parsed = parse_plan_markdown(md, "demo-repo");
        assert!(
            parsed
                .title
                .starts_with("[PLAN] Architecture & Delivery Plan:")
        );
        assert!(parsed.title.chars().count() <= MAX_PLAN_TITLE_CHARS);
        assert!(parsed.title.ends_with("..."));
        assert_eq!(
            parsed.description,
            "First paragraph describing goals. Second line with details."
        );
        assert_eq!(parsed.plan_markdown, md);

        let fallback = parse_plan_markdown("Just plain notes without a heading.\n", "demo-repo");
        assert_eq!(fallback.title, "[PLAN] Execution Plan — demo-repo");
        assert_eq!(fallback.description, "Just plain notes without a heading.");
    }

    #[test]
    fn parses_todo_sections_statuses_assignees_and_skips_completed() {
        let todo_md = r#"
# Open work

## DONE
- [x] Finished item one
* [X] Finished item two

## Decisions needed (human)
- [ ] (a) PR #224 blocked on review — owner: unclaimed — added 2026-11-06
- [ ] Approve release branch policy — owner: alice — added 2026-11-07

## Blocked
* [ ] Wait on upstream schema — owner: bob

## In progress
- [ ] (claude, 2026-12-01) Wire worktree-canonical git discovery across linked checkouts

## In Review
- [ ] Verify OIDC token refresh path

## Later
- [ ] Clean up legacy scripts — owner: codex

## Backlog
- [ ] Long backlog entry that exceeds one hundred and ten characters so we confirm clean truncation happens without breaking UTF-8 boundaries or repeating

## Next
- [ ] Default todo task
"#;

        let parsed = parse_todo_markdown(todo_md);
        assert_eq!(parsed.skipped_completed, 2);
        assert_eq!(parsed.items.len(), 8);

        assert_eq!(parsed.items[0].title, "PR #224 blocked on review");
        assert_eq!(parsed.items[0].status, TaskStatusCode::Blocked);
        assert_eq!(parsed.items[0].priority, PriorityCode::High);
        assert_eq!(parsed.items[0].assigned_to, None);
        assert!(parsed.items[0].description.contains("owner: unclaimed"));

        assert_eq!(parsed.items[1].title, "Approve release branch policy");
        assert_eq!(parsed.items[1].status, TaskStatusCode::Blocked);
        assert_eq!(parsed.items[1].assigned_to.as_deref(), Some("alice"));

        assert_eq!(parsed.items[2].status, TaskStatusCode::Blocked);
        assert_eq!(parsed.items[2].assigned_to.as_deref(), Some("bob"));

        assert_eq!(
            parsed.items[3].title,
            "Wire worktree-canonical git discovery across linked checkouts"
        );
        assert_eq!(parsed.items[3].status, TaskStatusCode::InProgress);
        assert_eq!(parsed.items[3].priority, PriorityCode::High);
        assert_eq!(parsed.items[3].assigned_to.as_deref(), Some("claude"));

        assert_eq!(parsed.items[4].status, TaskStatusCode::InReview);
        assert_eq!(parsed.items[4].priority, PriorityCode::Medium);

        assert_eq!(parsed.items[5].title, "Clean up legacy scripts");
        assert_eq!(parsed.items[5].status, TaskStatusCode::Backlog);
        assert_eq!(parsed.items[5].priority, PriorityCode::Low);
        assert_eq!(parsed.items[5].assigned_to.as_deref(), Some("codex"));

        assert!(parsed.items[6].title.chars().count() <= MAX_TODO_TITLE_CHARS);
        assert!(parsed.items[6].title.ends_with("..."));
        assert_eq!(parsed.items[6].status, TaskStatusCode::Backlog);

        assert_eq!(parsed.items[7].title, "Default todo task");
        assert_eq!(parsed.items[7].status, TaskStatusCode::Todo);
        assert_eq!(parsed.items[7].priority, PriorityCode::Medium);
    }
}
