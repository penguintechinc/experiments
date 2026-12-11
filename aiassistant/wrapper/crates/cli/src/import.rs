//! Memory importer (`aa import-memories`) scrolling Qdrant `claude_memories`
//! points (preserving 768-dim embeddings and Mem0 payload fields) and scanning
//! `~/.claude/projects/*/memory/*.md` + `~/.codex/memories/*` into `ImportMemories` gRPC.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::config::AssistantConfig;
use aa_protocol::enums::{DomainCode, HarnessKind, LessonKindCode, ScopeCode};
use aa_protocol::proto::{ImportMemoriesRequest, MemoryImportItem};
use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;

use crate::backend::{WrapperClient, build_rustls_http_client};

const IMPORT_BATCH_SIZE: usize = 100;

/// Options controlling `aa import-memories`.
#[derive(Debug, Clone, clap::Args)]
pub struct ImportMemoriesArgs {
    /// Qdrant HTTP API base URL.
    #[arg(long, default_value = "http://127.0.0.1:6333")]
    pub qdrant_url: String,
    /// Qdrant collection name to scroll.
    #[arg(long, default_value = "claude_memories")]
    pub collection: String,
    /// Skip Qdrant scrolling and import only local markdown files.
    #[arg(long)]
    pub skip_qdrant: bool,
    /// Skip scanning `~/.claude/projects/*/memory/*.md` and `~/.codex/memories/*`.
    #[arg(long)]
    pub no_markdown: bool,
    /// Override home directory scanned for markdown memories (defaults to `$HOME`).
    #[arg(long)]
    pub home_dir: Option<PathBuf>,
    /// Validate and count items without committing writes on `aa-server`.
    #[arg(long)]
    pub dry_run: bool,
    /// Disable server-side hash deduplication during import.
    #[arg(long)]
    pub no_deduplicate: bool,
    /// Emit machine-readable JSON summary.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Deserialize)]
struct QdrantScrollEnvelope {
    result: Option<QdrantScrollResult>,
}

#[derive(Debug, Deserialize)]
struct QdrantScrollResult {
    #[serde(default)]
    points: Vec<QdrantPoint>,
    #[serde(default)]
    next_page_offset: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct QdrantPoint {
    id: Value,
    #[serde(default)]
    vector: Option<Value>,
    #[serde(default)]
    payload: Option<serde_json::Map<String, Value>>,
}

/// Summary totals emitted after streaming all import batches to `aa-server`.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ImportTotals {
    /// Items collected from Qdrant scroll.
    pub qdrant_points_read: usize,
    /// Items collected from Claude/Codex markdown files.
    pub markdown_files_read: usize,
    /// Total items examined by `aa-server`.
    pub examined_count: u32,
    /// Total items newly imported.
    pub imported_count: u32,
    /// Total duplicate items skipped.
    pub skipped_duplicate_count: u32,
    /// Total items rejected due to validation/sanitization.
    pub rejected_count: u32,
    /// Non-fatal per-item error diagnostics returned by `aa-server`.
    pub errors: Vec<String>,
}

/// Runs `aa import-memories` against Qdrant and local markdown directories.
pub async fn run_import_memories(args: ImportMemoriesArgs, config: &AssistantConfig) -> Result<()> {
    let mut totals = ImportTotals::default();
    let mut items = Vec::new();

    if !args.skip_qdrant {
        let qdrant_items = scroll_qdrant_points(&args.qdrant_url, &args.collection).await?;
        totals.qdrant_points_read = qdrant_items.len();
        items.extend(qdrant_items);
    }

    if !args.no_markdown {
        let home = args
            .home_dir
            .clone()
            .or_else(dirs::home_dir)
            .ok_or_else(|| anyhow!("unable to resolve home directory for markdown memory scan"))?;
        let md_items = scan_markdown_memories(&home)?;
        totals.markdown_files_read = md_items.len();
        items.extend(md_items);
    }

    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    let ctx = client.default_request_context(HarnessKind::GenericMcp);

    for chunk in items.chunks(IMPORT_BATCH_SIZE) {
        let req = ImportMemoriesRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(ctx.clone()),
            source_name: format!("cli-import:{}", args.collection),
            dry_run: args.dry_run,
            deduplicate: !args.no_deduplicate,
            items: chunk.to_vec(),
        };
        let resp = client.import_memories(req).await?;
        totals.examined_count = totals.examined_count.saturating_add(resp.examined_count);
        totals.imported_count = totals.imported_count.saturating_add(resp.imported_count);
        totals.skipped_duplicate_count = totals
            .skipped_duplicate_count
            .saturating_add(resp.skipped_duplicate_count);
        totals.rejected_count = totals.rejected_count.saturating_add(resp.rejected_count);
        totals.errors.extend(resp.errors);
    }

