//! Deterministic top-level codebase structure & library graph scanner (`modes.dev`).
//!
//! Scans repository manifests (`Cargo.toml`, `package.json`, `pyproject.toml`,
//! `go.mod`, `pubspec.yaml`) and top-level layout to populate idempotent
//! `entities` (`repository`, `crate`, `package`, `module`, `library`) and typed
//! `relationships` (`contains`, `depends_on`, `uses_library`) without noisy
//! symbol-level AST bloat.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use aa_db::{CreateEntityInput, CreateRelationshipInput, ScopedDb};
use aa_protocol::enums::ScopeCode;
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::DaemonError;
use crate::git::discover_git_info;

const MAX_LIBRARIES_PER_UNIT: usize = 40;
const MAX_MANIFEST_BYTES: u64 = 512 * 1024;

/// Summary returned by [`scan_workspace_code_graph`] and
/// [`scan_workspace_code_graph_incremental`].
#[derive(Debug, Clone, Default, Serialize)]
pub struct CodeGraphScanReport {
    /// Canonical repository/workspace name.
    pub repository: String,
    /// Canonical workspace root path scanned.
    pub workspace_root: String,
    /// Detected ecosystems (e.g. `["rust", "node"]`).
    pub ecosystems: Vec<String>,
    /// Number of top-level graph entities upserted.
    pub entities_upserted: usize,
    /// Number of directed graph relationships upserted.
    pub edges_upserted: usize,
    /// Number of manifest files hashed/checked during this pass.
    pub manifests_checked: usize,
    /// Number of manifest files whose SHA-256 digest changed (or were new).
    pub manifests_changed: usize,
    /// `true` when every checked manifest matched its cached SHA-256 digest and DB writes were skipped.
    pub skipped_unchanged: bool,
}

#[derive(Debug, Clone)]
struct GraphNodeSpec {
    kind: String,
    name: String,
    summary: String,
}

#[derive(Debug, Clone)]
struct GraphEdgeSpec {
    from_kind: String,
    from_name: String,
    to_kind: String,
    to_name: String,
    relation: String,
}

/// Returns `true` when `path` is a top-level dependency/workspace manifest
/// whose edit should trigger an incremental DEV code-graph refresh.
pub fn is_manifest_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.ends_with("cargo.toml")
        || lower.ends_with("package.json")
        || lower.ends_with("pyproject.toml")
        || lower.ends_with("go.mod")
        || lower.ends_with("pubspec.yaml")
}

/// Returns `true` when a shell command executed via `PostToolUse` can mutate
/// repository structure, checked-out branch state, or package dependencies
/// (e.g. `git pull`, `git merge`, `gh pr merge`, `cargo add`, `npm install`, `uv add`).
/// Read-only commands (`git status`, `git diff`, `gh pr view`, `cargo test`) return `false`.
pub fn is_code_structure_command(command_line: &str) -> bool {
    let trimmed = command_line.trim();
    if trimmed.is_empty() {
        return false;
    }
    for segment in split_shell_segments(trimmed) {
        if segment_is_code_structure_command(segment) {
            return true;
        }
    }
    false
}

fn split_shell_segments(command_line: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0usize;
    let bytes = command_line.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if b == b';' || b == b'\n' {
                segments.push(&command_line[start..i]);
                start = i + 1;
                i += 1;
                continue;
            }
            if (b == b'&' || b == b'|') && i + 1 < bytes.len() && bytes[i + 1] == b {
                segments.push(&command_line[start..i]);
                start = i + 2;
                i += 2;
                continue;
            }
            if b == b'|' {
                segments.push(&command_line[start..i]);
                start = i + 1;
                i += 1;
                continue;
            }
        }
        i += 1;
    }
    if start < command_line.len() {
        segments.push(&command_line[start..]);
    }
    segments
}

