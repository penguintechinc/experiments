//! CLI domain shortcuts and appliance administration subcommands: `action`,
//! `handoff`, `recall`, `pref`, `fact`, `note`, `lesson`, `drop`, `rule`, `distill`,
//! `skill`, `board`, `task`, `config`, and `healthcheck`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use aa_edge::paths::write_private_atomic;
use aa_edge::{CreateHandoffHttpRequest, UniversalActionHttpRequest, UniversalActionHttpResponse};
use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::config::AssistantConfig;
use aa_protocol::enums::{DomainCode, HarnessKind, ScopeCode};
use aa_protocol::proto::RunDistillationRequest;
use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand};
use serde_json::json;
use toml_edit::{DocumentMut, Item, Table, value};

use crate::backend::WrapperClient;

/// Arguments for `aia action`.
#[derive(Debug, Clone, Args)]
pub struct ActionArgs {
    /// Read canonical JSON request from stdin and emit JSON response.
    #[arg(long)]
    pub json: bool,
    /// Target resource (`memory`, `task`, `note`, `rule`, `proposal`, `package`, `doc_watch`, `handoff`, `activity`, `status`).
    #[arg(long)]
    pub resource: Option<String>,
    /// Action verb (`search`, `list`, `get`, `create`, `update`, `delete`, `claim`, `complete`, `handoff`, `distill`).
    #[arg(long)]
    pub verb: Option<String>,
    /// Target record UUID.
    #[arg(long)]
    pub target_id: Option<String>,
    /// Search query text.
    #[arg(long)]
    pub query: Option<String>,
    /// Record title.
    #[arg(long)]
    pub title: Option<String>,
    /// Record body/content text.
    #[arg(long)]
    pub body: Option<String>,
    /// Visibility scope (`global`, `tenant`, `team`, `workspace`, `user`, `session`).
    #[arg(long)]
    pub scope: Option<String>,
    /// Functional domain (`general`, `ea`, `tpm`, `architecture`, `security`, `documentation`, `testing`, `operations`).
    #[arg(long)]
    pub domain: Option<String>,
    /// Target status string.
    #[arg(long)]
    pub status: Option<String>,
    /// Task priority (`low`, `medium`, `high`, `critical`).
    #[arg(long)]
    pub priority: Option<String>,
    /// Comma-separated or repeated tags.
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    /// Referenced workspace file paths.
    #[arg(long = "file-ref")]
    pub file_refs: Vec<String>,
    /// Maximum returned records.
    #[arg(long)]
    pub limit: Option<u32>,
}