    if args.json {
        println!("{}", serde_json::to_string_pretty(&totals)?);
    } else {
        println!(
            "Import complete (dry_run={}): qdrant_read={}, markdown_read={}, examined={}, imported={}, skipped_duplicate={}, rejected={}",
            args.dry_run,
            totals.qdrant_points_read,
            totals.markdown_files_read,
            totals.examined_count,
            totals.imported_count,
            totals.skipped_duplicate_count,
            totals.rejected_count,
        );
        for err in &totals.errors {
            eprintln!("import warning: {err}");
        }
    }
    Ok(())
}

/// Scrolls all points from Qdrant `collection`, preserving 768-dim vectors and Mem0
/// payload attributes (`data`, `hash`, `created_at`, `project`, `category`, `tags`, `attributed_to`).
pub async fn scroll_qdrant_points(
    qdrant_url: &str,
    collection: &str,
) -> Result<Vec<MemoryImportItem>> {
    let http = build_rustls_http_client(Duration::from_secs(30))?;
    let base = qdrant_url.trim().trim_end_matches('/');
    let url = format!("{base}/collections/{collection}/points/scroll");

    let mut offset: Option<Value> = None;
    let mut out = Vec::new();

    loop {
        let mut body = json!({
            "limit": IMPORT_BATCH_SIZE,
            "with_payload": true,
            "with_vector": true
        });
        if let Some(ref next_off) = offset
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("offset".to_string(), next_off.clone());
        }

        let resp = http
            .post(&url)
            .json(&body)
            .send()
            .await
            .with_context(|| format!("failed connecting to Qdrant at {url}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("Qdrant scroll {url} failed with HTTP {status}: {text}");
        }

        let parsed: QdrantScrollEnvelope = resp
            .json()
            .await
            .context("failed decoding Qdrant scroll response")?;
        let Some(result) = parsed.result else {
            break;
        };
        if result.points.is_empty() {
            break;
        }

        for point in result.points {
            if let Some(item) = qdrant_point_to_import_item(point) {
                out.push(item);
            }
        }

        match result.next_page_offset {
            Some(Value::Null) | None => break,
            Some(next) => offset = Some(next),
        }
    }

    Ok(out)
}

fn qdrant_point_to_import_item(point: QdrantPoint) -> Option<MemoryImportItem> {
    let payload = point.payload.unwrap_or_default();
    let content = ["data", "memory", "content", "text"]
        .iter()
        .find_map(|k| {
            payload
                .get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })?
        .to_string();

    let external_id = match point.id {
        Value::String(s) => s,
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    };

    let hash = payload_str(&payload, "hash");
    let project = payload_str(&payload, "project");
    let category = payload_str(&payload, "category");
    let attributed_to =
        payload_str(&payload, "attributed_to").or_else(|| payload_str(&payload, "user_id"));

    let mut tags = Vec::new();
    if let Some(Value::Array(arr)) = payload.get("tags") {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                tags.push(s.to_string());
            }
        }
    }
    if let Some(ref p) = project {
        tags.push(format!("project:{p}"));
    }
    if let Some(ref c) = category {
        tags.push(format!("category:{c}"));
    }

    let created_at_unix_ms = payload
        .get("created_at")
        .and_then(parse_timestamp_unix_ms)
        .or_else(|| payload.get("timestamp").and_then(parse_timestamp_unix_ms))
        .unwrap_or(0);

    let embedding = extract_vector_floats(point.vector.as_ref());
    let metadata_json = serde_json::to_string(&json!({
        "source": "qdrant",
        "hash": hash,
        "created_at": payload.get("created_at"),
        "project": project,
        "category": category,
        "tags": payload.get("tags"),
        "attributed_to": attributed_to,
        "raw_payload": payload,
    }))
    .unwrap_or_else(|_| "{}".to_string());

    let title = payload_str(&payload, "title")
        .or_else(|| project.as_ref().map(|p| format!("Memory ({p})")))
        .unwrap_or_default();

    let scope_code = if project.is_some() {
        ScopeCode::Workspace.as_i32()
    } else {
        ScopeCode::User.as_i32()
    };

    let domain_code = category
        .as_deref()
        .map(map_category_to_domain)
        .unwrap_or_else(|| DomainCode::General.as_i32());

    Some(MemoryImportItem {
        external_id,
        scope_code,
        domain_code,
        lesson_kind: LessonKindCode::Convention.as_i32(),
        title,
        content,
        tags,
        file_refs: Vec::new(),
        created_at_unix_ms,
        embedding,
        metadata_json,
    })
}