fn segment_is_code_structure_command(segment: &str) -> bool {
    let tokens: Vec<&str> = segment.split_whitespace().collect();
    let mut idx = 0usize;
    while idx < tokens.len() {
        let tok = tokens[idx];
        // Skip leading env assignments (e.g. `RUST_LOG=info git pull`)
        if tok.contains('=') && !tok.starts_with('-') && !tok.contains('/') {
            idx += 1;
            continue;
        }
        let base = tok.rsplit('/').next().unwrap_or(tok);
        if matches!(base, "sudo" | "env" | "command" | "time" | "rtk") {
            idx += 1;
            continue;
        }
        break;
    }
    if idx >= tokens.len() {
        return false;
    }
    let bin = tokens[idx]
        .rsplit('/')
        .next()
        .unwrap_or(tokens[idx])
        .to_ascii_lowercase();
    let rest = &tokens[idx + 1..];
    match bin.as_str() {
        "git" => {
            let Some(sub) = find_git_subcommand(rest) else {
                return false;
            };
            matches!(
                sub.as_str(),
                "pull"
                    | "merge"
                    | "rebase"
                    | "checkout"
                    | "switch"
                    | "cherry-pick"
                    | "commit"
                    | "reset"
                    | "clone"
                    | "revert"
                    | "stash"
                    | "submodule"
                    | "worktree"
            )
        }
        "gh" => {
            let mut non_flags = rest.iter().copied().filter(|t| !t.starts_with('-'));
            let Some(first) = non_flags.next() else {
                return false;
            };
            let Some(second) = non_flags.next() else {
                return false;
            };
            matches!(
                (
                    first.to_ascii_lowercase().as_str(),
                    second.to_ascii_lowercase().as_str()
                ),
                ("pr", "merge") | ("repo", "clone" | "sync")
            )
        }
        "cargo" => rest
            .iter()
            .copied()
            .find(|t| !t.starts_with('-') && !t.starts_with('+'))
            .is_some_and(|sub| {
                matches!(
                    sub.to_ascii_lowercase().as_str(),
                    "add" | "remove" | "rm" | "update" | "upgrade" | "new" | "init"
                )
            }),
        "npm" => rest
            .iter()
            .copied()
            .find(|t| !t.starts_with('-'))
            .is_some_and(|sub| {
                matches!(
                    sub.to_ascii_lowercase().as_str(),
                    "install"
                        | "i"
                        | "add"
                        | "uninstall"
                        | "remove"
                        | "rm"
                        | "update"
                        | "up"
                        | "ci"
                )
            }),
        "pnpm" | "yarn" | "bun" => rest
            .iter()
            .copied()
            .find(|t| !t.starts_with('-'))
            .is_some_and(|sub| {
                matches!(
                    sub.to_ascii_lowercase().as_str(),
                    "add" | "remove" | "rm" | "install" | "i" | "update" | "up"
                )
            }),
        "uv" => rest
            .iter()
            .copied()
            .find(|t| !t.starts_with('-'))
            .is_some_and(|sub| {
                matches!(
                    sub.to_ascii_lowercase().as_str(),
                    "add" | "remove" | "sync" | "lock" | "init"
                )
            }),
        "pip" | "pip3" => rest
            .iter()
            .copied()
            .find(|t| !t.starts_with('-'))
            .is_some_and(|sub| {
                matches!(sub.to_ascii_lowercase().as_str(), "install" | "uninstall")
            }),
        "poetry" => rest
            .iter()
            .copied()
            .find(|t| !t.starts_with('-'))
            .is_some_and(|sub| {
                matches!(
                    sub.to_ascii_lowercase().as_str(),
                    "add" | "remove" | "update" | "install"
                )
            }),
        "go" => rest
            .iter()
            .copied()
            .find(|t| !t.starts_with('-'))
            .is_some_and(|sub| matches!(sub.to_ascii_lowercase().as_str(), "get" | "mod")),
        "flutter" | "dart" => {
            let mut non_flags = rest.iter().copied().filter(|t| !t.starts_with('-'));
            let Some(first) = non_flags.next() else {
                return false;
            };
            let Some(second) = non_flags.next() else {
                return false;
            };
            first.eq_ignore_ascii_case("pub")
                && matches!(
                    second.to_ascii_lowercase().as_str(),
                    "add" | "remove" | "get" | "upgrade" | "downgrade"
                )
        }
        _ => false,
    }
}

fn find_git_subcommand(args: &[&str]) -> Option<String> {
    let mut i = 0usize;
    while i < args.len() {
        let tok = args[i];
        if matches!(
            tok,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--super-prefix"
        ) {
            i += 2;
            continue;
        }
        if tok.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(tok.to_ascii_lowercase());
    }
    None
}

/// Discovers all candidate top-level and workspace manifests under `root`.
pub fn discover_workspace_manifests(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();

    // Rust root + workspace member manifests
    let root_cargo = root.join("Cargo.toml");
    if root_cargo.is_file() {
        found.push(root_cargo.clone());
        for member_dir in discover_rust_member_dirs(root) {
            let member_cargo = member_dir.join("Cargo.toml");
            if member_cargo.is_file() {
                found.push(member_cargo);
            }
        }
    } else {
        found.extend(collect_candidate_manifests(root, "Cargo.toml"));
    }

    for filename in ["package.json", "pyproject.toml", "go.mod", "pubspec.yaml"] {
        found.extend(collect_candidate_manifests(root, filename));
    }

    found.sort();
    found.dedup();
    found
}

/// Computes the hex-encoded SHA-256 digest of a single manifest file.
pub fn hash_manifest_file(path: &Path) -> Option<String> {
    let content = read_capped(path)?;
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    Some(hex::encode(hasher.finalize()))
}

/// Computes SHA-256 digests for `manifests` (ignoring unreadable/missing files).
pub fn compute_manifest_hashes(manifests: &[PathBuf]) -> BTreeMap<PathBuf, String> {
    let mut out = BTreeMap::new();
    for path in manifests {
        if let Some(digest) = hash_manifest_file(path) {
            out.insert(path.clone(), digest);
        }
    }
    out
}

/// Returns manifest paths in `current` that are new or whose SHA-256 digest differs from `previous`.
pub fn diff_manifest_hashes(
    previous: &HashMap<PathBuf, String>,
    current: &BTreeMap<PathBuf, String>,
) -> Vec<PathBuf> {
    current
        .iter()
        .filter(|(path, digest)| previous.get(*path) != Some(*digest))
        .map(|(path, _)| path.clone())
        .collect()
}

