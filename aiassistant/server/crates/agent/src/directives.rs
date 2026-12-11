//! Deterministic inline directive parser extracting `[[EA: ...]]` and
//! `[[TPM: ...]]` memory, task, lesson, and package commands from turn output.

use std::str::FromStr;
use std::sync::LazyLock;

use aa_protocol::enums::{DomainCode, LessonKindCode, NoteKindCode, PriorityCode, ScopeCode};
use regex::Regex;
use serde::{Deserialize, Serialize};

static DIRECTIVE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\[\[\s*(EA|TPM)\s*:\s*([^\[\]]+?)\s*\]\]").unwrap_or_else(|_| empty_fallback())
});

fn empty_fallback() -> Regex {
    match Regex::new(r"^\b$") {
        Ok(re) => re,
        Err(err) => panic!("fallback regex must compile: {err}"),
    }
}

/// Structured sidecar action parsed deterministically from inline `[[EA: ...]]`
/// or `[[TPM: ...]]` directives in agent output or user prompts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SidecarAction {
    /// `[[EA: pref | ...]]` upserts a user/team/workspace preference.
    UpsertPreference {
        /// Stable topic key used for contradiction matching.
        key: String,
        /// Human-readable title.
        title: String,
        /// Preference body text.
        content: String,
        /// Optional visibility scope override.
        scope: Option<ScopeCode>,
    },
    /// `[[EA: fact | ...]]` records a fact memory.
    CreateFact {
        /// Short fact title.
        title: String,
        /// Fact body text.
        content: String,
        /// Optional visibility scope override.
        scope: Option<ScopeCode>,
        /// Extracted tags.
        tags: Vec<String>,
    },
    /// `[[EA: note | ...]]` records a structured decision or context note.
    CreateNote {
        /// Note title.
        title: String,
        /// Note content.
        content: String,
        /// Note category code.
        kind: NoteKindCode,
    },
    /// `[[EA: remind | ...]]` creates an EA reminder task.
    CreateReminder {
        /// Reminder title.
        title: String,
        /// Reminder details.
        content: String,
        /// Task priority code.
        priority: PriorityCode,
    },
    /// `[[TPM: lesson | ...]]` creates a shared team/workspace lesson.
    CreateLesson {
        /// Lesson category code.
        kind: LessonKindCode,
        /// Short lesson title.
        title: String,
        /// Lesson guidance body.
        content: String,
        /// Optional visibility scope override.
        scope: Option<ScopeCode>,
        /// Optional classification tags.
        tags: Vec<String>,
    },
    /// `[[TPM: package | ...]]` creates a candidate `SKILL.md` package.
    CreatePackage {
        /// Safe kebab-case package slug.
        slug: String,
        /// Display name.
        name: String,
        /// Short summary description.
        summary: String,
        /// Markdown skill body.
        instructions_markdown: String,
    },
    /// `[[TPM: task | ...]]` creates a TPM Kanban task.
    CreateTask {
        /// Task title.
        title: String,
        /// Task description.
        description: String,
        /// Task priority code.
        priority: PriorityCode,
        /// Task domain code.
        domain: DomainCode,
    },
    /// `[[TPM: done | ...]]` marks an existing Kanban task `Done`.
    CompleteTask {
        /// Target task UUID or exact/prefix title.
        target: String,
        /// Optional completion note appended to the task.
        resolution_note: Option<String>,
    },
}

/// Deterministically parses all `[[EA: pref|fact|note|remind | ...]]` and
/// `[[TPM: lesson|package|task|done | ...]]` markers from `text`.
pub fn parse_inline_directives(text: &str) -> Vec<SidecarAction> {
    let mut actions = Vec::new();
    for caps in DIRECTIVE_RE.captures_iter(text) {
        let Some(ns_match) = caps.get(1) else {
            continue;
        };
        let Some(body_match) = caps.get(2) else {
            continue;
        };
        let namespace = ns_match.as_str().trim().to_ascii_uppercase();
        let parts: Vec<&str> = body_match
            .as_str()
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() < 2 {
            continue;
        }

        let verb = parts[0].to_ascii_lowercase();
        let args = &parts[1..];
        let parsed = match (namespace.as_str(), verb.as_str()) {
            ("EA", "pref" | "preference") => parse_ea_pref(args),
            ("EA", "fact") => parse_ea_fact(args),
            ("EA", "note") => parse_ea_note(args),
            ("EA", "remind" | "reminder") => parse_ea_remind(args),
            ("TPM", "lesson") => parse_tpm_lesson(args),
            ("TPM", "package" | "skill") => parse_tpm_package(args),
            ("TPM", "task") => parse_tpm_task(args),
            ("TPM", "done") => parse_tpm_done(args),
            _ => None,
        };
        if let Some(action) = parsed {
            actions.push(action);
        }
    }
    actions
}