/// Arguments for `aia handoff` and `aia drop`.
#[derive(Debug, Clone, Args)]
pub struct HandoffArgs {
    /// Destination agent, pane ID, or harness label.
    #[arg(long)]
    pub to: String,
    /// Handoff title.
    #[arg(long)]
    pub title: String,
    /// Detailed handoff summary text.
    #[arg(long, default_value = "")]
    pub summary: String,
    /// Destination session ID override.
    #[arg(long)]
    pub to_session: Option<String>,
    /// Open workspace file paths included in handoff.
    #[arg(long = "open-file")]
    pub open_files: Vec<String>,
    /// Recommended next step descriptions.
    #[arg(long = "next-step")]
    pub next_steps: Vec<String>,
    /// Known blocker descriptions.
    #[arg(long = "blocker")]
    pub blockers: Vec<String>,
    /// Optional TTL in seconds.
    #[arg(long, default_value_t = 0)]
    pub ttl_seconds: i64,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Subcommands for `aia rule`.
#[derive(Debug, Clone, Subcommand)]
pub enum RuleCmd {
    /// List active governance rules.
    List {
        /// Optional domain filter.
        #[arg(long)]
        domain: Option<String>,
        /// Maximum rules to return.
        #[arg(long, default_value_t = 50)]
        limit: u32,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Create a new architectural or governance rule.
    Add {
        /// Unique short rule code (e.g. `PT-RUST-NO-UNWRAP`).
        #[arg(long)]
        code: String,
        /// Rule title.
        #[arg(long)]
        title: String,
        /// Target file path glob pattern.
        #[arg(long)]
        glob: String,
        /// Regular expression pattern to flag.
        #[arg(long)]
        regex: String,
        /// Detailed rationale description.
        #[arg(long, default_value = "")]
        description: String,
        /// Scope (`workspace`, `team`, `tenant`).
        #[arg(long, default_value = "workspace")]
        scope: String,
        /// Domain (`architecture`, `security`, `tpm`, etc.).
        #[arg(long, default_value = "architecture")]
        domain: String,
        /// Severity (`hint`, `info`, `warning`, `error`, `critical`).
        #[arg(long, default_value = "warning")]
        severity: String,
        /// Mark matches as blocking.
        #[arg(long)]
        blocking: bool,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Toggle an existing rule between active and archived/disabled.
    Toggle {
        /// Rule UUID or rule code.
        target: String,
        /// Target status (`active`, `archived`, `deprecated`).
        #[arg(long)]
        status: Option<String>,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Arguments for `aia distill`.
#[derive(Debug, Clone, Args)]
pub struct DistillArgs {
    /// Preview distilled lessons and candidate rule proposals without persisting writes.
    #[arg(long)]
    pub dry_run: bool,
    /// Target domain (`general`, `ea`, `tpm`, `architecture`, `security`, etc.).
    #[arg(long, default_value = "general")]
    pub domain: String,
    /// Target scope (`workspace`, `team`, `tenant`).
    #[arg(long, default_value = "workspace")]
    pub scope: String,
    /// Lookback window in hours.
    #[arg(long)]
    pub lookback_hours: Option<u32>,
    /// Minimum corroborating signals required.
    #[arg(long, alias = "min-signal-count")]
    pub min_signals: Option<u32>,
    /// Emit machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

/// Subcommands for `aia skill`.
#[derive(Debug, Clone, Subcommand)]
pub enum SkillCmd {
    /// List distilled skill packages.
    List {
        /// Optional status filter (`candidate`, `staging`, `published`).
        #[arg(long)]
        status: Option<String>,
        /// Maximum items to return.
        #[arg(long, default_value_t = 25)]
        limit: u32,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Approve/publish a candidate skill package or rule proposal.
    Approve {
        /// Skill package or proposal UUID.
        id: String,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Dismiss/revoke a candidate skill package or rule proposal.
    Dismiss {
        /// Skill package or proposal UUID.
        id: String,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Subcommands for `aia board`.
#[derive(Debug, Clone, Subcommand)]
pub enum BoardCmd {
    /// List Kanban tasks/boards for the active workspace.
    List {
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Create a new board/workspace coordination task.
    Create {
        /// Board or milestone title.
        title: String,
        /// Optional description.
        #[arg(long, default_value = "")]
        description: String,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Trigger bidirectional GitHub Projects v2 synchronization.
    Sync {
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Import workspace `.TODO` and `.PLAN` markdown files onto the board.
    Import {
        /// Workspace path containing `.TODO` / `.PLAN` (defaults to current directory).
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Subcommands for `aia task`.
#[derive(Debug, Clone, Subcommand)]
pub enum TaskCmd {
    /// List Kanban tasks.
    List {
        /// Optional status filter (`backlog`, `todo`, `in_progress`, `blocked`, `in_review`, `done`).
        #[arg(long)]
        status: Option<String>,
        /// Optional domain filter.
        #[arg(long)]
        domain: Option<String>,
        /// Maximum items to return.
        #[arg(long, default_value_t = 30)]
        limit: u32,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Create a new Kanban task.
    Create {
        /// Task title.
        title: String,
        /// Optional task body/description.
        #[arg(long, default_value = "")]
        body: String,
        /// Priority (`low`, `medium`, `high`, `critical`).
        #[arg(long, default_value = "medium")]
        priority: String,
        /// Domain (`general`, `ea`, `tpm`, etc.).
        #[arg(long, default_value = "ea")]
        domain: String,
        /// Linked workspace files.
        #[arg(long = "file-ref")]
        file_refs: Vec<String>,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Update an existing Kanban task.
    Update {
        /// Task UUID.
        id: String,
        /// New task status (`backlog`, `todo`, `in_progress`, `blocked`, `in_review`, `done`, `cancelled`).
        #[arg(long)]
        status: Option<String>,
        /// Updated title.
        #[arg(long)]
        title: Option<String>,
        /// Updated body.
        #[arg(long)]
        body: Option<String>,
        /// Updated priority.
        #[arg(long)]
        priority: Option<String>,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Subcommands for `aia forum` (intra-repo operator-monitored message boards).
#[derive(Debug, Clone, Subcommand)]
pub enum ForumCmd {
    /// List topics in the active repository's forum.
    Topics {
        /// Maximum topics to return.
        #[arg(long, default_value_t = 25)]
        limit: u32,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Read posts from a repository forum topic (pinned operator directives sort first).
    Read {
        /// Optional topic slug filter (e.g. `swarm`, `general`, `architecture`).
        #[arg(long)]
        topic: Option<String>,
        /// Maximum posts to return.
        #[arg(long, default_value_t = 25)]
        limit: u32,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Publish a post to an intra-repo forum topic.
    Post {
        /// Topic slug (auto-created in this repo if missing).
        #[arg(long, default_value = "general")]
        topic: String,
        /// Post body content.
        body: String,
        /// Semantic post kind (`update`, `question`, `decision`, `blocker`, `context`, `plan`, `operator_directive`, `handoff`).
        #[arg(long, default_value = "update")]
        kind: String,
        /// Optional author kind (`agent`, `subagent`, `operator`, `system`).
        #[arg(long)]
        author_kind: Option<String>,
        /// Pin post so it surfaces first in hook injections.
        #[arg(long)]
        pinned: bool,
        /// Referenced workspace file paths.
        #[arg(long = "file-ref")]
        file_refs: Vec<String>,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Subcommands for `aia dm` (unicast point-to-point Direct Messages).
#[derive(Debug, Clone, Subcommand)]
pub enum DmCmd {
    /// Send a unicast Direct Message (intra-repo or inter-repo; broadcast forbidden).
    Send {
        /// Target session ID.
        #[arg(long)]
        to_session: Option<String>,
        /// Target pane ID.
        #[arg(long)]
        to_pane: Option<String>,
        /// Optional target repository root path.
        #[arg(long)]
        to_workspace: Option<String>,
        /// Short subject line.
        #[arg(long, default_value = "")]
        subject: String,
        /// Message body text.
        body: String,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// List unread/recent Direct Messages addressed to a session or pane (or all for operator audit).
    Inbox {
        /// Optional recipient session ID filter.
        #[arg(long)]
        session: Option<String>,
        /// Optional recipient pane ID filter.
        #[arg(long)]
        pane: Option<String>,
        /// Include already-acknowledged messages.
        #[arg(long)]
        all: bool,
        /// Maximum messages to return.
        #[arg(long, default_value_t = 20)]
        limit: u32,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Acknowledge / mark a Direct Message as read.
    Ack {
        /// Direct Message UUID.
        id: String,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Subcommands for `aia config`.
#[derive(Debug, Clone, Subcommand)]
pub enum ConfigCmd {
    /// Display resolved effective configuration across global, workspace, and env layers.
    Show {
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Persist a configuration key into `~/.config/agentic-assistant/config.toml` (or `--file`).
    Set {
        /// Dotted TOML key path (e.g. `modes.ea`, `wrapper.server_endpoint`, `hooks.sync_timeout_ms`).
        key: String,
        /// New value parsed as bool, integer, float, or string.
        val: String,
        /// Override config TOML file path.
        #[arg(long)]
        file: Option<PathBuf>,
    },
}

/// Executes `aia action`.
pub async fn run_action(args: ActionArgs, config: &AssistantConfig) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    let req = if args.json && args.resource.is_none() && args.verb.is_none() {
        let mut raw = String::new();
        std::io::stdin()
            .take(4 * 1024 * 1024)
            .read_to_string(&mut raw)?;
        if raw.trim().is_empty() {
            bail!(
                "`aia action --json` expects UniversalAction JSON on stdin when --resource/--verb are omitted"
            );
        }
        serde_json::from_str::<UniversalActionHttpRequest>(&raw)
            .context("invalid JSON passed to `aia action --json` stdin")?
    } else {
        UniversalActionHttpRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            resource: args
                .resource
                .ok_or_else(|| anyhow!("missing required --resource"))?,
            verb: args
                .verb
                .ok_or_else(|| anyhow!("missing required --verb"))?,
            target_id: args.target_id,
            query: args.query,
            scope: args.scope,
            domain: args.domain,
            status: args.status,
            priority: args.priority,
            title: args.title,
            body: args.body,
            tags: args.tags,
            file_refs: args.file_refs,
            limit: args.limit,
            ..Default::default()
        }
    };

    let resp = client.dispatch_action(req).await?;
    print_action_response(&resp, args.json)
}

/// Executes `aia handoff` / `aia drop`.
pub async fn run_handoff(args: HandoffArgs, config: &AssistantConfig) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    let to_harness_label = aa_edge::parse_harness_label(&args.to).map(|k| k.as_str().to_string());
    let req = CreateHandoffHttpRequest {
        api_version: SUPPORTED_API_VERSION.to_string(),
        to_session_id: args.to_session.unwrap_or_default(),
        to_pane_id: args.to,
        to_harness_label,
        title: args.title,
        summary: args.summary,
        open_files: args.open_files,
        next_steps: args.next_steps,
        blocker_notes: args.blockers,
        ttl_seconds: args.ttl_seconds,
        ..Default::default()
    };
    let resp = client.create_handoff(req).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        println!(
            "Created handoff `{}` (id={}, queued_offline={}) -> {}",
            resp.handoff.title, resp.handoff.id, resp.queued_offline, resp.handoff.to_pane_id
        );
    }
    Ok(())
}

/// Executes `aia recall <query>`.
pub async fn run_recall(
    query: String,
    scope: Option<String>,
    domain: Option<String>,
    limit: u32,
    as_json: bool,
    config: &AssistantConfig,
) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    let resp = client
        .dispatch_action(UniversalActionHttpRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            resource: "memory".to_string(),
            verb: "search".to_string(),
            query: Some(query),
            scope,
            domain,
            limit: Some(limit),
            ..Default::default()
        })
        .await?;
    print_action_response(&resp, as_json)
}

/// Executes `aia pref <key> <text>`.
pub async fn run_pref(
    key: String,
    text: String,
    scope: String,
    as_json: bool,
    config: &AssistantConfig,
) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    let mut attributes = BTreeMap::new();
    attributes.insert("preference_key".to_string(), key.clone());
    let resp = client
        .dispatch_action(UniversalActionHttpRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            resource: "memory".to_string(),
            verb: "create".to_string(),
            title: Some(format!("pref:{key}")),
            body: Some(text),
            scope: Some(scope),
            domain: Some("ea".to_string()),
            kind: Some("preference".to_string()),
            tags: vec!["preference".to_string(), format!("pref:{key}")],
            attributes,
            ..Default::default()
        })
        .await?;
    print_action_response(&resp, as_json)
}

/// Executes `aia fact <title> <text>`.
pub async fn run_fact(
    title: String,
    text: String,
    scope: String,
    domain: String,
    tags: Vec<String>,
    as_json: bool,
    config: &AssistantConfig,
) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    let mut all_tags = tags;
    all_tags.push("fact".to_string());
    let resp = client
        .dispatch_action(UniversalActionHttpRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            resource: "memory".to_string(),
            verb: "create".to_string(),
            title: Some(title),
            body: Some(text),
            scope: Some(scope),
            domain: Some(domain),
            kind: Some("convention".to_string()),
            tags: all_tags,
            ..Default::default()
        })
        .await?;
    print_action_response(&resp, as_json)
}

/// Executes `aia note <title> <text>`.
pub async fn run_note(
    title: String,
    text: String,
    kind: String,
    scope: String,
    domain: String,
    as_json: bool,
    config: &AssistantConfig,
) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    let resp = client
        .dispatch_action(UniversalActionHttpRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            resource: "note".to_string(),
            verb: "create".to_string(),
            title: Some(title),
            body: Some(text),
            kind: Some(kind),
            scope: Some(scope),
            domain: Some(domain),
            ..Default::default()
        })
        .await?;
    print_action_response(&resp, as_json)
}

/// Executes `aia lesson --kind <kind> <title> <text>`.
#[allow(clippy::too_many_arguments)]
pub async fn run_lesson(
    kind: String,
    title: String,
    text: String,
    scope: String,
    domain: String,
    file_refs: Vec<String>,
    as_json: bool,
    config: &AssistantConfig,
) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    let mut attributes = BTreeMap::new();
    attributes.insert("lesson_label".to_string(), kind.clone());
    let resp = client
        .dispatch_action(UniversalActionHttpRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            resource: "memory".to_string(),
            verb: "create".to_string(),
            title: Some(title),
            body: Some(text),
            kind: Some(kind.clone()),
            scope: Some(scope),
            domain: Some(domain),
            tags: vec!["lesson".to_string(), format!("kind:{kind}")],
            file_refs,
            attributes,
            ..Default::default()
        })
        .await?;
    print_action_response(&resp, as_json)
}

/// Executes `aia rule <list|add|toggle>`.
pub async fn run_rule_command(cmd: RuleCmd, config: &AssistantConfig) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    match cmd {
        RuleCmd::List {
            domain,
            limit,
            json,
        } => {
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "rule".to_string(),
                    verb: "list".to_string(),
                    domain,
                    limit: Some(limit),
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        RuleCmd::Add {
            code,
            title,
            glob,
            regex,
            description,
            scope,
            domain,
            severity,
            blocking,
            json,
        } => {
            let mut attributes = BTreeMap::new();
            attributes.insert("code".to_string(), code);
            attributes.insert("pattern_glob".to_string(), glob);
            attributes.insert("match_expression".to_string(), regex);
            attributes.insert("severity".to_string(), severity);
            attributes.insert("blocking".to_string(), blocking.to_string());
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "rule".to_string(),
                    verb: "create".to_string(),
                    title: Some(title),
                    body: Some(description),
                    scope: Some(scope),
                    domain: Some(domain),
                    attributes,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        RuleCmd::Toggle {
            target,
            status,
            json,
        } => {
            let mut attributes = BTreeMap::new();
            attributes.insert("toggle".to_string(), "true".to_string());
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "rule".to_string(),
                    verb: "update".to_string(),
                    target_id: Some(target),
                    status,
                    attributes,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
    }
}

/// Executes `aia distill`.
pub async fn run_distill(args: DistillArgs, config: &AssistantConfig) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    let domain_code = args
        .domain
        .parse::<DomainCode>()
        .map(DomainCode::as_i32)
        .unwrap_or_else(|_| DomainCode::General.as_i32());
    let scope_code = args
        .scope
        .parse::<ScopeCode>()
        .map(ScopeCode::as_i32)
        .unwrap_or_else(|_| ScopeCode::Workspace.as_i32());

    let req = RunDistillationRequest {
        api_version: SUPPORTED_API_VERSION.to_string(),
        context: Some(client.default_request_context(HarnessKind::GenericMcp)),
        domain_code,
        scope_code,
        lookback_hours: args.lookback_hours.unwrap_or(config.distill.lookback_hours),
        min_signal_count: args.min_signals.unwrap_or(config.distill.min_signal_count),
        dry_run: args.dry_run,
        auto_propose_rules: config.distill.auto_propose_rules,
    };
    let resp = client.run_distillation(req).await?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "run_id": resp.run_id,
                "examined_events": resp.examined_events,
                "distilled_memories": resp.distilled_memories.iter().map(aa_edge::MemoryJson::from).collect::<Vec<_>>(),
                "candidate_packages": resp.candidate_packages.iter().map(aa_edge::SkillPackageJson::from).collect::<Vec<_>>(),
                "rule_proposals": resp.rule_proposals.iter().map(aa_edge::RuleProposalJson::from).collect::<Vec<_>>(),
                "completed_at_unix_ms": resp.completed_at_unix_ms,
            }))?
        );
    } else {
        println!(
            "Distillation run {} (dry_run={}): examined {} events -> {} memories, {} packages, {} rule proposals",
            resp.run_id,
            args.dry_run,
            resp.examined_events,
            resp.distilled_memories.len(),
            resp.candidate_packages.len(),
            resp.rule_proposals.len()
        );
    }
    Ok(())
}

/// Executes `aia skill <list|approve|dismiss>`.
pub async fn run_skill_command(cmd: SkillCmd, config: &AssistantConfig) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    match cmd {
        SkillCmd::List {
            status,
            limit,
            json,
        } => {
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "package".to_string(),
                    verb: "list".to_string(),
                    status,
                    limit: Some(limit),
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        SkillCmd::Approve { id, json } => {
            let mut attributes = BTreeMap::new();
            attributes.insert("decision".to_string(), "approve".to_string());
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "package".to_string(),
                    verb: "approve".to_string(),
                    target_id: Some(id),
                    status: Some("published".to_string()),
                    attributes,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        SkillCmd::Dismiss { id, json } => {
            let mut attributes = BTreeMap::new();
            attributes.insert("decision".to_string(), "dismiss".to_string());
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "package".to_string(),
                    verb: "dismiss".to_string(),
                    target_id: Some(id),
                    status: Some("revoked".to_string()),
                    attributes,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
    }
}

/// Executes `aia board <list|create|sync>`.
pub async fn run_board_command(cmd: BoardCmd, config: &AssistantConfig) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    match cmd {
        BoardCmd::List { json } => {
            let mut attributes = BTreeMap::new();
            attributes.insert("view".to_string(), "board".to_string());
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "task".to_string(),
                    verb: "list".to_string(),
                    attributes,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        BoardCmd::Create {
            title,
            description,
            json,
        } => {
            let mut attributes = BTreeMap::new();
            attributes.insert("board_item".to_string(), "true".to_string());
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "task".to_string(),
                    verb: "create".to_string(),
                    title: Some(title),
                    body: Some(description),
                    domain: Some("ea".to_string()),
                    attributes,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        BoardCmd::Sync { json } => {
            let mut attributes = BTreeMap::new();
            attributes.insert("sync_github".to_string(), "true".to_string());
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "status".to_string(),
                    verb: "update".to_string(),
                    attributes,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        BoardCmd::Import { workspace, json } => {
            let resolved_ws = match workspace {
                Some(p) if p.is_relative() => {
                    std::env::current_dir().map(|cwd| cwd.join(&p)).unwrap_or(p)
                }
                Some(p) => p,
                None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            };
            let import_client = WrapperClient::new(config.clone(), Some(resolved_ws));
            let resp = import_client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "board".to_string(),
                    verb: "import_todo_plan".to_string(),
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
    }
}

/// Executes `aia task <list|create|update>`.
pub async fn run_task_command(cmd: TaskCmd, config: &AssistantConfig) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    match cmd {
        TaskCmd::List {
            status,
            domain,
            limit,
            json,
        } => {
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "task".to_string(),
                    verb: "list".to_string(),
                    status,
                    domain,
                    limit: Some(limit),
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        TaskCmd::Create {
            title,
            body,
            priority,
            domain,
            file_refs,
            json,
        } => {
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "task".to_string(),
                    verb: "create".to_string(),
                    title: Some(title),
                    body: Some(body),
                    priority: Some(priority),
                    domain: Some(domain),
                    file_refs,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        TaskCmd::Update {
            id,
            status,
            title,
            body,
            priority,
            json,
        } => {
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "task".to_string(),
                    verb: "update".to_string(),
                    target_id: Some(id),
                    status,
                    title,
                    body,
                    priority,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
    }
}

/// Executes `aia forum <topics|read|post>`.
pub async fn run_forum_command(cmd: ForumCmd, config: &AssistantConfig) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    match cmd {
        ForumCmd::Topics { limit, json } => {
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "forum".to_string(),
                    verb: "topics".to_string(),
                    limit: Some(limit),
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        ForumCmd::Read { topic, limit, json } => {
            let mut attributes = BTreeMap::new();
            if let Some(slug) = topic.filter(|s| !s.trim().is_empty()) {
                attributes.insert("topic_slug".to_string(), slug);
            }
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "forum".to_string(),
                    verb: "posts".to_string(),
                    limit: Some(limit),
                    attributes,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        ForumCmd::Post {
            topic,
            body,
            kind,
            author_kind,
            pinned,
            file_refs,
            json,
        } => {
            let mut attributes = BTreeMap::new();
            attributes.insert("topic_slug".to_string(), topic);
            attributes.insert("post_kind".to_string(), kind);
            if let Some(ak) = author_kind {
                attributes.insert("author_kind".to_string(), ak);
            }
            if pinned {
                attributes.insert("pinned".to_string(), "true".to_string());
            }
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "forum".to_string(),
                    verb: "post".to_string(),
                    body: Some(body),
                    file_refs,
                    attributes,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
    }
}

/// Executes `aia dm <send|inbox|ack>`.
pub async fn run_dm_command(cmd: DmCmd, config: &AssistantConfig) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    match cmd {
        DmCmd::Send {
            to_session,
            to_pane,
            to_workspace,
            subject,
            body,
            json,
        } => {
            let mut attributes = BTreeMap::new();
            if let Some(ts) = to_session {
                attributes.insert("to_session_id".to_string(), ts);
            }
            if let Some(tp) = to_pane {
                attributes.insert("to_pane_id".to_string(), tp);
            }
            if let Some(tw) = to_workspace {
                attributes.insert("to_workspace_path".to_string(), tw);
            }
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "dm".to_string(),
                    verb: "send".to_string(),
                    title: (!subject.trim().is_empty()).then_some(subject),
                    body: Some(body),
                    attributes,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        DmCmd::Inbox {
            session,
            pane,
            all,
            limit,
            json,
        } => {
            let mut attributes = BTreeMap::new();
            if let Some(s) = session {
                attributes.insert("to_session_id".to_string(), s);
            }
            if let Some(p) = pane {
                attributes.insert("to_pane_id".to_string(), p);
            }
            attributes.insert("unread_only".to_string(), (!all).to_string());
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "dm".to_string(),
                    verb: "inbox".to_string(),
                    limit: Some(limit),
                    attributes,
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
        DmCmd::Ack { id, json } => {
            let resp = client
                .dispatch_action(UniversalActionHttpRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    resource: "dm".to_string(),
                    verb: "ack".to_string(),
                    target_id: Some(id),
                    ..Default::default()
                })
                .await?;
            print_action_response(&resp, json)
        }
    }
}

/// Executes `aia config <show|set>`.
pub fn run_config_command(cmd: ConfigCmd, config: &AssistantConfig) -> Result<()> {
    match cmd {
        ConfigCmd::Show { json } => {
            if json {
                println!("{}", serde_json::to_string_pretty(config)?);
            } else {
                println!("{}", toml::to_string_pretty(config)?);
            }
        }
        ConfigCmd::Set { key, val, file } => {
            let target_path = file
                .or_else(AssistantConfig::default_global_path)
                .ok_or_else(|| anyhow!("unable to resolve config file path"))?;
            set_config_toml_key(&target_path, &key, &val)?;
            println!("Updated `{key}` in {}", target_path.display());
        }
    }
    Ok(())
}

/// Updates a dotted TOML key in `config_path` preserving comments via `toml_edit`,
/// validating against [`AssistantConfig`] before atomically persisting the file.
pub fn set_config_toml_key(config_path: &PathBuf, dotted_key: &str, raw_val: &str) -> Result<()> {
    let parts: Vec<&str> = dotted_key
        .split('.')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() < 2 {
        bail!("config key `{dotted_key}` must be dotted `<section>.<field>` (e.g. `modes.ea`)");
    }

    let existing = if config_path.is_file() {
        fs::read_to_string(config_path)?
    } else {
        String::new()
    };
    let mut doc = if existing.trim().is_empty() {
        DocumentMut::new()
    } else {
        existing
            .parse::<DocumentMut>()
            .with_context(|| format!("failed parsing TOML {}", config_path.display()))?
    };

    let mut cur_table = doc.as_table_mut();
    for &section in &parts[..parts.len() - 1] {
        if !cur_table.contains_key(section) || !cur_table[section].is_table() {
            let mut child = Table::new();
            child.set_implicit(false);
            cur_table.insert(section, Item::Table(child));
        }
        cur_table = cur_table[section]
            .as_table_mut()
            .ok_or_else(|| anyhow!("failed descending into TOML table `{section}`"))?;
    }

    let leaf = parts[parts.len() - 1];
    let parsed_item = parse_toml_scalar_item(raw_val);
    cur_table.insert(leaf, parsed_item);

    let rendered = doc.to_string();
    let empty_env = BTreeMap::new();
    AssistantConfig::from_sources(
        Some(&rendered),
        &config_path.display().to_string(),
        None,
        "workspace",
        &empty_env,
    )
    .context("config update failed schema validation")?;

    write_private_atomic(config_path, rendered.as_bytes())
        .map_err(|err| anyhow!("failed writing config {}: {err}", config_path.display()))?;
    Ok(())
}

/// Executes `aia healthcheck [--json]`.
pub async fn run_healthcheck(as_json: bool, config: &AssistantConfig) -> Result<()> {
    let client = WrapperClient::new(config.clone(), std::env::current_dir().ok());
    let timeout = Duration::from_millis(config.wrapper.connect_timeout_ms.max(1_000));

    let edge_res = client.edge_health(timeout).await;
    let server_res = client.server_health(timeout).await;

    let edge_ok = edge_res.is_ok();
    let server_ok = server_res.is_ok();

    if as_json {
        let payload = json!({
            "ok": server_ok,
            "edge": match &edge_res {
                Ok(h) => json!({
                    "healthy": true,
                    "endpoint": client.edge_endpoint(),
                    "server_connected": h.server_connected,
                    "generation": h.generation,
                    "ea_enabled": h.ea_enabled,
                    "tpm_enabled": h.tpm_enabled,
                    "spool_pending": h.spool_pending,
                }),
                Err(err) => json!({
                    "healthy": false,
                    "endpoint": client.edge_endpoint(),
                    "error": err.to_string(),
                }),
            },
            "server": match &server_res {
                Ok(snapshot_gen) => json!({
                    "healthy": true,
                    "endpoint": config.wrapper.server_endpoint,
                    "snapshot_generation": snapshot_gen,
                }),
                Err(err) => json!({
                    "healthy": false,
                    "endpoint": config.wrapper.server_endpoint,
                    "error": err.to_string(),
                }),
            }
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        match &edge_res {
            Ok(h) => println!(
                "aia edge ({}): OK (server_connected={}, generation={}, EA={}, TPM={}, spool_pending={})",
                client.edge_endpoint(),
                h.server_connected,
                h.generation,
                h.ea_enabled,
                h.tpm_enabled,
                h.spool_pending
            ),
            Err(err) => println!("aia edge ({}): DOWN ({err})", client.edge_endpoint()),
        }
        match &server_res {
            Ok(snapshot_gen) => println!(
                "aia serve ({}): OK (snapshot_generation={snapshot_gen})",
                config.wrapper.server_endpoint
            ),
            Err(err) => println!(
                "aia serve ({}): DOWN ({err})",
                config.wrapper.server_endpoint
            ),
        }
    }

    if !server_ok && !edge_ok {
        bail!("neither aia serve nor aia edge is reachable");
    }
    if !server_ok {
        bail!("aia serve gRPC endpoint is unreachable");
    }
    Ok(())
}

fn parse_toml_scalar_item(raw: &str) -> Item {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        return value(true);
    }
    if trimmed.eq_ignore_ascii_case("false") {
        return value(false);
    }
    if let Ok(int_val) = trimmed.parse::<i64>() {
        return value(int_val);
    }
    if let Ok(float_val) = trimmed.parse::<f64>() {
        return value(float_val);
    }
    value(trimmed)
}

fn print_action_response(resp: &UniversalActionHttpResponse, as_json: bool) -> Result<()> {
    if as_json {
        println!("{}", serde_json::to_string_pretty(resp)?);
        if !resp.ok {
            bail!("action failed: {}", resp.summary);
        }
        return Ok(());
    }

    if !resp.ok {
        bail!("{}", resp.summary);
    }
    println!("{}", resp.summary);
    for m in &resp.memories {
        println!("  [memory:{}] {} — {}", m.id, m.title, m.content);
    }
    for t in &resp.tasks {
        let owner = t.assigned_to.as_deref().unwrap_or("unassigned");
        println!("  [task:{}] ({}) {} [@{}]", t.id, t.status, t.title, owner);
    }
    for n in &resp.notes {
        println!("  [note:{}] ({}) {} — {}", n.id, n.kind, n.title, n.body);
    }
    for r in &resp.rules {
        println!(
            "  [rule:{}] {} ({}) {}",
            r.code, r.title, r.severity, r.pattern_glob
        );
    }
    for p in &resp.packages {
        println!(
            "  [skill:{}] {} v{} — {}",
            p.id, p.name, p.version, p.summary
        );
    }
    for h in &resp.handoffs {
        println!(
            "  [handoff:{}] {} -> {}: {}",
            h.id, h.title, h.to_pane_id, h.summary
        );
    }
    for a in &resp.activities {
        println!(
            "  [pane:{}] {} ({})",
            a.pane_id, a.summary, a.active_file_path
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct BoardTestCli {
        #[command(subcommand)]
        cmd: BoardCmd,
    }

    #[test]
    fn board_import_subcommand_parses_workspace_and_json_flags() {
        let parsed =
            BoardTestCli::try_parse_from(["board", "import", "--workspace", "/tmp/ws", "--json"])
                .unwrap();
        match parsed.cmd {
            BoardCmd::Import { workspace, json } => {
                assert_eq!(workspace, Some(PathBuf::from("/tmp/ws")));
                assert!(json);
            }
            other => panic!("expected Import, got {other:?}"),
        }

        let default_import = BoardTestCli::try_parse_from(["board", "import"]).unwrap();
        match default_import.cmd {
            BoardCmd::Import { workspace, json } => {
                assert_eq!(workspace, None);
                assert!(!json);
            }
            other => panic!("expected Import, got {other:?}"),
        }
    }
}