/// Scans `workspace_hint` for top-level code structure, internal module/crate
/// dependencies, and external libraries, persisting idempotent entities and edges.
pub async fn scan_workspace_code_graph(
    db: &ScopedDb,
    workspace_hint: &str,
) -> Result<CodeGraphScanReport, DaemonError> {
    let mut scratch = HashMap::new();
    scan_workspace_code_graph_incremental(db, workspace_hint, &mut scratch, None, true).await
}

/// Incremental DEV code-graph scanner backed by per-manifest SHA-256 fingerprints.
///
/// - When `hinted_paths` is provided and `previous_hashes` already has a baseline,
///   only those specific manifest files are hashed and parsed.
/// - When all checked manifests match `previous_hashes` (and `!force_full`),
///   returns immediately with `skipped_unchanged: true` and `0` DB writes.
/// - When a subset of manifests changed, parses and upserts only the changed
///   manifests and their direct graph edges instead of re-upserting the full repo.
pub async fn scan_workspace_code_graph_incremental(
    db: &ScopedDb,
    workspace_hint: &str,
    previous_hashes: &mut HashMap<PathBuf, String>,
    hinted_paths: Option<&[PathBuf]>,
    force_full: bool,
) -> Result<CodeGraphScanReport, DaemonError> {
    let git = discover_git_info(workspace_hint).await;
    let root_str = if !git.workspace_root.trim().is_empty() {
        git.workspace_root.clone()
    } else {
        workspace_hint.trim().to_string()
    };
    let root = PathBuf::from(&root_str);
    if !root.is_dir() {
        return Ok(CodeGraphScanReport {
            repository: git.board_name,
            workspace_root: root_str,
            ..Default::default()
        });
    }

    let repo_name = if !git.board_name.trim().is_empty() {
        git.board_name.clone()
    } else {
        root.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace")
            .to_string()
    };

    let has_baseline = !previous_hashes.is_empty();
    let is_targeted_hint =
        !force_full && has_baseline && hinted_paths.is_some_and(|paths| !paths.is_empty());

    let candidate_manifests: Vec<PathBuf> = if is_targeted_hint {
        hinted_paths
            .unwrap_or(&[])
            .iter()
            .filter(|p| p.is_file())
            .cloned()
            .collect()
    } else {
        discover_workspace_manifests(&root)
    };

    let current_hashes = compute_manifest_hashes(&candidate_manifests);
    let manifests_checked = current_hashes.len();
    let changed_manifests = if force_full || !has_baseline {
        current_hashes.keys().cloned().collect::<Vec<_>>()
    } else {
        diff_manifest_hashes(previous_hashes, &current_hashes)
    };

    if !force_full && has_baseline && changed_manifests.is_empty() {
        return Ok(CodeGraphScanReport {
            repository: repo_name,
            workspace_root: root_str,
            ecosystems: Vec::new(),
            entities_upserted: 0,
            edges_upserted: 0,
            manifests_checked,
            manifests_changed: 0,
            skipped_unchanged: true,
        });
    }

    let filter_set: Option<BTreeSet<PathBuf>> = if !force_full && has_baseline {
        Some(changed_manifests.iter().cloned().collect())
    } else {
        None
    };

    let (nodes, edges, ecosystems) = collect_code_graph_specs_filtered(
        &root,
        &repo_name,
        git.repo_slug.as_deref(),
        filter_set.as_ref(),
    );

    let mut id_map: HashMap<(String, String), Uuid> = HashMap::new();
    let mut entities_upserted = 0usize;
    for node in nodes {
        let key = (
            node.kind.to_ascii_lowercase(),
            node.name.to_ascii_lowercase(),
        );
        if id_map.contains_key(&key) {
            continue;
        }
        let rec = db
            .create_entity(CreateEntityInput {
                scope_code: Some(ScopeCode::Workspace),
                workspace_path: (!root_str.trim().is_empty()).then(|| root_str.clone()),
                kind: node.kind,
                name: node.name,
                summary: node.summary,
                ..Default::default()
            })
            .await?;
        id_map.insert(key, rec.public_id);
        entities_upserted += 1;
    }

    let mut seen_edges: BTreeSet<(Uuid, Uuid, String)> = BTreeSet::new();
    let mut edges_upserted = 0usize;
    for edge in edges {
        let from_key = (
            edge.from_kind.to_ascii_lowercase(),
            edge.from_name.to_ascii_lowercase(),
        );
        let to_key = (
            edge.to_kind.to_ascii_lowercase(),
            edge.to_name.to_ascii_lowercase(),
        );
        if let (Some(&from_id), Some(&to_id)) = (id_map.get(&from_key), id_map.get(&to_key)) {
            if from_id == to_id {
                continue;
            }
            let dedup_key = (from_id, to_id, edge.relation.to_ascii_lowercase());
            if !seen_edges.insert(dedup_key) {
                continue;
            }
            let _ = db
                .create_relationship(CreateRelationshipInput {
                    scope_code: Some(ScopeCode::Workspace),
                    workspace_path: (!root_str.trim().is_empty()).then(|| root_str.clone()),
                    team_public_id: None,
                    from_entity_public_id: from_id,
                    to_entity_public_id: to_id,
                    relation: edge.relation,
                    weight: Some(1.0),
                })
                .await?;
            edges_upserted += 1;
        }
    }

    if is_targeted_hint {
        for (path, digest) in current_hashes {
            previous_hashes.insert(path, digest);
        }
    } else {
        *previous_hashes = current_hashes.into_iter().collect();
    }

    Ok(CodeGraphScanReport {
        repository: repo_name,
        workspace_root: root_str,
        ecosystems,
        entities_upserted,
        edges_upserted,
        manifests_checked,
        manifests_changed: changed_manifests.len(),
        skipped_unchanged: false,
    })
}