#[derive(Default)]
struct ParsedMeta<'a> {
    scope: Option<ScopeCode>,
    priority: Option<PriorityCode>,
    note_kind: Option<NoteKindCode>,
    key: Option<String>,
    title: Option<String>,
    tags: Vec<String>,
    positional: Vec<&'a str>,
}

fn extract_kv_meta<'a>(args: &[&'a str]) -> ParsedMeta<'a> {
    let mut meta = ParsedMeta::default();

    for raw in args {
        if let Some((k, v)) = raw.split_once('=') {
            let k_norm = k.trim().to_ascii_lowercase();
            let v_trim = v.trim();
            if !v_trim.is_empty() {
                match k_norm.as_str() {
                    "scope" => {
                        if let Ok(s) = ScopeCode::from_str(v_trim) {
                            meta.scope = Some(s);
                            continue;
                        }
                    }
                    "priority" => {
                        if let Ok(p) = PriorityCode::from_str(v_trim) {
                            meta.priority = Some(p);
                            continue;
                        }
                    }
                    "kind" => {
                        if let Ok(nk) = NoteKindCode::from_str(v_trim) {
                            meta.note_kind = Some(nk);
                            continue;
                        }
                    }
                    "key" => {
                        meta.key = Some(v_trim.to_string());
                        continue;
                    }
                    "title" => {
                        meta.title = Some(v_trim.to_string());
                        continue;
                    }
                    "tags" => {
                        meta.tags.extend(
                            v_trim
                                .split(',')
                                .map(str::trim)
                                .filter(|t| !t.is_empty())
                                .map(ToString::to_string),
                        );
                        continue;
                    }
                    _ => {}
                }
            }
        }
        meta.positional.push(*raw);
    }

    meta
}

fn parse_ea_pref(args: &[&str]) -> Option<SidecarAction> {
    let meta = extract_kv_meta(args);
    let (key, title, content) = match meta.positional.as_slice() {
        [] => return None,
        [only] => {
            let derived = meta.key.unwrap_or_else(|| slugify(only, 40));
            let title_val = meta.title.unwrap_or_else(|| derived.clone());
            (derived, title_val, (*only).to_string())
        }
        [first, rest @ ..] => {
            let body = rest.join(" | ");
            let k = meta.key.unwrap_or_else(|| (*first).to_string());
            let t = meta.title.unwrap_or_else(|| (*first).to_string());
            (k, t, body)
        }
    };
    Some(SidecarAction::UpsertPreference {
        key,
        title,
        content,
        scope: meta.scope,
    })
}

fn parse_ea_fact(args: &[&str]) -> Option<SidecarAction> {
    let meta = extract_kv_meta(args);
    let (title, content) = match meta.positional.as_slice() {
        [] => return None,
        [only] => (
            meta.title.unwrap_or_else(|| summarize_title(only, 64)),
            (*only).to_string(),
        ),
        [first, rest @ ..] => (
            meta.title.unwrap_or_else(|| (*first).to_string()),
            rest.join(" | "),
        ),
    };
    Some(SidecarAction::CreateFact {
        title,
        content,
        scope: meta.scope,
        tags: meta.tags,
    })
}

fn parse_ea_note(args: &[&str]) -> Option<SidecarAction> {
    let meta = extract_kv_meta(args);
    let (title, content) = match meta.positional.as_slice() {
        [] => return None,
        [only] => (
            meta.title.unwrap_or_else(|| summarize_title(only, 64)),
            (*only).to_string(),
        ),
        [first, rest @ ..] => (
            meta.title.unwrap_or_else(|| (*first).to_string()),
            rest.join(" | "),
        ),
    };
    Some(SidecarAction::CreateNote {
        title,
        content,
        kind: meta.note_kind.unwrap_or(NoteKindCode::Context),
    })
}

fn parse_ea_remind(args: &[&str]) -> Option<SidecarAction> {
    let meta = extract_kv_meta(args);
    let (title, content) = match meta.positional.as_slice() {
        [] => return None,
        [only] => (
            meta.title.unwrap_or_else(|| summarize_title(only, 80)),
            (*only).to_string(),
        ),
        [first, rest @ ..] => (
            meta.title.unwrap_or_else(|| (*first).to_string()),
            rest.join(" | "),
        ),
    };
    Some(SidecarAction::CreateReminder {
        title,
        content,
        priority: meta.priority.unwrap_or(PriorityCode::Medium),
    })
}