/// Scans `~/.claude/projects/*/memory/*.md` and `~/.codex/memories/*` into
/// canonical [`MemoryImportItem`] records with parsed YAML frontmatter.
pub fn scan_markdown_memories(home_dir: &Path) -> Result<Vec<MemoryImportItem>> {
    let mut items = Vec::new();

    let claude_projects = home_dir.join(".claude/projects");
    if claude_projects.is_dir() {
        for entry in fs::read_dir(&claude_projects)? {
            let entry = entry?;
            let proj_dir = entry.path();
            if !proj_dir.is_dir() {
                continue;
            }
            let project_slug = proj_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let mem_dir = proj_dir.join("memory");
            if !mem_dir.is_dir() {
                continue;
            }
            collect_markdown_files_in_dir(&mem_dir, "claude_markdown", &project_slug, &mut items)?;
        }
    }

    let codex_memories = home_dir.join(".codex/memories");
    if codex_memories.is_dir() {
        collect_markdown_files_recursive(&codex_memories, "codex_markdown", "codex", &mut items)?;
    }

    Ok(items)
}

fn collect_markdown_files_in_dir(
    dir: &Path,
    source_kind: &str,
    project_slug: &str,
    out: &mut Vec<MemoryImportItem>,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file()
            && path.extension().and_then(|e| e.to_str()) == Some("md")
            && let Some(item) = parse_markdown_memory_file(&path, source_kind, project_slug)?
        {
            out.push(item);
        }
    }
    Ok(())
}

fn collect_markdown_files_recursive(
    dir: &Path,
    source_kind: &str,
    project_slug: &str,
    out: &mut Vec<MemoryImportItem>,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_markdown_files_recursive(&path, source_kind, project_slug, out)?;
        } else if path.is_file()
            && let Some(item) = parse_markdown_memory_file(&path, source_kind, project_slug)?
        {
            out.push(item);
        }
    }
    Ok(())
}