#[cfg(test)]
fn collect_code_graph_specs(
    root: &Path,
    repo_name: &str,
    repo_slug: Option<&str>,
) -> (Vec<GraphNodeSpec>, Vec<GraphEdgeSpec>, Vec<String>) {
    collect_code_graph_specs_filtered(root, repo_name, repo_slug, None)
}

fn collect_code_graph_specs_filtered(
    root: &Path,
    repo_name: &str,
    repo_slug: Option<&str>,
    only_manifests: Option<&BTreeSet<PathBuf>>,
) -> (Vec<GraphNodeSpec>, Vec<GraphEdgeSpec>, Vec<String>) {
    let mut nodes: Vec<GraphNodeSpec> = Vec::new();
    let mut edges: Vec<GraphEdgeSpec> = Vec::new();
    let mut ecosystems: BTreeSet<String> = BTreeSet::new();

    let top_dirs = list_top_level_dirs(root);

    // 1. Rust Cargo workspace / crate
    let root_cargo = root.join("Cargo.toml");
    if root_cargo.is_file() {
        let rust_should_run = only_manifests.is_none_or(|set| {
            set.contains(&root_cargo)
                || set.iter().any(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case("cargo.toml"))
                })
        });
        if rust_should_run {
            ecosystems.insert("rust".to_string());
            // Root workspace Cargo.toml changed -> rescan all workspace members
            let member_filter = only_manifests.filter(|set| !set.contains(&root_cargo));
            scan_rust_workspace(root, repo_name, member_filter, &mut nodes, &mut edges);
        }
    }

    // 2. Node / TypeScript packages
    let pkg_paths: Vec<PathBuf> = collect_candidate_manifests(root, "package.json")
        .into_iter()
        .filter(|p| only_manifests.is_none_or(|set| set.contains(p)))
        .collect();
    if !pkg_paths.is_empty() {
        ecosystems.insert("node".to_string());
        for path in pkg_paths {
            scan_node_package(root, &path, repo_name, &mut nodes, &mut edges);
        }
    }

    // 3. Python pyproject.toml
    let py_paths: Vec<PathBuf> = collect_candidate_manifests(root, "pyproject.toml")
        .into_iter()
        .filter(|p| only_manifests.is_none_or(|set| set.contains(p)))
        .collect();
    if !py_paths.is_empty() {
        ecosystems.insert("python".to_string());
        for path in py_paths {
            scan_python_project(root, &path, repo_name, &mut nodes, &mut edges);
        }
    }

    // 4. Go modules
    let go_paths: Vec<PathBuf> = collect_candidate_manifests(root, "go.mod")
        .into_iter()
        .filter(|p| only_manifests.is_none_or(|set| set.contains(p)))
        .collect();
    if !go_paths.is_empty() {
        ecosystems.insert("go".to_string());
        for path in go_paths {
            scan_go_module(root, &path, repo_name, &mut nodes, &mut edges);
        }
    }

    // 5. Flutter / Dart packages
    let dart_paths: Vec<PathBuf> = collect_candidate_manifests(root, "pubspec.yaml")
        .into_iter()
        .filter(|p| only_manifests.is_none_or(|set| set.contains(p)))
        .collect();
    if !dart_paths.is_empty() {
        ecosystems.insert("flutter".to_string());
        for path in dart_paths {
            scan_pubspec(root, &path, repo_name, &mut nodes, &mut edges);
        }
    }

    let eco_vec: Vec<String> = ecosystems.into_iter().collect();
    let summary = format!(
        "Repository {}{} | stack: {} | top-level: {}",
        repo_slug.unwrap_or(repo_name),
        if root.join("Makefile").is_file() {
            " (Makefile)"
        } else {
            ""
        },
        if eco_vec.is_empty() {
            "generic".to_string()
        } else {
            eco_vec.join(", ")
        },
        if top_dirs.is_empty() {
            ".".to_string()
        } else {
            top_dirs.join(", ")
        }
    );

    nodes.insert(
        0,
        GraphNodeSpec {
            kind: "repository".to_string(),
            name: repo_name.to_string(),
            summary,
        },
    );

    (nodes, edges, eco_vec)
}

fn read_capped(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn list_top_level_dirs(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.')
            || matches!(
                name.as_str(),
                "target" | "node_modules" | "dist" | "build" | "__pycache__" | "venv"
            )
        {
            continue;
        }
        dirs.push(name);
    }
    dirs.sort();
    dirs.truncate(16);
    dirs
}