fn parse_tpm_lesson(args: &[&str]) -> Option<SidecarAction> {
    let mut meta = extract_kv_meta(args);
    let pos = meta.positional;
    if pos.is_empty() {
        return None;
    }

    let (kind, title, content) = if pos.len() >= 3 {
        if let Some((parsed_kind, extra_tag)) = parse_lesson_kind(pos[0]) {
            if let Some(t) = extra_tag {
                meta.tags.push(t.to_string());
            }
            (
                parsed_kind,
                meta.title.unwrap_or_else(|| pos[1].to_string()),
                pos[2..].join(" | "),
            )
        } else {
            (
                LessonKindCode::Convention,
                meta.title.unwrap_or_else(|| pos[0].to_string()),
                pos[1..].join(" | "),
            )
        }
    } else if pos.len() == 2 {
        if let Some((parsed_kind, extra_tag)) = parse_lesson_kind(pos[0]) {
            if let Some(t) = extra_tag {
                meta.tags.push(t.to_string());
            }
            (
                parsed_kind,
                meta.title.unwrap_or_else(|| summarize_title(pos[1], 64)),
                pos[1].to_string(),
            )
        } else {
            (
                LessonKindCode::Convention,
                meta.title.unwrap_or_else(|| pos[0].to_string()),
                pos[1].to_string(),
            )
        }
    } else {
        (
            LessonKindCode::Convention,
            meta.title.unwrap_or_else(|| summarize_title(pos[0], 64)),
            pos[0].to_string(),
        )
    };

    Some(SidecarAction::CreateLesson {
        kind,
        title,
        content,
        scope: meta.scope,
        tags: meta.tags,
    })
}

fn parse_tpm_package(args: &[&str]) -> Option<SidecarAction> {
    let meta = extract_kv_meta(args);
    match meta.positional.as_slice() {
        [] => None,
        [only] => {
            let name = meta.title.unwrap_or_else(|| summarize_title(only, 64));
            let slug = slugify(&name, 48);
            Some(SidecarAction::CreatePackage {
                slug,
                name,
                summary: summarize_title(only, 140),
                instructions_markdown: (*only).to_string(),
            })
        }
        [slug_or_name, body] => {
            let slug = slugify(slug_or_name, 48);
            let name = meta.title.unwrap_or_else(|| (*slug_or_name).to_string());
            Some(SidecarAction::CreatePackage {
                slug,
                name,
                summary: summarize_title(body, 140),
                instructions_markdown: (*body).to_string(),
            })
        }
        [slug_raw, name_raw, rest @ ..] => {
            let body = rest.join(" | ");
            let slug = slugify(slug_raw, 48);
            Some(SidecarAction::CreatePackage {
                slug,
                name: meta.title.unwrap_or_else(|| (*name_raw).to_string()),
                summary: summarize_title(&body, 140),
                instructions_markdown: body,
            })
        }
    }
}

fn parse_tpm_task(args: &[&str]) -> Option<SidecarAction> {
    let meta = extract_kv_meta(args);
    let (title, description) = match meta.positional.as_slice() {
        [] => return None,
        [only] => (
            meta.title.unwrap_or_else(|| (*only).to_string()),
            String::new(),
        ),
        [first, rest @ ..] => (
            meta.title.unwrap_or_else(|| (*first).to_string()),
            rest.join(" | "),
        ),
    };
    Some(SidecarAction::CreateTask {
        title,
        description,
        priority: meta.priority.unwrap_or(PriorityCode::Medium),
        domain: DomainCode::Tpm,
    })
}

fn parse_tpm_done(args: &[&str]) -> Option<SidecarAction> {
    let meta = extract_kv_meta(args);
    match meta.positional.as_slice() {
        [] => None,
        [target] => Some(SidecarAction::CompleteTask {
            target: (*target).to_string(),
            resolution_note: None,
        }),
        [target, rest @ ..] => Some(SidecarAction::CompleteTask {
            target: (*target).to_string(),
            resolution_note: Some(rest.join(" | ")),
        }),
    }
}

fn parse_lesson_kind(raw: &str) -> Option<(LessonKindCode, Option<&'static str>)> {
    let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
    if normalized == "worked_well" {
        return Some((LessonKindCode::Convention, Some("worked_well")));
    }
    LessonKindCode::from_str(&normalized)
        .ok()
        .map(|k| (k, None))
}