fn parse_markdown_memory_file(
    path: &Path,
    source_kind: &str,
    project_slug: &str,
) -> Result<Option<MemoryImportItem>> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed reading markdown memory {}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(None);
    }

    let (fm, body) = split_yaml_frontmatter(&raw);
    let body_trimmed = body.trim();
    if body_trimmed.is_empty() {
        return Ok(None);
    }

    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("memory");
    let title = fm
        .get("name")
        .or_else(|| fm.get("title"))
        .cloned()
        .unwrap_or_else(|| stem.to_string());
    let description = fm.get("description").cloned().unwrap_or_default();
    let mem_type = fm
        .get("type")
        .or_else(|| fm.get("metadata.type"))
        .cloned()
        .unwrap_or_default();

    let content = if description.trim().is_empty() {
        body_trimmed.to_string()
    } else {
        format!("{description}\n\n{body_trimmed}")
    };

    let mut tags = vec![format!("source:{source_kind}")];
    if !project_slug.is_empty() {
        tags.push(format!("project:{project_slug}"));
    }
    if !mem_type.is_empty() {
        tags.push(format!("type:{mem_type}"));
    }

    let lesson_kind = match mem_type.trim().to_ascii_lowercase().as_str() {
        "feedback" | "user" => LessonKindCode::Preference.as_i32(),
        "project" => LessonKindCode::Architecture.as_i32(),
        "reference" => LessonKindCode::Workflow.as_i32(),
        _ => LessonKindCode::Convention.as_i32(),
    };

    let created_at_unix_ms = fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|st| st.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0);

    let metadata_json = serde_json::to_string(&json!({
        "source": source_kind,
        "file_path": path.display().to_string(),
        "project": project_slug,
        "frontmatter": fm,
    }))
    .unwrap_or_else(|_| "{}".to_string());

    Ok(Some(MemoryImportItem {
        external_id: format!("{source_kind}:{}", path.display()),
        scope_code: ScopeCode::Workspace.as_i32(),
        domain_code: DomainCode::General.as_i32(),
        lesson_kind,
        title,
        content,
        tags,
        file_refs: vec![path.display().to_string()],
        created_at_unix_ms,
        embedding: Vec::new(),
        metadata_json,
    }))
}

fn split_yaml_frontmatter(raw: &str) -> (BTreeMap<String, String>, &str) {
    let mut map = BTreeMap::new();
    let Some(rest) = raw
        .strip_prefix("---\n")
        .or_else(|| raw.strip_prefix("---\r\n"))
    else {
        return (map, raw);
    };

    let end_idx = rest
        .find("\n---\n")
        .map(|i| (i, i + 5))
        .or_else(|| rest.find("\r\n---\r\n").map(|i| (i, i + 7)));
    let Some((yaml_end, body_start)) = end_idx else {
        return (map, raw);
    };

    let yaml_block = &rest[..yaml_end];
    let mut section_prefix = String::new();
    for line in yaml_block.lines() {
        let indent = line.len() - line.trim_start().len();
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if indent == 0 {
            section_prefix.clear();
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim().trim_matches('"').trim_matches('\'');
            if val.is_empty() && indent == 0 {
                section_prefix = key.to_string();
            } else if !key.is_empty() && !val.is_empty() {
                let full_key = if indent > 0 && !section_prefix.is_empty() {
                    format!("{section_prefix}.{key}")
                } else {
                    key.to_string()
                };
                map.insert(full_key, val.to_string());
            }
        }
    }

    (map, &rest[body_start..])
}

fn payload_str(map: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn extract_vector_floats(val: Option<&Value>) -> Vec<f32> {
    let Some(v) = val else {
        return Vec::new();
    };
    match v {
        Value::Array(arr) => arr
            .iter()
            .filter_map(Value::as_f64)
            .map(|n| n as f32)
            .collect(),
        Value::Object(map) => {
            if let Some(first) = map.get("default").or_else(|| map.values().next()) {
                extract_vector_floats(Some(first))
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

fn parse_timestamp_unix_ms(val: &Value) -> Option<i64> {
    match val {
        Value::Number(n) => n
            .as_i64()
            .map(|v| if v < 10_000_000_000 { v * 1_000 } else { v }),
        Value::String(s) => {
            if let Ok(dt) = time::OffsetDateTime::parse(s.trim(), &Rfc3339) {
                i64::try_from(dt.unix_timestamp_nanos() / 1_000_000).ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

fn map_category_to_domain(category: &str) -> i32 {
    match category.trim().to_ascii_lowercase().as_str() {
        "security" => DomainCode::Security.as_i32(),
        "architecture" | "arch" => DomainCode::Architecture.as_i32(),
        "docs" | "documentation" => DomainCode::Documentation.as_i32(),
        "testing" | "test" => DomainCode::Testing.as_i32(),
        "ops" | "operations" | "infra" => DomainCode::Operations.as_i32(),
        "tpm" => DomainCode::Tpm.as_i32(),
        "ea" => DomainCode::Ea.as_i32(),
        _ => DomainCode::General.as_i32(),
    }
}