fn collect_candidate_manifests(root: &Path, filename: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let direct = root.join(filename);
    if direct.is_file() {
        found.push(direct);
    }
    for subdir in ["services", "packages", "apps", "server", "wrapper"] {
        let base = root.join(subdir);
        if !base.is_dir() {
            continue;
        }
        let direct_sub = base.join(filename);
        if direct_sub.is_file() {
            found.push(direct_sub);
        }
        if let Ok(entries) = fs::read_dir(&base) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let candidate = path.join(filename);
                    if candidate.is_file() {
                        found.push(candidate);
                    }
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

fn discover_rust_member_dirs(root: &Path) -> Vec<PathBuf> {
    let Some(raw) = read_capped(&root.join("Cargo.toml")) else {
        return Vec::new();
    };
    let Ok(doc) = toml::from_str::<toml::Value>(&raw) else {
        return Vec::new();
    };
    let mut member_dirs: Vec<PathBuf> = Vec::new();
    if let Some(members) = doc
        .get("workspace")
        .and_then(|w| w.get("members"))
        .and_then(toml::Value::as_array)
    {
        for m in members {
            let Some(pattern) = m.as_str() else {
                continue;
            };
            if let Some(prefix) = pattern.strip_suffix("/*") {
                let dir = root.join(prefix);
                if let Ok(entries) = fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if p.join("Cargo.toml").is_file() {
                            member_dirs.push(p);
                        }
                    }
                }
            } else {
                let p = root.join(pattern);
                if p.join("Cargo.toml").is_file() {
                    member_dirs.push(p);
                }
            }
        }
    }
    if member_dirs.is_empty() && doc.get("package").is_some() {
        member_dirs.push(root.to_path_buf());
    }
    member_dirs
}

fn scan_rust_workspace(
    root: &Path,
    repo_name: &str,
    only_member_manifests: Option<&BTreeSet<PathBuf>>,
    nodes: &mut Vec<GraphNodeSpec>,
    edges: &mut Vec<GraphEdgeSpec>,
) {
    let Some(raw) = read_capped(&root.join("Cargo.toml")) else {
        return;
    };
    let Ok(doc) = toml::from_str::<toml::Value>(&raw) else {
        return;
    };

    let member_dirs = discover_rust_member_dirs(root);

    let workspace_dep_versions: BTreeMap<String, String> = doc
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table)
        .map(|tbl| {
            tbl.iter()
                .map(|(k, v)| (k.clone(), extract_cargo_dep_version(v)))
                .collect()
        })
        .unwrap_or_default();

    let mut internal_crates: BTreeSet<String> = BTreeSet::new();
    let mut internal_summaries: HashMap<String, String> = HashMap::new();
    let mut parsed_members: Vec<(PathBuf, String, String, toml::Value)> = Vec::new();
    for dir in &member_dirs {
        let manifest = dir.join("Cargo.toml");
        let Some(text) = read_capped(&manifest) else {
            continue;
        };
        let Ok(mdoc) = toml::from_str::<toml::Value>(&text) else {
            continue;
        };
        let Some(crate_name) = mdoc
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str)
            .map(ToString::to_string)
        else {
            continue;
        };
        let rel = dir
            .strip_prefix(root)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ".".to_string());
        let desc = mdoc
            .get("package")
            .and_then(|p| p.get("description"))
            .and_then(toml::Value::as_str)
            .unwrap_or("");
        let summary = if desc.trim().is_empty() {
            format!("Rust crate at {rel}")
        } else {
            format!("Rust crate at {rel} — {}", desc.trim())
        };
        internal_crates.insert(crate_name.clone());
        internal_summaries.insert(crate_name.clone(), summary);
        parsed_members.push((manifest, crate_name, rel, mdoc));
    }

    for (manifest, crate_name, _rel, mdoc) in parsed_members {
        if let Some(filter) = only_member_manifests
            && !filter.contains(&manifest)
        {
            continue;
        }
        let summary = internal_summaries
            .get(&crate_name)
            .cloned()
            .unwrap_or_else(|| format!("Rust crate {crate_name}"));
        nodes.push(GraphNodeSpec {
            kind: "crate".to_string(),
            name: crate_name.clone(),
            summary,
        });
        edges.push(GraphEdgeSpec {
            from_kind: "repository".to_string(),
            from_name: repo_name.to_string(),
            to_kind: "crate".to_string(),
            to_name: crate_name.clone(),
            relation: "contains".to_string(),
        });

        if let Some(deps) = mdoc.get("dependencies").and_then(toml::Value::as_table) {
            let mut ext_count = 0usize;
            for (dep_name, dep_val) in deps {
                let is_internal = internal_crates.contains(dep_name)
                    || dep_val.as_table().is_some_and(|t| t.contains_key("path"));
                if is_internal {
                    // Ensure referenced internal crate exists in id_map during incremental partial scans
                    if only_member_manifests.is_some() {
                        let dep_summary = internal_summaries
                            .get(dep_name)
                            .cloned()
                            .unwrap_or_else(|| format!("Rust crate {dep_name}"));
                        nodes.push(GraphNodeSpec {
                            kind: "crate".to_string(),
                            name: dep_name.clone(),
                            summary: dep_summary,
                        });
                    }
                    edges.push(GraphEdgeSpec {
                        from_kind: "crate".to_string(),
                        from_name: crate_name.clone(),
                        to_kind: "crate".to_string(),
                        to_name: dep_name.clone(),
                        relation: "depends_on".to_string(),
                    });
                } else if ext_count < MAX_LIBRARIES_PER_UNIT {
                    ext_count += 1;
                    let ver = workspace_dep_versions
                        .get(dep_name)
                        .cloned()
                        .filter(|v| !v.is_empty())
                        .unwrap_or_else(|| extract_cargo_dep_version(dep_val));
                    let summary = if ver.is_empty() {
                        "Rust library".to_string()
                    } else {
                        format!("Rust library ({ver})")
                    };
                    nodes.push(GraphNodeSpec {
                        kind: "library".to_string(),
                        name: dep_name.clone(),
                        summary,
                    });
                    edges.push(GraphEdgeSpec {
                        from_kind: "crate".to_string(),
                        from_name: crate_name.clone(),
                        to_kind: "library".to_string(),
                        to_name: dep_name.clone(),
                        relation: "uses_library".to_string(),
                    });
                }
            }
        }
    }
}