fn summarize_title(text: &str, max_chars: usize) -> String {
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = single_line.chars().count();
    if count <= max_chars {
        return single_line;
    }
    let truncated: String = single_line
        .chars()
        .take(max_chars.saturating_sub(3))
        .collect();
    format!("{truncated}...")
}

/// Produces a path-safe ASCII kebab-case slug suitable for skill packages and preference keys.
pub(crate) fn slugify(raw: &str, max_len: usize) -> String {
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
        if out.len() >= max_len {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "item".to_string()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[test]
    fn parses_all_ea_and_tpm_directives_from_mixed_text() {
        let text = r#"
Here is the plan:
[[EA: pref | rust.tls | Always use rustls with aws-lc-rs and webpki-roots]]
[[EA: fact | gRPC port | aa-server listens on 127.0.0.1:50055]]
[[EA: note | kind=decision | Scope Rule | RLS filters every tenant table]]
[[EA: remind | priority=high | Rotate staging keys | Check JWKS cache after rotation]]
[[TPM: lesson | debugging | Mock port bind | Bind 127.0.0.1:0 in parallel wiremock tests]]
[[TPM: package | rustls-setup | Rustls Setup | Use aws-lc-rs + webpki-roots only]]
[[TPM: task | priority=critical | Add stop-hook tests | Verify once-per-turn block]]
[[TPM: done | 550e8400-e29b-41d4-a716-446655440000 | All unit tests green]]
"#;

        let actions = parse_inline_directives(text);
        assert_eq!(actions.len(), 8);

        assert_eq!(
            actions[0],
            SidecarAction::UpsertPreference {
                key: "rust.tls".to_string(),
                title: "rust.tls".to_string(),
                content: "Always use rustls with aws-lc-rs and webpki-roots".to_string(),
                scope: None,
            }
        );
        assert_eq!(
            actions[1],
            SidecarAction::CreateFact {
                title: "gRPC port".to_string(),
                content: "aa-server listens on 127.0.0.1:50055".to_string(),
                scope: None,
                tags: Vec::new(),
            }
        );
        assert_eq!(
            actions[2],
            SidecarAction::CreateNote {
                title: "Scope Rule".to_string(),
                content: "RLS filters every tenant table".to_string(),
                kind: NoteKindCode::Decision,
            }
        );
        assert_eq!(
            actions[3],
            SidecarAction::CreateReminder {
                title: "Rotate staging keys".to_string(),
                content: "Check JWKS cache after rotation".to_string(),
                priority: PriorityCode::High,
            }
        );
        assert_eq!(
            actions[4],
            SidecarAction::CreateLesson {
                kind: LessonKindCode::Debugging,
                title: "Mock port bind".to_string(),
                content: "Bind 127.0.0.1:0 in parallel wiremock tests".to_string(),
                scope: None,
                tags: Vec::new(),
            }
        );
        assert_eq!(
            actions[5],
            SidecarAction::CreatePackage {
                slug: "rustls-setup".to_string(),
                name: "Rustls Setup".to_string(),
                summary: "Use aws-lc-rs + webpki-roots only".to_string(),
                instructions_markdown: "Use aws-lc-rs + webpki-roots only".to_string(),
            }
        );
        assert_eq!(
            actions[6],
            SidecarAction::CreateTask {
                title: "Add stop-hook tests".to_string(),
                description: "Verify once-per-turn block".to_string(),
                priority: PriorityCode::Critical,
                domain: DomainCode::Tpm,
            }
        );
        assert_eq!(
            actions[7],
            SidecarAction::CompleteTask {
                target: "550e8400-e29b-41d4-a716-446655440000".to_string(),
                resolution_note: Some("All unit tests green".to_string()),
            }
        );
    }

    #[rstest]
    #[case("[[EA: unknown | foo]]", 0)]
    #[case("[[TPM: invalid | bar]]", 0)]
    #[case("[[EA: pref]]", 0)]
    #[case("[[ea: pref | scope=team | indent | Use 2 spaces]]", 1)]
    #[case(
        "[[tpm: lesson | worked_well | Fast build | Incremental sccache sped up builds]]",
        1
    )]
    fn handles_invalid_and_case_insensitive_directives_deterministically(
        #[case] raw: &str,
        #[case] expected_len: usize,
    ) {
        let parsed = parse_inline_directives(raw);
        assert_eq!(parsed.len(), expected_len);
    }
}