fn extract_cargo_dep_version(val: &toml::Value) -> String {
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    if let Some(tbl) = val.as_table()
        && let Some(v) = tbl.get("version").and_then(toml::Value::as_str)
    {
        return v.to_string();
    }
    String::new()
}

fn scan_node_package(
    root: &Path,
    manifest: &Path,
    repo_name: &str,
    nodes: &mut Vec<GraphNodeSpec>,
    edges: &mut Vec<GraphEdgeSpec>,
) {
    let Some(raw) = read_capped(manifest) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };
    let rel = manifest
        .parent()
        .and_then(|p| p.strip_prefix(root).ok())
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ".".to_string());
    let pkg_name = val
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("{repo_name}/{rel}"));

    nodes.push(GraphNodeSpec {
        kind: "package".to_string(),
        name: pkg_name.clone(),
        summary: format!("Node/TypeScript package at {rel}"),
    });
    edges.push(GraphEdgeSpec {
        from_kind: "repository".to_string(),
        from_name: repo_name.to_string(),
        to_kind: "package".to_string(),
        to_name: pkg_name.clone(),
        relation: "contains".to_string(),
    });

    if let Some(deps) = val
        .get("dependencies")
        .and_then(serde_json::Value::as_object)
    {
        for (dep_name, dep_ver) in deps.iter().take(MAX_LIBRARIES_PER_UNIT) {
            let ver = dep_ver.as_str().unwrap_or("");
            nodes.push(GraphNodeSpec {
                kind: "library".to_string(),
                name: dep_name.clone(),
                summary: if ver.is_empty() {
                    "npm library".to_string()
                } else {
                    format!("npm library ({ver})")
                },
            });
            edges.push(GraphEdgeSpec {
                from_kind: "package".to_string(),
                from_name: pkg_name.clone(),
                to_kind: "library".to_string(),
                to_name: dep_name.clone(),
                relation: "uses_library".to_string(),
            });
        }
    }
}

fn scan_python_project(
    root: &Path,
    manifest: &Path,
    repo_name: &str,
    nodes: &mut Vec<GraphNodeSpec>,
    edges: &mut Vec<GraphEdgeSpec>,
) {
    let Some(raw) = read_capped(manifest) else {
        return;
    };
    let Ok(doc) = toml::from_str::<toml::Value>(&raw) else {
        return;
    };
    let rel = manifest
        .parent()
        .and_then(|p| p.strip_prefix(root).ok())
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ".".to_string());
    let pkg_name = doc
        .get("project")
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("{repo_name}/{rel}"));

    nodes.push(GraphNodeSpec {
        kind: "service".to_string(),
        name: pkg_name.clone(),
        summary: format!("Python package at {rel}"),
    });
    edges.push(GraphEdgeSpec {
        from_kind: "repository".to_string(),
        from_name: repo_name.to_string(),
        to_kind: "service".to_string(),
        to_name: pkg_name.clone(),
        relation: "contains".to_string(),
    });

    if let Some(deps) = doc
        .get("project")
        .and_then(|p| p.get("dependencies"))
        .and_then(toml::Value::as_array)
    {
        for dep in deps.iter().take(MAX_LIBRARIES_PER_UNIT) {
            let Some(spec) = dep.as_str() else {
                continue;
            };
            let lib_name: String = spec
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                .collect();
            if lib_name.is_empty() {
                continue;
            }
            nodes.push(GraphNodeSpec {
                kind: "library".to_string(),
                name: lib_name.clone(),
                summary: format!("Python library ({})", spec.trim()),
            });
            edges.push(GraphEdgeSpec {
                from_kind: "service".to_string(),
                from_name: pkg_name.clone(),
                to_kind: "library".to_string(),
                to_name: lib_name,
                relation: "uses_library".to_string(),
            });
        }
    }
}

fn scan_go_module(
    root: &Path,
    manifest: &Path,
    repo_name: &str,
    nodes: &mut Vec<GraphNodeSpec>,
    edges: &mut Vec<GraphEdgeSpec>,
) {
    let Some(raw) = read_capped(manifest) else {
        return;
    };
    let rel = manifest
        .parent()
        .and_then(|p| p.strip_prefix(root).ok())
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ".".to_string());
    let mut mod_name = format!("{repo_name}/{rel}");
    let mut in_require = false;
    let mut libs: Vec<(String, String)> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("module ") {
            let n = rest.trim();
            if !n.is_empty() {
                mod_name = n.to_string();
            }
        } else if trimmed.starts_with("require (") {
            in_require = true;
        } else if in_require && trimmed == ")" {
            in_require = false;
        } else if (in_require || trimmed.starts_with("require "))
            && !trimmed.contains("// indirect")
        {
            let body = trimmed.strip_prefix("require ").unwrap_or(trimmed).trim();
            let mut parts = body.split_whitespace();
            if let (Some(lib), Some(ver)) = (parts.next(), parts.next())
                && !lib.starts_with("//")
            {
                libs.push((lib.to_string(), ver.to_string()));
            }
        }
    }
    nodes.push(GraphNodeSpec {
        kind: "module".to_string(),
        name: mod_name.clone(),
        summary: format!("Go module at {rel}"),
    });
    edges.push(GraphEdgeSpec {
        from_kind: "repository".to_string(),
        from_name: repo_name.to_string(),
        to_kind: "module".to_string(),
        to_name: mod_name.clone(),
        relation: "contains".to_string(),
    });
    for (lib, ver) in libs.into_iter().take(MAX_LIBRARIES_PER_UNIT) {
        nodes.push(GraphNodeSpec {
            kind: "library".to_string(),
            name: lib.clone(),
            summary: format!("Go library ({ver})"),
        });
        edges.push(GraphEdgeSpec {
            from_kind: "module".to_string(),
            from_name: mod_name.clone(),
            to_kind: "library".to_string(),
            to_name: lib,
            relation: "uses_library".to_string(),
        });
    }
}

fn scan_pubspec(
    root: &Path,
    manifest: &Path,
    repo_name: &str,
    nodes: &mut Vec<GraphNodeSpec>,
    edges: &mut Vec<GraphEdgeSpec>,
) {
    let Some(raw) = read_capped(manifest) else {
        return;
    };
    let rel = manifest
        .parent()
        .and_then(|p| p.strip_prefix(root).ok())
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ".".to_string());
    let mut pkg_name = format!("{repo_name}/{rel}");
    let mut in_deps = false;
    let mut libs: Vec<String> = Vec::new();
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("name:") {
            let n = rest.trim().trim_matches('"').trim_matches('\'');
            if !n.is_empty() {
                pkg_name = n.to_string();
            }
        } else if line.starts_with("dependencies:") {
            in_deps = true;
        } else if !line.starts_with(' ') && !line.starts_with('\t') && !line.trim().is_empty() {
            in_deps = false;
        } else if in_deps
            && line.starts_with("  ")
            && !line.starts_with("    ")
            && let Some((k, _)) = line.trim().split_once(':')
        {
            let dep = k.trim();
            if !dep.is_empty() && dep != "flutter" && !dep.starts_with('#') {
                libs.push(dep.to_string());
            }
        }
    }
    nodes.push(GraphNodeSpec {
        kind: "package".to_string(),
        name: pkg_name.clone(),
        summary: format!("Flutter/Dart package at {rel}"),
    });
    edges.push(GraphEdgeSpec {
        from_kind: "repository".to_string(),
        from_name: repo_name.to_string(),
        to_kind: "package".to_string(),
        to_name: pkg_name.clone(),
        relation: "contains".to_string(),
    });
    for lib in libs.into_iter().take(MAX_LIBRARIES_PER_UNIT) {
        nodes.push(GraphNodeSpec {
            kind: "library".to_string(),
            name: lib.clone(),
            summary: "Dart/Flutter library".to_string(),
        });
        edges.push(GraphEdgeSpec {
            from_kind: "package".to_string(),
            from_name: pkg_name.clone(),
            to_kind: "library".to_string(),
            to_name: lib,
            relation: "uses_library".to_string(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_rust_workspace_crates_internal_deps_and_node_libraries() {
        let dir = std::env::temp_dir().join(format!("aa-code-graph-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("crates/core")).unwrap();
        fs::create_dir_all(dir.join("crates/app")).unwrap();
        fs::create_dir_all(dir.join("server/webui")).unwrap();

        fs::write(
            dir.join("Cargo.toml"),
            r#"
[workspace]
members = ["crates/*"]
[workspace.dependencies]
tokio = "1.54.0"
"#,
        )
        .unwrap();
        fs::write(
            dir.join("crates/core/Cargo.toml"),
            r#"
[package]
name = "demo-core"
version = "0.1.0"
description = "Core protocol types"
[dependencies]
serde = "1.0"
"#,
        )
        .unwrap();
        fs::write(
            dir.join("crates/app/Cargo.toml"),
            r#"
[package]
name = "demo-app"
version = "0.1.0"
[dependencies]
demo-core = { path = "../core" }
tokio = { workspace = true }
"#,
        )
        .unwrap();
        fs::write(
            dir.join("server/webui/package.json"),
            r#"{"name":"demo-webui","dependencies":{"react":"18.3.1"}}"#,
        )
        .unwrap();

        let (nodes, edges, ecosystems) =
            collect_code_graph_specs(&dir, "demo-repo", Some("penguintechinc/demo-repo"));
        assert_eq!(ecosystems, vec!["node", "rust"]);
        assert!(
            nodes
                .iter()
                .any(|n| n.kind == "repository" && n.name == "demo-repo")
        );
        assert!(
            nodes
                .iter()
                .any(|n| n.kind == "crate" && n.name == "demo-core")
        );
        assert!(
            nodes
                .iter()
                .any(|n| n.kind == "crate" && n.name == "demo-app")
        );
        assert!(
            nodes
                .iter()
                .any(|n| n.kind == "package" && n.name == "demo-webui")
        );
        assert!(
            nodes
                .iter()
                .any(|n| n.kind == "library" && n.name == "tokio")
        );
        assert!(
            nodes
                .iter()
                .any(|n| n.kind == "library" && n.name == "react")
        );
        assert!(edges.iter().any(|e| {
            e.from_name == "demo-app" && e.relation == "depends_on" && e.to_name == "demo-core"
        }));
        assert!(edges.iter().any(|e| {
            e.from_name == "demo-app" && e.relation == "uses_library" && e.to_name == "tokio"
        }));
        assert!(edges.iter().any(|e| {
            e.from_name == "demo-webui" && e.relation == "uses_library" && e.to_name == "react"
        }));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_mutating_git_gh_and_package_manager_commands_only() {
        // Mutating commands -> true
        for cmd in [
            "git pull origin main",
            "git -C /repo merge feature/foo",
            "cd /tmp/repo && git checkout release/v0.1.X",
            "git switch -c fix/bug",
            "git rebase main",
            "git commit -m 'msg'",
            "gh pr merge 42 --squash",
            "gh repo clone penguintechinc/agentic-assistant",
            "cargo add reqwest",
            "npm install lucide-react",
            "pnpm add vitest",
            "uv add pydantic",
            "pip install quart",
            "go get github.com/foo/bar",
            "flutter pub add http",
            "RUST_LOG=info rtk git pull",
        ] {
            assert!(
                is_code_structure_command(cmd),
                "expected code-structure trigger for: {cmd}"
            );
        }

        // Read-only / unrelated commands -> false
        for cmd in [
            "",
            "git status",
            "git diff --stat",
            "git log -n 5",
            "git branch -a",
            "git fetch --all",
            "gh pr view 42",
            "gh pr checks",
            "gh issue list",
            "cargo test --workspace",
            "cargo clippy --all-targets",
            "npm test",
            "ls -la",
        ] {
            assert!(
                !is_code_structure_command(cmd),
                "did NOT expect trigger for read-only command: {cmd}"
            );
        }
    }

    #[test]
    fn incremental_manifest_hashing_skips_unchanged_and_isolates_single_edit() {
        let dir = std::env::temp_dir().join(format!("aa-code-graph-inc-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("crates/core")).unwrap();
        fs::create_dir_all(dir.join("crates/app")).unwrap();
        fs::create_dir_all(dir.join("server/webui")).unwrap();

        fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n",
        )
        .unwrap();
        fs::write(
            dir.join("crates/core/Cargo.toml"),
            "[package]\nname = \"inc-core\"\nversion = \"0.1.0\"\n[dependencies]\nserde = \"1.0\"\n",
        )
        .unwrap();
        fs::write(
            dir.join("crates/app/Cargo.toml"),
            "[package]\nname = \"inc-app\"\nversion = \"0.1.0\"\n[dependencies]\ninc-core = { path = \"../core\" }\n",
        )
        .unwrap();
        fs::write(
            dir.join("server/webui/package.json"),
            r#"{"name":"inc-webui","dependencies":{"react":"18.3.1"}}"#,
        )
        .unwrap();

        let manifests = discover_workspace_manifests(&dir);
        assert_eq!(manifests.len(), 4);

        let initial_hashes = compute_manifest_hashes(&manifests);
        let prev: HashMap<PathBuf, String> = initial_hashes.clone().into_iter().collect();

        // Identical files -> 0 changed manifests
        let unchanged = diff_manifest_hashes(&prev, &initial_hashes);
        assert!(unchanged.is_empty());

        // Edit only server/webui/package.json -> only that 1 manifest is dirty
        let webui_manifest = dir.join("server/webui/package.json");
        fs::write(
            &webui_manifest,
            r#"{"name":"inc-webui","dependencies":{"react":"18.3.1","lucide-react":"0.400.0"}}"#,
        )
        .unwrap();
        let updated_hashes = compute_manifest_hashes(&manifests);
        let changed = diff_manifest_hashes(&prev, &updated_hashes);
        assert_eq!(changed, vec![webui_manifest.clone()]);

        // Filtered collection scans ONLY the edited node package, not untouched Rust crates
        let filter: BTreeSet<PathBuf> = changed.into_iter().collect();
        let (nodes, edges, ecosystems) =
            collect_code_graph_specs_filtered(&dir, "inc-repo", None, Some(&filter));
        assert_eq!(ecosystems, vec!["node"]);
        assert!(
            nodes
                .iter()
                .any(|n| n.kind == "package" && n.name == "inc-webui")
        );
        assert!(
            nodes
                .iter()
                .any(|n| n.kind == "library" && n.name == "lucide-react")
        );
        assert!(!nodes.iter().any(|n| n.kind == "crate"));
        assert!(edges.iter().any(|e| {
            e.from_name == "inc-webui"
                && e.relation == "uses_library"
                && e.to_name == "lucide-react"
        }));

        let _ = fs::remove_dir_all(&dir);
    }
}
