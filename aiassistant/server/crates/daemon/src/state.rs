//! Shared server state, Auto-Kanban orchestration, memory helpers, and `<state_anchor>` builder.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use aa_agent::{
    EmbeddingProvider, SidecarLlm, SidecarWorker, SidecarWorkerHandle, build_cached_embedder,
    build_sidecar_llm, harness_assignee_label,
};
use aa_auth::{AuthenticatedIdentity, Authenticator};
use aa_db::sqlite_vec::{
    decode_string_array, encode_embedding_blob, parse_sqlite_ts, parse_sqlite_uuid,
    sqlite_now_rfc3339,
};
use aa_db::{
    BoardRecord, CreateBoardInput, CreateFactInput, CreateTaskInput, CreateTeamLessonInput,
    DatabaseConnection, DocWatchRecord, HybridRecallQuery, HybridRecallResult, MemoryKind,
    RecalledMemory, ScopedDb, TaskFilter, TaskRecord, UpdateTaskInput, UpsertPreferenceInput,
};
use aa_guardrails::{EvaluateDocumentOutcome, RuleMatcher};
use aa_protocol::config::{AssistantConfig, ModesConfig};
use aa_protocol::enums::{
    DomainCode, HarnessKind, LessonKindCode, PriorityCode, RecordStatus, ScopeCode, TaskStatusCode,
};
use aa_protocol::flags::FlagClient;
use aa_protocol::proto::{self, TextPosition, assistant_event};
use aa_protocol::sanitize::PiiSanitizer;
use globset::Glob;
use pgvector::Vector;
use sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, QueryResult, Statement};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use tokio::task::JoinHandle;
use tonic::metadata::MetadataMap;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::dto::{
    GraphEdgeDto, MemoryDto, domain_slug, format_rfc3339, lesson_kind_slug, scope_slug,
};
use crate::error::DaemonError;
use crate::events::{EventOrigin, LiveEventBus};
use crate::git::discover_git_info;
use crate::panes::{PaneTracker, StopNagTracker, SubagentTracker};

const EXPECTED_EMBEDDING_DIMS: usize = 768;
const WORKER_QUEUE_CAPACITY: usize = 256;
const MAX_TRACKED_SESSIONS: usize = 512;
const DEFAULT_PEER_STALE_SECS: u64 = 900;

/// Result returned by [`AppState::import_memory_entries`].
#[derive(Debug, Clone)]
pub struct ImportExecutionOutcome {
    /// Number of items inspected.
    pub examined_count: u32,
    /// Number of newly persisted records.
    pub imported_count: u32,
    /// Number skipped due to identical `content_hash`.
    pub skipped_duplicate_count: u32,
    /// Number rejected due to invalid inputs or embedding dimensions.
    pub rejected_count: u32,
    /// Diagnostic messages for rejected entries.
    pub errors: Vec<String>,
    /// Newly imported memory records mapped to protobuf.
    pub imported_memories: Vec<proto::MemoryRecord>,
}

/// Input parameters passed to [`AppState::evaluate_document`] for rule evaluation
/// and optional session diagnostic tracking.
#[derive(Debug, Clone, Copy)]
pub struct EvaluateDocParams<'a> {
    /// Authenticated tenant identifier scoping session diagnostics.
    pub tenant_id: &'a str,
    /// Harness session identifier for storing diagnostics.
    pub session_id: &'a str,
    /// Workspace file path of the evaluated document.
    pub file_path: &'a str,
    /// Full UTF-8 source text of the document.
    pub content: &'a str,
    /// Optional 1-based cursor position for hover and code actions.
    pub cursor: Option<TextPosition>,
    /// Whether hover markdown entries should be computed.
    pub include_hover: bool,
    /// Whether quick-fix code actions should be computed.
    pub include_code_actions: bool,
    /// Whether tracked documentation watch entries should be checked.
    pub check_doc_watches: bool,
}

/// Shared daemon state cloned across Axum HTTP handlers, Tonic RPC services, and background tasks.
pub struct AppState {
    config: RwLock<AssistantConfig>,
    db_pool: DatabaseConnection,
    authenticator: Arc<Authenticator>,
    flag_client: Arc<FlagClient>,
    rule_matcher: Arc<RuleMatcher>,
    embedder: Arc<dyn EmbeddingProvider>,
    sidecar_llm: Option<Arc<dyn SidecarLlm>>,
    worker: SidecarWorkerHandle,
    worker_forwarder: Mutex<Option<JoinHandle<()>>>,
    worker_join: Mutex<Option<JoinHandle<()>>>,
    pane_tracker: Arc<PaneTracker>,
    stop_nag_tracker: Arc<StopNagTracker>,
    subagent_tracker: Arc<SubagentTracker>,
    event_bus: Arc<LiveEventBus>,
    session_diagnostics: Mutex<HashMap<(String, String), Vec<String>>>,
    session_recalled: Mutex<HashSet<(String, String, Uuid)>>,
    auto_session_tasks: Mutex<HashMap<(String, String), Uuid>>,
    seeded_todo_boards: Mutex<HashSet<(String, Uuid)>>,
    code_graph_hashes: Mutex<HashMap<(String, String), HashMap<PathBuf, String>>>,
    recent_done_expiries: Mutex<HashMap<Uuid, (String, OffsetDateTime)>>,
    age_off_join: Mutex<Option<JoinHandle<()>>>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    started_at: Instant,
}

impl AppState {
    /// Constructs initialized daemon state from config, DB pool, authenticator, and flags.
    pub async fn from_parts(
        config: AssistantConfig,
        db_pool: DatabaseConnection,
        authenticator: Arc<Authenticator>,
        flag_client: Arc<FlagClient>,
        embedder_override: Option<Arc<dyn EmbeddingProvider>>,
        llm_override: Option<Arc<dyn SidecarLlm>>,
    ) -> Result<Arc<Self>, DaemonError> {
        let embedder: Arc<dyn EmbeddingProvider> = match embedder_override {
            Some(custom) => custom,
            None => build_cached_embedder(&config.llm)?,
        };

        let sidecar_llm: Option<Arc<dyn SidecarLlm>> = match llm_override {
            Some(custom) => Some(custom),
            None if config.llm.enabled => Some(build_sidecar_llm(&config.llm)?),
            None => None,
        };

        let (worker_handle, worker_join) = SidecarWorker::spawn(
            db_pool.clone(),
            config.llm.clone(),
            Arc::clone(&flag_client),
            Some(Arc::clone(&embedder)),
            sidecar_llm.clone(),
            WORKER_QUEUE_CAPACITY,
        );

        let event_bus = Arc::new(LiveEventBus::new());
        let mut worker_rx = worker_handle.subscribe_events();
        let bus_clone = Arc::clone(&event_bus);
        let worker_forwarder = tokio::spawn(async move {
            loop {
                match worker_rx.recv().await {
                    Ok(ev) => match ev {
                        aa_agent::WorkerEvent::MemoryMutated {
                            tenant_public_id,
                            memory_public_id,
                            memory_kind,
                            workspace_root,
                            pane_id,
                        } => {
                            bus_clone.publish_with_proto(
                                tenant_public_id.to_string(),
                                "default",
                                EventOrigin {
                                    workspace_id: workspace_root.clone(),
                                    session_id: String::new(),
                                    pane_id,
                                },
                                "memory.updated",
                                json!({
                                    "id": memory_public_id,
                                    "kind": memory_kind,
                                    "workspace_root": workspace_root,
                                }),
                                None,
                            );
                        }
                        aa_agent::WorkerEvent::TaskMutated {
                            tenant_public_id,
                            task_public_id,
                            workspace_root,
                            pane_id,
                        } => {
                            bus_clone.publish_with_proto(
                                tenant_public_id.to_string(),
                                "default",
                                EventOrigin {
                                    workspace_id: workspace_root.clone(),
                                    session_id: String::new(),
                                    pane_id,
                                },
                                "task.updated",
                                json!({
                                    "id": task_public_id,
                                    "workspace_root": workspace_root,
                                }),
                                None,
                            );
                        }
                        aa_agent::WorkerEvent::PackageCreated {
                            tenant_public_id,
                            package_public_id,
                            workspace_root,
                            pane_id,
                        } => {
                            bus_clone.publish_with_proto(
                                tenant_public_id.to_string(),
                                "default",
                                EventOrigin {
                                    workspace_id: workspace_root.clone(),
                                    session_id: String::new(),
                                    pane_id,
                                },
                                "package.updated",
                                json!({
                                    "id": package_public_id,
                                    "workspace_root": workspace_root,
                                }),
                                None,
                            );
                        }
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        debug!(skipped, "worker event forwarder lagged");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        let pane_tracker = Arc::new(PaneTracker::new(DEFAULT_PEER_STALE_SECS));
        let rule_matcher = Arc::new(RuleMatcher::from_db_records(&[], &[])?);
        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        let state = Arc::new(Self {
            config: RwLock::new(config),
            db_pool,
            authenticator,
            flag_client,
            rule_matcher,
            embedder,
            sidecar_llm,
            worker: worker_handle,
            worker_forwarder: Mutex::new(Some(worker_forwarder)),
            worker_join: Mutex::new(Some(worker_join)),
            pane_tracker,
            stop_nag_tracker: Arc::new(StopNagTracker::new()),
            subagent_tracker: Arc::new(SubagentTracker::new()),
            event_bus,
            session_diagnostics: Mutex::new(HashMap::new()),
            session_recalled: Mutex::new(HashSet::new()),
            auto_session_tasks: Mutex::new(HashMap::new()),
            seeded_todo_boards: Mutex::new(HashSet::new()),
            code_graph_hashes: Mutex::new(HashMap::new()),
            recent_done_expiries: Mutex::new(HashMap::new()),
            age_off_join: Mutex::new(None),
            shutdown_tx,
            started_at: Instant::now(),
        });

        let weak_state = Arc::downgrade(&state);
        let mut age_shutdown = state.subscribe_shutdown();
        let age_off_handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(15));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = age_shutdown.changed() => break,
                    _ = ticker.tick() => {
                        let Some(st) = weak_state.upgrade() else {
                            break;
                        };
                        st.sweep_expired_done_tasks();
                    }
                }
            }
        });
        if let Ok(mut guard) = state.age_off_join.lock() {
            *guard = Some(age_off_handle);
        }

        let local_id = state.authenticator.local_identity();
        if let Ok(scoped_db) = state.scoped_db(&local_id, None).await
            && let Err(err) = state.reload_rule_matcher(&scoped_db).await
        {
            warn!(error = %err, "initial rule matcher load failed; continuing until first request");
        }

        Ok(state)
    }

    /// Returns a cloned snapshot of current configuration synchronously.
    pub fn config_snapshot(&self) -> AssistantConfig {
        self.config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Returns active `ModesConfig` flags (`ea`, `tpm`).
    pub fn modes(&self) -> ModesConfig {
        self.config
            .read()
            .map(|guard| guard.modes.clone())
            .unwrap_or_default()
    }

    /// Updates `ea`, `tpm`, and/or `dev` runtime mode flags and broadcasts `"modes.updated"`.
    pub fn update_modes(
        &self,
        ea: Option<bool>,
        tpm: Option<bool>,
        dev: Option<bool>,
        tenant_id: &str,
    ) -> ModesConfig {
        let updated = if let Ok(mut guard) = self.config.write() {
            if let Some(val) = ea {
                guard.modes.ea = val;
            }
            if let Some(val) = tpm {
                guard.modes.tpm = val;
            }
            if let Some(val) = dev {
                guard.modes.dev = val;
            }
            guard.modes.clone()
        } else {
            ModesConfig::default()
        };

        self.event_bus.publish(
            tenant_id,
            "default",
            "modes.updated",
            json!({
                "ea": updated.ea,
                "tpm": updated.tpm,
                "dev": updated.dev,
                "ea_enabled": updated.ea,
                "tpm_enabled": updated.tpm,
                "dev_enabled": updated.dev,
            }),
        );
        updated
    }

    /// Runs the incremental DEV top-level code-graph scanner on first sight of a
    /// canonical workspace, when a dependency/workspace manifest is edited on
    /// `PostToolUse`, or when a mutating `git`/`gh`/package-manager command runs.
    pub async fn maybe_scan_code_graph_for_hook(
        &self,
        db: &ScopedDb,
        tenant_id: &str,
        workspace_root: &str,
        hook_lower: &str,
        changed_paths: &[String],
        command_line: &str,
    ) {
        if !self.modes().dev || workspace_root.trim().is_empty() {
            return;
        }
        let git = crate::git::discover_git_info(workspace_root).await;
        let canonical = if !git.workspace_root.trim().is_empty() {
            git.workspace_root
        } else {
            workspace_root.trim().to_string()
        };
        let is_post_tool = matches!(hook_lower, "posttooluse" | "post_tool_use");
        let changed_manifests: Vec<PathBuf> = if is_post_tool {
            changed_paths
                .iter()
                .filter(|p| crate::code_graph::is_manifest_path(p))
                .map(|p| {
                    let pb = PathBuf::from(p);
                    if pb.is_absolute() {
                        pb
                    } else {
                        Path::new(&canonical).join(pb)
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let command_triggered =
            is_post_tool && crate::code_graph::is_code_structure_command(command_line);

        let cache_key = (tenant_id.to_string(), canonical.clone());
        let (has_baseline, mut prev_hashes) = self
            .code_graph_hashes
            .lock()
            .map(|guard| {
                guard
                    .get(&cache_key)
                    .map(|m| (true, m.clone()))
                    .unwrap_or_else(|| (false, HashMap::new()))
            })
            .unwrap_or_else(|_| (false, HashMap::new()));

        if has_baseline && changed_manifests.is_empty() && !command_triggered {
            return;
        }

        // If triggered solely by direct manifest file edits (no git/pkg-mgr command),
        // hash & parse ONLY those edited manifest paths for sub-millisecond incremental updates.
        let hinted_paths = if has_baseline && !command_triggered && !changed_manifests.is_empty() {
            Some(changed_manifests.as_slice())
        } else {
            None
        };

        match crate::code_graph::scan_workspace_code_graph_incremental(
            db,
            &canonical,
            &mut prev_hashes,
            hinted_paths,
            false,
        )
        .await
        {
            Ok(report) => {
                if let Ok(mut guard) = self.code_graph_hashes.lock() {
                    guard.insert(cache_key, prev_hashes);
                }
                debug!(
                    workspace = %canonical,
                    manifests_checked = report.manifests_checked,
                    manifests_changed = report.manifests_changed,
                    skipped_unchanged = report.skipped_unchanged,
                    entities_upserted = report.entities_upserted,
                    edges_upserted = report.edges_upserted,
                    command_triggered,
                    "DEV code-graph incremental check completed"
                );
            }
            Err(err) => {
                warn!(error = %err, workspace = %canonical, "DEV code-graph scan failed");
            }
        }
    }

    /// Returns uptime in whole seconds since daemon construction.
    pub fn uptime_seconds(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    /// Returns a reference to the PostgreSQL connection pool.
    pub fn db_pool(&self) -> &DatabaseConnection {
        &self.db_pool
    }

    /// Returns a reference to the authenticator.
    pub fn authenticator(&self) -> &Arc<Authenticator> {
        &self.authenticator
    }

    /// Returns a reference to the feature-flag client.
    pub fn flag_client(&self) -> &Arc<FlagClient> {
        &self.flag_client
    }

    /// Returns a reference to the compiled `RuleMatcher`.
    pub fn rule_matcher(&self) -> &Arc<RuleMatcher> {
        &self.rule_matcher
    }

    /// Returns a reference to the embedding provider (2,048-entry bounded LRU cached).
    pub fn embedder(&self) -> &Arc<dyn EmbeddingProvider> {
        &self.embedder
    }

    /// Returns the optional sidecar LLM client if enabled.
    pub fn sidecar_llm(&self) -> Option<&dyn SidecarLlm> {
        self.sidecar_llm.as_deref()
    }

    /// Returns the bounded background worker handle.
    pub fn worker(&self) -> &SidecarWorkerHandle {
        &self.worker
    }

    /// Returns the live cross-pane activity tracker.
    pub fn pane_tracker(&self) -> &Arc<PaneTracker> {
        &self.pane_tracker
    }

    /// Returns the live subagent breadcrumb & crash-recovery tracker.
    pub fn subagent_tracker(&self) -> &Arc<SubagentTracker> {
        &self.subagent_tracker
    }

    /// Returns the once-per-turn `Stop`-hook nag tracker.
    pub fn stop_nag_tracker(&self) -> &Arc<StopNagTracker> {
        &self.stop_nag_tracker
    }

    /// Returns the live broadcast/replay event bus.
    pub fn event_bus(&self) -> &Arc<LiveEventBus> {
        &self.event_bus
    }

    /// Authenticates an Axum HTTP request header map using the configured `AuthMode`.
    pub async fn authenticate_http_headers(
        &self,
        headers: &axum::http::HeaderMap,
    ) -> Result<AuthenticatedIdentity, DaemonError> {
        let mut metadata = MetadataMap::new();
        for (name, value) in headers {
            let lower = name.as_str().to_ascii_lowercase();
            if (lower == "authorization" || lower == "x-forwarded-client-cert")
                && let Ok(val_str) = value.to_str()
                && let Ok(meta_key) = tonic::metadata::MetadataKey::from_bytes(lower.as_bytes())
                && let Ok(meta_val) = val_str.parse()
            {
                metadata.insert(meta_key, meta_val);
            }
        }
        self.authenticator
            .authenticate_metadata(&metadata)
            .await
            .map_err(DaemonError::from)
    }

    /// Resolves tenant/team database scope context for an authenticated identity.
    pub async fn scoped_db(
        &self,
        identity: &AuthenticatedIdentity,
        requested_tenant: Option<&str>,
    ) -> Result<ScopedDb, DaemonError> {
        let ctx = self
            .authenticator
            .resolve_scope_context(&self.db_pool, identity, requested_tenant)
            .await?;
        Ok(ScopedDb::new(self.db_pool.clone(), ctx))
    }

    /// Reloads active architectural rules and doc watches from DB into `RuleMatcher`.
    pub async fn reload_rule_matcher(&self, db: &ScopedDb) -> Result<u64, DaemonError> {
        let rules = db.list_arch_rules(None, true).await?;
        let watches = db.list_doc_watches(None).await?;
        let proto_rules: Vec<proto::RuleRecord> =
            rules.iter().map(aa_db::ArchRuleRecord::to_proto).collect();
        let proto_watches: Vec<proto::DocWatch> =
            watches.iter().map(DocWatchRecord::to_proto).collect();
        let new_gen = self.rule_matcher.reload(proto_rules, proto_watches).await?;
        Ok(new_gen)
    }

    /// Reads current rule matcher atomic generation counter.
    pub fn rule_matcher_generation(&self) -> u64 {
        self.rule_matcher.generation()
    }

    /// Evaluates a document against active `RuleMatcher` rules and records session
    /// diagnostics for the owning tenant and session.
    pub async fn evaluate_document(
        &self,
        params: EvaluateDocParams<'_>,
    ) -> EvaluateDocumentOutcome {
        let outcome = self
            .rule_matcher
            .evaluate_document_with_options(
                params.file_path,
                params.content,
                params.cursor,
                params.include_hover,
                params.include_code_actions,
                params.check_doc_watches,
            )
            .await;

        if !params.session_id.trim().is_empty() {
            let msgs: Vec<String> = outcome
                .diagnostics
                .iter()
                .map(|d| format!("[{}] {}: {}", d.rule_code, d.file_path, d.message))
                .collect();
            self.set_session_diagnostics(params.tenant_id, params.session_id, msgs);
        }

        outcome
    }

    /// Evaluates `doc_watches` against changed file paths.
    pub async fn check_doc_watches(&self, paths: &[String]) -> Vec<proto::DocWatchHit> {
        self.rule_matcher.check_doc_watches(paths).await
    }

    /// Records non-empty unresolved diagnostic messages for `(tenant_id, session_id)`.
    pub fn set_session_diagnostics(
        &self,
        tenant_id: &str,
        session_id: &str,
        messages: Vec<String>,
    ) {
        if session_id.trim().is_empty() {
            return;
        }
        if let Ok(mut guard) = self.session_diagnostics.lock() {
            let key = (tenant_id.to_string(), session_id.to_string());
            if messages.is_empty() {
                guard.remove(&key);
            } else {
                if guard.len() >= MAX_TRACKED_SESSIONS
                    && let Some(first_key) = guard.keys().next().cloned()
                {
                    guard.remove(&first_key);
                }
                guard.insert(key, messages);
            }
        }
    }

    /// Returns any currently tracked unresolved diagnostics for `(tenant_id, session_id)`.
    pub fn get_session_diagnostics(&self, tenant_id: &str, session_id: &str) -> Vec<String> {
        self.session_diagnostics
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .get(&(tenant_id.to_string(), session_id.to_string()))
                    .cloned()
            })
            .unwrap_or_default()
    }

    /// Runs `ScopedDb::hybrid_recall` and increments `recall_count` and `session_count` on hit rows.
    pub async fn hybrid_recall_and_track(
        &self,
        db: &ScopedDb,
        tenant_id: &str,
        session_id: &str,
        mut query: HybridRecallQuery,
    ) -> Result<HybridRecallResult, DaemonError> {
        if query.query_embedding.is_none() && !query.query_text.trim().is_empty() {
            match self.embedder.embed(query.query_text.trim()).await {
                Ok(vec) if vec.len() == EXPECTED_EMBEDDING_DIMS => {
                    query.query_embedding = Some(vec);
                }
                Ok(_) => {}
                Err(err) => {
                    debug!(error = %err, "query embedding unavailable; falling back to FTS+graph recall");
                }
            }
        }

        let result = db.hybrid_recall(&query).await?;
        if !result.memories.is_empty() {
            self.record_recall_hits(db, tenant_id, session_id, &result.memories)
                .await;
        }
        Ok(result)
    }

    async fn record_recall_hits(
        &self,
        db: &ScopedDb,
        tenant_id: &str,
        session_id: &str,
        hits: &[RecalledMemory],
    ) {
        let eff_session = if session_id.trim().is_empty() {
            "anon"
        } else {
            session_id.trim()
        };

        let mut prefs_first = Vec::new();
        let mut prefs_repeat = Vec::new();
        let mut facts_first = Vec::new();
        let mut facts_repeat = Vec::new();
        let mut lessons_first = Vec::new();
        let mut lessons_repeat = Vec::new();

        if let Ok(mut guard) = self.session_recalled.lock() {
            if guard.len() > 8_192 {
                guard.clear();
            }
            for hit in hits {
                let is_first = guard.insert((
                    tenant_id.to_string(),
                    eff_session.to_string(),
                    hit.public_id,
                ));
                match hit.kind {
                    MemoryKind::Preference => {
                        if is_first {
                            prefs_first.push(hit.public_id);
                        } else {
                            prefs_repeat.push(hit.public_id);
                        }
                    }
                    MemoryKind::Fact => {
                        if is_first {
                            facts_first.push(hit.public_id);
                        } else {
                            facts_repeat.push(hit.public_id);
                        }
                    }
                    MemoryKind::TeamLesson => {
                        if is_first {
                            lessons_first.push(hit.public_id);
                        } else {
                            lessons_repeat.push(hit.public_id);
                        }
                    }
                    MemoryKind::ArchRule => {}
                }
            }
        }

        let tenant_db_id = db.scope().tenant_id;
        let _ = db
            .with_tx(|tx| {
                Box::pin(async move {
                    bump_table_counts(tx, "preferences", tenant_db_id, &prefs_first, true).await?;
                    bump_table_counts(tx, "preferences", tenant_db_id, &prefs_repeat, false)
                        .await?;
                    bump_table_counts(tx, "facts", tenant_db_id, &facts_first, true).await?;
                    bump_table_counts(tx, "facts", tenant_db_id, &facts_repeat, false).await?;
                    bump_table_counts(tx, "team_lessons", tenant_db_id, &lessons_first, true)
                        .await?;
                    bump_table_counts(tx, "team_lessons", tenant_db_id, &lessons_repeat, false)
                        .await?;
                    Ok(())
                })
            })
            .await;
    }

    /// Auto-discovers repo/worktree/branch, ensures a canonical `Board`, auto-imports
    /// workspace `.TODO`/`.PLAN` once per board, manages per-turn Auto-Kanban tasks,
    /// merges `changed_paths`, updates `doc_watches.dirty_touches`, and broadcasts events.
    pub async fn apply_auto_kanban_for_hook(
        &self,
        db: &ScopedDb,
        tenant_id: &str,
        team_id: &str,
        ctx: &proto::RequestContext,
        req: &proto::HandleHookRequest,
    ) -> Result<(Option<BoardRecord>, Option<TaskRecord>, Vec<DocWatchRecord>), DaemonError> {
        let git_info = discover_git_info(&ctx.workspace_root).await;
        let effective_branch = if !req.git_branch.trim().is_empty() {
            Some(req.git_branch.trim().to_string())
        } else {
            git_info.branch.clone()
        };

        let ctx_ws_trimmed = ctx.workspace_root.trim();
        let boards = db.list_boards().await?;
        let existing_board = boards.into_iter().find(|b| {
            (!git_info.workspace_root.is_empty() && b.workspace_path == git_info.workspace_root)
                || (!git_info.worktree_path.is_empty()
                    && b.workspace_path == git_info.worktree_path)
                || (!ctx_ws_trimmed.is_empty() && b.workspace_path == ctx_ws_trimmed)
                || (git_info.repo_slug.is_some() && b.repo == git_info.repo_slug)
        });

        let board = match existing_board {
            Some(found) => found,
            None => {
                let created = db
                    .create_board(CreateBoardInput {
                        name: git_info.board_name.clone(),
                        workspace_path: Some(git_info.workspace_root.clone()),
                        repo: git_info.repo_slug.clone(),
                        gh_org: git_info.gh_org.clone(),
                        ..Default::default()
                    })
                    .await?;
                self.event_bus.publish(
                    tenant_id,
                    team_id,
                    "board.created",
                    json!({ "id": created.public_id, "name": created.name }),
                );
                created
            }
        };

        let should_seed = self
            .seeded_todo_boards
            .lock()
            .map(|mut guard| guard.insert((tenant_id.to_string(), board.public_id)))
            .unwrap_or(false);
        if should_seed {
            let mut roots: Vec<&Path> = Vec::new();
            if !git_info.workspace_root.is_empty() {
                roots.push(Path::new(&git_info.workspace_root));
            }
            if !git_info.worktree_path.is_empty()
                && git_info.worktree_path != git_info.workspace_root
            {
                roots.push(Path::new(&git_info.worktree_path));
            }
            match crate::todo_plan::import_workspace_todo_plan(db, &board, &roots).await {
                Ok(report) => {
                    if report.created_count > 0 || report.updated_count > 0 || report.plan_upserted
                    {
                        self.event_bus.publish(
                            tenant_id,
                            team_id,
                            "board.imported",
                            json!({
                                "board_id": report.board_id,
                                "sources_found": report.sources_found,
                                "plan_upserted": report.plan_upserted,
                                "created_count": report.created_count,
                                "updated_count": report.updated_count,
                                "skipped_duplicates": report.skipped_duplicates,
                                "skipped_completed": report.skipped_completed,
                            }),
                        );
                    }
                }
                Err(err) => {
                    warn!(
                        error = %err,
                        board_id = %board.public_id,
                        "auto-import of workspace .TODO/.PLAN failed"
                    );
                }
            }
        }

        let hook_lower = req.hook_event.trim().to_ascii_lowercase();
        let clean_prompt = clean_prompt_for_title(&req.prompt_text);
        let is_subagent = req
            .metadata
            .iter()
            .any(|kv| kv.key == "parent_session_id" && !kv.value.trim().is_empty());
        let invocation_num = req
            .metadata
            .iter()
            .find(|kv| kv.key == "invocation_num")
            .and_then(|kv| kv.value.trim().parse::<u64>().ok());

        let mut all_changed: Vec<String> = Vec::new();
        for p in &req.changed_paths {
            let trimmed = p.trim();
            if !trimmed.is_empty() && !all_changed.iter().any(|existing| existing == trimmed) {
                all_changed.push(trimmed.to_string());
            }
        }
        if (hook_lower == "posttooluse" || hook_lower == "post_tool_use")
            && !req.active_file_path.trim().is_empty()
        {
            let trimmed = req.active_file_path.trim();
            if !all_changed.iter().any(|p| p == trimmed) {
                all_changed.push(trimmed.to_string());
            }
        }

        let mut active_task: Option<TaskRecord> = None;
        if self.config_snapshot().hooks.auto_kanban {
            let harness =
                HarnessKind::try_from(ctx.harness_kind).unwrap_or(HarnessKind::GenericMcp);
            let assignee = harness_assignee_label(harness);

            let existing_tasks = db
                .list_tasks(TaskFilter {
                    board_public_id: Some(board.public_id),
                    status_code: Some(TaskStatusCode::InProgress),
                    ..Default::default()
                })
                .await?;

            let session_key = (!ctx.session_id.trim().is_empty())
                .then(|| (tenant_id.to_string(), ctx.session_id.clone()));
            let cached_session_task_id = session_key.as_ref().and_then(|key| {
                self.auto_session_tasks
                    .lock()
                    .ok()
                    .and_then(|guard| guard.get(key).copied())
            });
            let session_task = cached_session_task_id
                .and_then(|tid| existing_tasks.iter().find(|t| t.public_id == tid).cloned());

            let branch_assignee_task = if is_subagent {
                None
            } else {
                existing_tasks
                    .iter()
                    .find(|t| {
                        !is_plan_task(t)
                            && effective_branch.is_some()
                            && t.branch == effective_branch
                            && t.assigned_to == assignee
                    })
                    .cloned()
            };

            let worktree_label = if git_info.worktree_path.is_empty() {
                git_info.workspace_root.as_str()
            } else {
                git_info.worktree_path.as_str()
            };

            let is_prompt_turn_start =
                matches!(
                    hook_lower.as_str(),
                    "userpromptsubmit" | "user_prompt_submit"
                ) || (matches!(hook_lower.as_str(), "preinvocation" | "pre_invocation")
                    && invocation_num.is_none_or(|n| n == 0)
                    && !clean_prompt.is_empty());

            if is_prompt_turn_start {
                if let Some(mut task) = session_task {
                    if !clean_prompt.is_empty()
                        && is_generic_auto_title(
                            &task.title,
                            &git_info.board_name,
                            effective_branch.as_deref(),
                        )
                    {
                        let next_title = derive_auto_task_title(
                            &git_info.board_name,
                            effective_branch.as_deref(),
                            &clean_prompt,
                            &all_changed,
                        );
                        if next_title != task.title {
                            task = db
                                .update_task(
                                    task.public_id,
                                    UpdateTaskInput {
                                        title: Some(next_title),
                                        ..Default::default()
                                    },
                                )
                                .await?;
                            self.publish_task_updated(
                                tenant_id,
                                team_id,
                                &git_info.workspace_root,
                                ctx,
                                &task,
                                json!({ "id": task.public_id, "title": task.title }),
                            );
                        }
                    }
                    active_task = Some(task);
                } else {
                    let title = derive_auto_task_title(
                        &git_info.board_name,
                        effective_branch.as_deref(),
                        &clean_prompt,
                        &all_changed,
                    );
                    active_task = Some(
                        self.create_and_track_auto_task(
                            db,
                            tenant_id,
                            team_id,
                            ctx,
                            board.public_id,
                            &git_info.workspace_root,
                            worktree_label,
                            title,
                            assignee,
                            effective_branch.clone(),
                            &all_changed,
                        )
                        .await?,
                    );
                }
            } else if (hook_lower == "posttooluse" || hook_lower == "post_tool_use")
                && !all_changed.is_empty()
            {
                let fallback_match = if is_subagent {
                    session_task
                } else {
                    session_task.or(branch_assignee_task).or_else(|| {
                        existing_tasks
                            .iter()
                            .find(|t| {
                                !is_plan_task(t)
                                    && effective_branch.is_some()
                                    && t.branch == effective_branch
                            })
                            .or_else(|| {
                                existing_tasks
                                    .iter()
                                    .find(|t| !is_plan_task(t) && t.assigned_to == assignee)
                            })
                            .cloned()
                    })
                };

                if let Some(task) = fallback_match {
                    if let Some(key) = session_key
                        && let Ok(mut guard) = self.auto_session_tasks.lock()
                    {
                        guard.entry(key).or_insert(task.public_id);
                    }
                    active_task = Some(task);
                } else {
                    let title = derive_auto_task_title(
                        &git_info.board_name,
                        effective_branch.as_deref(),
                        &clean_prompt,
                        &all_changed,
                    );
                    active_task = Some(
                        self.create_and_track_auto_task(
                            db,
                            tenant_id,
                            team_id,
                            ctx,
                            board.public_id,
                            &git_info.workspace_root,
                            worktree_label,
                            title,
                            assignee,
                            effective_branch.clone(),
                            &all_changed,
                        )
                        .await?,
                    );
                }
            } else {
                // `SessionStart` / empty `PreInvocation` / `PreToolUse` / `Stop` never create new tasks;
                // they only attach to an already-active task for this session or (branch, assignee).
                active_task = session_task.or(branch_assignee_task);
            }

            if let Some(ref task) = active_task
                && !all_changed.is_empty()
            {
                let mut merged = task.touched_paths.clone();
                let mut changed = false;
                for path in &all_changed {
                    let trimmed = path.trim();
                    if !trimmed.is_empty() && !merged.iter().any(|p| p == trimmed) {
                        merged.push(trimmed.to_string());
                        changed = true;
                    }
                }
                let branch_update = if task.branch.is_none() {
                    effective_branch.clone()
                } else {
                    None
                };
                let title_update = if clean_prompt.is_empty()
                    && (hook_lower == "posttooluse" || hook_lower == "post_tool_use")
                    && is_branch_or_workspace_generic(
                        &task.title,
                        &git_info.board_name,
                        effective_branch.as_deref(),
                    ) {
                    first_filename_work_title(&all_changed).filter(|next| next != &task.title)
                } else {
                    None
                };

                if changed || branch_update.is_some() || title_update.is_some() {
                    let updated = db
                        .update_task(
                            task.public_id,
                            UpdateTaskInput {
                                title: title_update,
                                branch: branch_update,
                                touched_paths: if changed { Some(merged) } else { None },
                                ..Default::default()
                            },
                        )
                        .await?;
                    self.publish_task_updated(
                        tenant_id,
                        team_id,
                        &git_info.workspace_root,
                        ctx,
                        &updated,
                        json!({
                            "id": updated.public_id,
                            "title": updated.title,
                            "touched_paths": updated.touched_paths,
                        }),
                    );
                    active_task = Some(updated);
                }
            }
        }

        let ws_scope = (!git_info.workspace_root.trim().is_empty())
            .then_some(git_info.workspace_root.as_str());
        let mut dirty_watches = db.list_doc_watches(ws_scope).await?;
        if !all_changed.is_empty() && (hook_lower == "posttooluse" || hook_lower == "post_tool_use")
        {
            let change_hash = compute_content_hash(&all_changed.join(","));
            let mut doc_watch_modified = false;
            for watch in &dirty_watches {
                let doc_edited = all_changed.iter().any(|p| paths_match(&watch.doc_path, p));
                if doc_edited {
                    if let Err(err) = db
                        .mark_doc_watch_verified(watch.public_id, &change_hash, None)
                        .await
                    {
                        warn!(error = %err, watch_id = %watch.public_id, "failed resetting doc watch");
                    } else {
                        doc_watch_modified = true;
                    }
                } else if matches_any_glob(&watch.watched_code_globs, &all_changed) {
                    if let Err(err) = db.touch_doc_watch(watch.public_id, &change_hash).await {
                        warn!(error = %err, watch_id = %watch.public_id, "failed incrementing dirty doc watch");
                    } else {
                        doc_watch_modified = true;
                    }
                }
            }
            if doc_watch_modified {
                dirty_watches = db.list_doc_watches(ws_scope).await?;
                let _ = self.reload_rule_matcher(db).await;
                self.event_bus.publish(
                    tenant_id,
                    team_id,
                    "doc_watch.updated",
                    json!({ "changed_paths": all_changed }),
                );
            }
        }

        Ok((Some(board), active_task, dirty_watches))
    }

    /// Returns the active auto-tracked Kanban task public ID for `(tenant_id, session_id)`, if any.
    pub fn auto_task_id_for_session(&self, tenant_id: &str, session_id: &str) -> Option<Uuid> {
        if session_id.trim().is_empty() {
            return None;
        }
        let key = (tenant_id.to_string(), session_id.to_string());
        self.auto_session_tasks
            .lock()
            .ok()
            .and_then(|guard| guard.get(&key).copied())
    }

    /// Marks the active auto-tracked session task `Done`, tracks its age-off window, and broadcasts `"task.updated"`.
    pub async fn complete_auto_task_for_session(
        &self,
        db: &ScopedDb,
        tenant_id: &str,
        team_id: &str,
        ctx: &proto::RequestContext,
        workspace_hint: Option<&str>,
    ) -> Result<Option<TaskRecord>, DaemonError> {
        self.complete_auto_task_for_session_with_fallback(
            db,
            tenant_id,
            team_id,
            ctx,
            workspace_hint,
            true,
        )
        .await
    }

    /// Marks the active auto-tracked session task `Done`, optionally disabling
    /// board-level `(branch, assignee)` fallback for isolated subagent sessions.
    pub async fn complete_auto_task_for_session_with_fallback(
        &self,
        db: &ScopedDb,
        tenant_id: &str,
        team_id: &str,
        ctx: &proto::RequestContext,
        workspace_hint: Option<&str>,
        allow_board_fallback: bool,
    ) -> Result<Option<TaskRecord>, DaemonError> {
        if !self.config_snapshot().hooks.auto_kanban {
            return Ok(None);
        }

        let cached_id = if !ctx.session_id.trim().is_empty() {
            self.auto_session_tasks.lock().ok().and_then(|mut guard| {
                guard.remove(&(tenant_id.to_string(), ctx.session_id.clone()))
            })
        } else {
            None
        };

        let harness = HarnessKind::try_from(ctx.harness_kind).unwrap_or(HarnessKind::GenericMcp);
        let assignee = harness_assignee_label(harness);
        let ws_hint = workspace_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(ctx.workspace_root.trim());
        let git_info = if !ws_hint.is_empty() {
            Some(discover_git_info(ws_hint).await)
        } else {
            None
        };

        let target_task = if let Some(tid) = cached_id {
            match db.get_task(tid).await {
                Ok(task) if task.status_code == TaskStatusCode::InProgress => Some(task),
                Ok(_) | Err(aa_db::DbError::NotFound(_)) => None,
                Err(err) => return Err(err.into()),
            }
        } else if !allow_board_fallback {
            return Ok(None);
        } else {
            let boards = db.list_boards().await?;
            let matched_board = boards.into_iter().find(|b| {
                if let Some(ref gi) = git_info {
                    (!gi.workspace_root.is_empty() && b.workspace_path == gi.workspace_root)
                        || (!gi.worktree_path.is_empty() && b.workspace_path == gi.worktree_path)
                        || (!ws_hint.is_empty() && b.workspace_path == ws_hint)
                        || (gi.repo_slug.is_some() && b.repo == gi.repo_slug)
                } else {
                    !ws_hint.is_empty() && b.workspace_path == ws_hint
                }
            });
            if let Some(board) = matched_board {
                let tasks = db
                    .list_tasks(TaskFilter {
                        board_public_id: Some(board.public_id),
                        status_code: Some(TaskStatusCode::InProgress),
                        assigned_to: Some(assignee.to_string()),
                        ..Default::default()
                    })
                    .await?;
                tasks.into_iter().rev().find(|t| {
                    t.description.starts_with("Auto-tracked ") && t.assigned_to == assignee
                })
            } else {
                None
            }
        };

        let Some(task) = target_task else {
            return Ok(None);
        };

        let updated = db
            .update_task(
                task.public_id,
                UpdateTaskInput {
                    status_code: Some(TaskStatusCode::Done),
                    ..Default::default()
                },
            )
            .await?;

        self.note_task_status_change(tenant_id, &updated);

        let ws_id = git_info
            .as_ref()
            .map(|g| g.workspace_root.as_str())
            .unwrap_or(ws_hint);
        self.publish_task_updated(
            tenant_id,
            team_id,
            ws_id,
            ctx,
            &updated,
            json!({
                "id": updated.public_id,
                "status": "done",
                "status_code": updated.status_code.as_i16(),
            }),
        );
        Ok(Some(updated))
    }

    /// Records a task entering or leaving `Done`/`Cancelled` for age-off event broadcasting.
    pub fn note_task_status_change(&self, tenant_id: &str, task: &TaskRecord) {
        if let Ok(mut guard) = self.recent_done_expiries.lock() {
            if matches!(
                task.status_code,
                TaskStatusCode::Done | TaskStatusCode::Cancelled
            ) {
                if guard.len() >= 4_096 {
                    guard.clear();
                }
                guard.insert(task.public_id, (tenant_id.to_string(), task.updated_at));
            } else {
                guard.remove(&task.public_id);
            }
        }
    }

    /// Removes a deleted task from the pending age-off broadcast map.
    pub fn clear_done_expiry(&self, task_id: Uuid) {
        if let Ok(mut guard) = self.recent_done_expiries.lock() {
            guard.remove(&task_id);
        }
    }

    fn sweep_expired_done_tasks(&self) {
        let retention_secs = self.config_snapshot().hooks.done_retention_secs;
        if retention_secs == 0 {
            return;
        }
        let now = OffsetDateTime::now_utc();
        let retention_i64 = i64::try_from(retention_secs).unwrap_or(i64::MAX);
        let mut expired = Vec::new();
        if let Ok(mut guard) = self.recent_done_expiries.lock() {
            guard.retain(|&task_id, (tenant_id, completed_at)| {
                if (now - *completed_at).whole_seconds() >= retention_i64 {
                    expired.push((task_id, tenant_id.clone()));
                    false
                } else {
                    true
                }
            });
        }
        for (task_id, tenant_id) in expired {
            self.event_bus.publish(
                tenant_id,
                "default",
                "task.aged_off",
                json!({ "id": task_id, "done_retention_secs": retention_secs }),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_and_track_auto_task(
        &self,
        db: &ScopedDb,
        tenant_id: &str,
        team_id: &str,
        ctx: &proto::RequestContext,
        board_public_id: Uuid,
        workspace_root: &str,
        worktree_label: &str,
        title: String,
        assignee: &str,
        branch: Option<String>,
        touched_paths: &[String],
    ) -> Result<TaskRecord, DaemonError> {
        let created = db
            .create_task(CreateTaskInput {
                board_public_id,
                title,
                description: Some(format!("Auto-tracked turn in {worktree_label}")),
                status_code: Some(TaskStatusCode::InProgress),
                priority_code: Some(PriorityCode::Medium),
                domain_code: Some(DomainCode::Tpm),
                assigned_to: Some(assignee.to_string()),
                branch,
                touched_paths: touched_paths.to_vec(),
                ..Default::default()
            })
            .await?;
        if !ctx.session_id.trim().is_empty()
            && let Ok(mut guard) = self.auto_session_tasks.lock()
        {
            if guard.len() >= MAX_TRACKED_SESSIONS {
                guard.clear();
            }
            guard.insert(
                (tenant_id.to_string(), ctx.session_id.clone()),
                created.public_id,
            );
        }
        self.publish_task_updated(
            tenant_id,
            team_id,
            workspace_root,
            ctx,
            &created,
            json!({ "id": created.public_id, "title": created.title }),
        );
        Ok(created)
    }

    fn publish_task_updated(
        &self,
        tenant_id: &str,
        team_id: &str,
        workspace_id: &str,
        ctx: &proto::RequestContext,
        task: &TaskRecord,
        payload: Value,
    ) {
        self.event_bus.publish_with_proto(
            tenant_id,
            team_id,
            EventOrigin {
                workspace_id: workspace_id.to_string(),
                session_id: ctx.session_id.clone(),
                pane_id: ctx.pane_id.clone(),
            },
            "task.updated",
            payload,
            Some(assistant_event::Payload::TaskUpdated(
                task.to_proto(workspace_id),
            )),
        );
    }

    /// Updates a task with explicit SQL `NULL` support when clearing `branch` or resetting `assigned_to`.
    pub async fn update_task_with_clear(
        &self,
        db: &ScopedDb,
        task_public_id: Uuid,
        input: UpdateTaskInput,
        clear_branch: bool,
        clear_assigned_to: bool,
    ) -> Result<TaskRecord, DaemonError> {
        let mut effective_input = input;
        if clear_assigned_to {
            effective_input.assigned_to = Some("unassigned".to_string());
        }
        let mut updated = db.update_task(task_public_id, effective_input).await?;
        if clear_branch {
            let tenant_db_id = db.scope().tenant_id;
            db.with_tx(|tx| {
                Box::pin(async move {
                    let backend = tx.get_database_backend();
                    if backend == DbBackend::Sqlite {
                        tx.execute_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            "UPDATE tasks SET branch = NULL, updated_at = $1
                             WHERE tenant_id = $2 AND public_id = $3",
                            [
                                sqlite_now_rfc3339().into(),
                                tenant_db_id.into(),
                                task_public_id.to_string().into(),
                            ],
                        ))
                        .await
                    } else {
                        tx.execute_raw(Statement::from_sql_and_values(
                            DbBackend::Postgres,
                            "UPDATE tasks SET branch = NULL, updated_at = NOW()
                             WHERE tenant_id = $1 AND public_id = $2",
                            [tenant_db_id.into(), task_public_id.into()],
                        ))
                        .await
                    }
                    .map_err(aa_db::DbError::from_db_err)?;
                    Ok(())
                })
            })
            .await?;
            updated.branch = None;
        }
        Ok(updated)
    }

    /// Builds a compact XML `<state_anchor>` for `PreCompact` from repo-scoped tasks, handoffs, and diagnostics.
    pub async fn build_state_anchor(
        &self,
        db: &ScopedDb,
        tenant_id: &str,
        session_id: &str,
        workspace_root: &str,
        dirty_watches: &[DocWatchRecord],
    ) -> Result<String, DaemonError> {
        let ws_opt = (!workspace_root.trim().is_empty()).then_some(workspace_root.trim());
        let board_public_id = if let Some(ws) = ws_opt {
            db.list_boards()
                .await?
                .into_iter()
                .find(|b| b.workspace_path == ws)
                .map(|b| b.public_id)
        } else {
            None
        };
        let tasks = if board_public_id.is_some() || ws_opt.is_none() {
            db.list_tasks(TaskFilter {
                board_public_id,
                status_code: Some(TaskStatusCode::InProgress),
                ..Default::default()
            })
            .await?
        } else {
            Vec::new()
        };
        let handoffs = db
            .list_handoffs_scoped(ws_opt, Some(session_id), None, false)
            .await?;
        let open_diags = self.get_session_diagnostics(tenant_id, session_id);

        let mut lines = Vec::new();
        lines.push("<state_anchor>".to_string());
        if !workspace_root.trim().is_empty() {
            lines.push(format!(
                "  <workspace>{}</workspace>",
                workspace_root.trim()
            ));
        }
        if let Some(task) = tasks.first() {
            lines.push(format!(
                "  <active_task id=\"{}\" branch=\"{}\">{}</active_task>",
                task.public_id,
                task.branch.as_deref().unwrap_or(""),
                task.title
            ));
            if !task.touched_paths.is_empty() {
                let sample: Vec<&str> = task
                    .touched_paths
                    .iter()
                    .map(String::as_str)
                    .take(12)
                    .collect();
                lines.push(format!(
                    "  <touched_files>{}</touched_files>",
                    sample.join(", ")
                ));
            }
        }
        if !handoffs.is_empty() {
            let summaries: Vec<String> = handoffs
                .iter()
                .take(5)
                .map(|h| format!("{} ({})", h.title, h.public_id))
                .collect();
            lines.push(format!(
                "  <pending_handoffs>{}</pending_handoffs>",
                summaries.join("; ")
            ));
        }
        let stale_docs: Vec<String> = dirty_watches
            .iter()
            .filter(|w| w.dirty_touches > 0)
            .map(|w| format!("{} (dirty={})", w.doc_path, w.dirty_touches))
            .collect();
        if !stale_docs.is_empty() || !open_diags.is_empty() {
            let mut all_issues = stale_docs;
            all_issues.extend(open_diags.into_iter().take(6));
            lines.push(format!(
                "  <open_diagnostics>{}</open_diagnostics>",
                all_issues.join("; ")
            ));
        }
        lines.push("</state_anchor>".to_string());
        Ok(lines.join("\n"))
    }

    /// Lists active non-query memory records across `preferences`, `facts`, and `team_lessons`,
    /// enforcing strict cross-repo isolation when `workspace_path` is `Some` (only `User+Ea` crosses).
    pub async fn list_memories_raw_scoped(
        &self,
        db: &ScopedDb,
        workspace_path: Option<&str>,
        kind_filter: Option<&str>,
        scope_filter: Option<ScopeCode>,
        limit: i64,
    ) -> Result<Vec<MemoryDto>, DaemonError> {
        let backend = db.pool().get_database_backend();
        let tenant_db_id = db.scope().tenant_id;
        let kind = kind_filter.map(|s| s.trim().to_ascii_lowercase());
        let scope_val = scope_filter.map(ScopeCode::as_i16);
        let cap = limit.clamp(1, 200);
        let ws_opt = workspace_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let user_scope = ScopeCode::User.as_i16();
        let ea_domain = DomainCode::Ea.as_i16();

        if backend == DbBackend::Sqlite {
            let rows = db
                .with_tx(|tx| {
                    Box::pin(async move {
                        let mut out = Vec::new();
                        let include_prefs = matches!(
                            kind.as_deref(),
                            None | Some("" | "all" | "preference" | "preferences")
                        );
                        let include_facts =
                            matches!(kind.as_deref(), None | Some("" | "all" | "fact" | "facts"));
                        let include_lessons = matches!(
                            kind.as_deref(),
                            None
                                | Some(
                                    "" | "all"
                                        | "lesson"
                                        | "lessons"
                                        | "team_lesson"
                                        | "team_lessons"
                                )
                        );
                        if include_prefs {
                            let res = tx
                                .query_all_raw(Statement::from_sql_and_values(
                                    DbBackend::Sqlite,
                                    "SELECT public_id, scope_code, domain_code, title, content,
                                            '[]' AS tags, '[]' AS file_refs, recall_count,
                                            created_at, updated_at
                                     FROM preferences
                                     WHERE tenant_id = $1 AND status_code = $2
                                       AND ($3 IS NULL OR scope_code = $3)
                                       AND ($4 IS NULL OR workspace_path = $4 OR (scope_code = $5 AND domain_code = $6))
                                     ORDER BY updated_at DESC
                                     LIMIT $7",
                                    [
                                        tenant_db_id.into(),
                                        RecordStatus::Active.as_i16().into(),
                                        scope_val.into(),
                                        ws_opt.clone().into(),
                                        user_scope.into(),
                                        ea_domain.into(),
                                        cap.into(),
                                    ],
                                ))
                                .await
                                .map_err(aa_db::DbError::from_db_err)?;
                            for row in res {
                                out.push(sqlite_row_to_memory_dto(&row, "preference")?);
                            }
                        }
                        if include_facts {
                            let res = tx
                                .query_all_raw(Statement::from_sql_and_values(
                                    DbBackend::Sqlite,
                                    "SELECT public_id, scope_code, domain_code, title, content,
                                            tags, file_refs, recall_count, created_at, updated_at
                                     FROM facts
                                     WHERE tenant_id = $1 AND status_code = $2
                                       AND ($3 IS NULL OR scope_code = $3)
                                       AND ($4 IS NULL OR workspace_path = $4 OR (scope_code = $5 AND domain_code = $6))
                                     ORDER BY updated_at DESC
                                     LIMIT $7",
                                    [
                                        tenant_db_id.into(),
                                        RecordStatus::Active.as_i16().into(),
                                        scope_val.into(),
                                        ws_opt.clone().into(),
                                        user_scope.into(),
                                        ea_domain.into(),
                                        cap.into(),
                                    ],
                                ))
                                .await
                                .map_err(aa_db::DbError::from_db_err)?;
                            for row in res {
                                out.push(sqlite_row_to_memory_dto(&row, "fact")?);
                            }
                        }
                        if include_lessons {
                            let res = tx
                                .query_all_raw(Statement::from_sql_and_values(
                                    DbBackend::Sqlite,
                                    "SELECT public_id, scope_code, domain_code, lesson_kind,
                                            title, content, tags, file_refs, recall_count,
                                            created_at, updated_at
                                     FROM team_lessons
                                     WHERE tenant_id = $1 AND status_code = $2
                                       AND ($3 IS NULL OR scope_code = $3)
                                       AND ($4 IS NULL OR workspace_path = $4)
                                     ORDER BY updated_at DESC
                                     LIMIT $5",
                                    [
                                        tenant_db_id.into(),
                                        RecordStatus::Active.as_i16().into(),
                                        scope_val.into(),
                                        ws_opt.into(),
                                        cap.into(),
                                    ],
                                ))
                                .await
                                .map_err(aa_db::DbError::from_db_err)?;
                            for row in res {
                                let kind_code: i16 = row.try_get("", "lesson_kind")?;
                                let parsed_kind = LessonKindCode::try_from(kind_code)
                                    .unwrap_or(LessonKindCode::Convention);
                                let tags_s: String = row.try_get("", "tags")?;
                                let tags: Vec<String> = serde_json::from_str(&tags_s).unwrap_or_default();
                                let label = lesson_kind_slug(parsed_kind, &tags);
                                out.push(sqlite_row_to_memory_dto(&row, label)?);
                            }
                        }
                        Ok(out)
                    })
                })
                .await?;
            return Ok(rows);
        }

        let rows = db
            .with_tx(|tx| {
                Box::pin(async move {
                    let backend = tx.get_database_backend();
                    let is_sqlite = backend == DbBackend::Sqlite;
                    let scope_clause = if is_sqlite {
                        "($3 IS NULL OR scope_code = $3)"
                    } else {
                        "($3::smallint IS NULL OR scope_code = $3)"
                    };
                    let ws_pref_fact_clause = if is_sqlite {
                        "($4 IS NULL OR workspace_path = $4 OR (scope_code = $5 AND domain_code = $6))"
                    } else {
                        "($4::text IS NULL OR workspace_path = $4 OR (scope_code = $5 AND domain_code = $6))"
                    };
                    let ws_lesson_clause = if is_sqlite {
                        "($4 IS NULL OR workspace_path = $4)"
                    } else {
                        "($4::text IS NULL OR workspace_path = $4)"
                    };
                    let pref_empty_cols = if is_sqlite {
                        "'[]' AS tags, '[]' AS file_refs"
                    } else {
                        "ARRAY[]::text[] AS tags, ARRAY[]::text[] AS file_refs"
                    };

                    let mut out = Vec::new();
                    let include_prefs = matches!(
                        kind.as_deref(),
                        None | Some("" | "all" | "preference" | "preferences")
                    );
                    let include_facts =
                        matches!(kind.as_deref(), None | Some("" | "all" | "fact" | "facts"));
                    let include_lessons = matches!(
                        kind.as_deref(),
                        None
                            | Some(
                                "" | "all" | "lesson" | "lessons" | "team_lesson" | "team_lessons"
                            )
                    );

                    if include_prefs {
                        let sql = format!(
                            "SELECT public_id, scope_code, domain_code, title, content, {pref_empty_cols}, recall_count, created_at, updated_at
                             FROM preferences
                             WHERE tenant_id = $1 AND status_code = $2
                               AND {scope_clause}
                               AND {ws_pref_fact_clause}
                             ORDER BY updated_at DESC
                             LIMIT $7"
                        );
                        let res = tx
                            .query_all_raw(Statement::from_sql_and_values(
                                backend,
                                sql,
                                [
                                    tenant_db_id.into(),
                                    RecordStatus::Active.as_i16().into(),
                                    scope_val.into(),
                                    ws_opt.clone().into(),
                                    user_scope.into(),
                                    ea_domain.into(),
                                    cap.into(),
                                ],
                            ))
                            .await
                            .map_err(aa_db::DbError::from_db_err)?;
                        for row in res {
                            out.push(row_to_memory_dto(&row, "preference", None, backend)?);
                        }
                    }

                    if include_facts {
                        let sql = format!(
                            "SELECT public_id, scope_code, domain_code, title, content, tags, file_refs, recall_count, created_at, updated_at
                             FROM facts
                             WHERE tenant_id = $1 AND status_code = $2
                               AND {scope_clause}
                               AND {ws_pref_fact_clause}
                             ORDER BY updated_at DESC
                             LIMIT $7"
                        );
                        let res = tx
                            .query_all_raw(Statement::from_sql_and_values(
                                backend,
                                sql,
                                [
                                    tenant_db_id.into(),
                                    RecordStatus::Active.as_i16().into(),
                                    scope_val.into(),
                                    ws_opt.clone().into(),
                                    user_scope.into(),
                                    ea_domain.into(),
                                    cap.into(),
                                ],
                            ))
                            .await
                            .map_err(aa_db::DbError::from_db_err)?;
                        for row in res {
                            out.push(row_to_memory_dto(&row, "fact", None, backend)?);
                        }
                    }

                    if include_lessons {
                        let sql = format!(
                            "SELECT public_id, scope_code, domain_code, lesson_kind, title, content, tags, file_refs, recall_count, created_at, updated_at
                             FROM team_lessons
                             WHERE tenant_id = $1 AND status_code = $2
                               AND {scope_clause}
                               AND {ws_lesson_clause}
                             ORDER BY updated_at DESC
                             LIMIT $5"
                        );
                        let res = tx
                            .query_all_raw(Statement::from_sql_and_values(
                                backend,
                                sql,
                                [
                                    tenant_db_id.into(),
                                    RecordStatus::Active.as_i16().into(),
                                    scope_val.into(),
                                    ws_opt.into(),
                                    cap.into(),
                                ],
                            ))
                            .await
                            .map_err(aa_db::DbError::from_db_err)?;
                        for row in res {
                            let kind_code: i16 = row.try_get("", "lesson_kind")?;
                            let parsed_kind = LessonKindCode::try_from(kind_code)
                                .unwrap_or(LessonKindCode::Convention);
                            let tags = parse_db_string_vec(&row, "tags", backend)?;
                            let label = lesson_kind_slug(parsed_kind, &tags);
                            out.push(row_to_memory_dto(&row, label, None, backend)?);
                        }
                    }

                    Ok(out)
                })
            })
            .await?;

        Ok(rows)
    }

    /// Lists raw non-query memory records across `preferences`, `facts`, and `team_lessons`.
    pub async fn list_memories_raw(
        &self,
        db: &ScopedDb,
        kind_filter: Option<&str>,
        scope_filter: Option<ScopeCode>,
        limit: i64,
    ) -> Result<Vec<MemoryDto>, DaemonError> {
        self.list_memories_raw_scoped(db, None, kind_filter, scope_filter, limit)
            .await
    }

    /// Lists knowledge graph relationship edges for the active tenant.
    pub async fn list_graph_edges_raw(
        &self,
        db: &ScopedDb,
        limit: i64,
    ) -> Result<Vec<GraphEdgeDto>, DaemonError> {
        let tenant_db_id = db.scope().tenant_id;
        let cap = limit.clamp(1, 200);
        let edges = db
            .with_tx(|tx| {
                Box::pin(async move {
                    let backend = tx.get_database_backend();
                    let sql = "SELECT r.public_id, e_from.name AS from_name, r.relation, e_to.name AS to_name, r.scope_code, r.weight, r.created_at
                               FROM relationships r
                               JOIN entities e_from ON e_from.id = r.from_entity_id
                               JOIN entities e_to ON e_to.id = r.to_entity_id
                               WHERE r.tenant_id = $1 AND r.status_code = $2
                               ORDER BY r.created_at DESC
                               LIMIT $3";
                    let res = tx
                        .query_all_raw(Statement::from_sql_and_values(
                            backend,
                            sql,
                            [
                                tenant_db_id.into(),
                                RecordStatus::Active.as_i16().into(),
                                cap.into(),
                            ],
                        ))
                        .await
                        .map_err(aa_db::DbError::from_db_err)?;
                    let mut out = Vec::with_capacity(res.len());
                    for row in res {
                        let pid = parse_db_uuid(&row, "public_id", backend)?;
                        let source: String = row.try_get("", "from_name")?;
                        let relation: String = row.try_get("", "relation")?;
                        let target: String = row.try_get("", "to_name")?;
                        let sc: i16 = row.try_get("", "scope_code")?;
                        let weight: f32 = row.try_get("", "weight")?;
                        let created_at = parse_db_ts(&row, "created_at", backend)?;
                        let scope_enum = ScopeCode::try_from(sc).unwrap_or(ScopeCode::Workspace);
                        out.push(GraphEdgeDto {
                            id: pid.to_string(),
                            source,
                            relation,
                            target,
                            scope: scope_slug(scope_enum).to_string(),
                            scope_code: sc,
                            confidence: weight,
                            created_at: format_rfc3339(created_at),
                        });
                    }
                    Ok(out)
                })
            })
            .await?;
        Ok(edges)
    }

    /// Claims or acknowledges a context handoff while enforcing tenant RLS.
    pub async fn ack_or_claim_handoff(
        &self,
        db: &ScopedDb,
        tenant_id: &str,
        team_id: &str,
        handoff_public_id: Uuid,
        action: &str,
        claimed_by: Option<String>,
    ) -> Result<aa_db::HandoffRecord, DaemonError> {
        let normalized = action.trim().to_ascii_lowercase();
        let updated = match normalized.as_str() {
            "claim" => {
                let claimer = claimed_by
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "webui".to_string());
                let tenant_db_id = db.scope().tenant_id;
                db.with_tx(|tx| {
                    Box::pin(async move {
                        let backend = tx.get_database_backend();
                        let pid_val: sea_orm::Value = if backend == DbBackend::Sqlite {
                            handoff_public_id.to_string().into()
                        } else {
                            handoff_public_id.into()
                        };
                        let res = tx
                            .execute_raw(Statement::from_sql_and_values(
                                backend,
                                "UPDATE handoffs
                                 SET status_code = $1,
                                     to_pane_id = $2
                                 WHERE tenant_id = $3 AND public_id = $4",
                                [
                                    RecordStatus::Draft.as_i16().into(),
                                    claimer.into(),
                                    tenant_db_id.into(),
                                    pid_val,
                                ],
                            ))
                            .await
                            .map_err(aa_db::DbError::from_db_err)?;
                        if res.rows_affected() == 0 {
                            return Err(aa_db::DbError::NotFound(format!(
                                "handoff {handoff_public_id}"
                            )));
                        }
                        Ok(())
                    })
                })
                .await?;

                db.list_handoffs(None, false)
                    .await?
                    .into_iter()
                    .find(|h| h.public_id == handoff_public_id)
                    .ok_or_else(|| {
                        DaemonError::NotFound(format!("handoff {handoff_public_id} not found"))
                    })?
            }
            "ack" | "acknowledge" | "" => {
                db.update_handoff_status(handoff_public_id, RecordStatus::Archived)
                    .await?
            }
            other => {
                return Err(DaemonError::InvalidInput(format!(
                    "unsupported handoff action `{other}` (expected `claim` or `ack`)"
                )));
            }
        };

        let proto_handoff = updated.to_proto();
        self.event_bus.publish_with_proto(
            tenant_id,
            team_id,
            EventOrigin {
                workspace_id: updated.workspace_path.clone(),
                session_id: updated.from_session_id.clone(),
                pane_id: updated.from_pane_id.clone(),
            },
            "handoff.updated",
            json!({ "id": updated.public_id, "status_code": updated.status_code.as_i16() }),
            Some(assistant_event::Payload::HandoffCreated(proto_handoff)),
        );
        Ok(updated)
    }

    /// Executes bulk memory import reusing 768-dim provided embeddings or falling back to `CachedEmbedder`.
    pub async fn import_memory_entries(
        &self,
        db: &ScopedDb,
        tenant_id: &str,
        team_id: &str,
        dry_run: bool,
        deduplicate: bool,
        items: &[proto::MemoryImportItem],
    ) -> Result<ImportExecutionOutcome, DaemonError> {
        let mut outcome = ImportExecutionOutcome {
            examined_count: u32::try_from(items.len()).unwrap_or(u32::MAX),
            imported_count: 0,
            skipped_duplicate_count: 0,
            rejected_count: 0,
            errors: Vec::new(),
            imported_memories: Vec::new(),
        };

        for (idx, item) in items.iter().enumerate() {
            if item.title.trim().is_empty() && item.content.trim().is_empty() {
                outcome.rejected_count = outcome.rejected_count.saturating_add(1);
                outcome.errors.push(format!(
                    "item {idx}: title and content cannot both be empty"
                ));
                continue;
            }

            let parsed_meta: Option<Value> = if !item.metadata_json.trim().is_empty() {
                match serde_json::from_str(&item.metadata_json) {
                    Ok(v) => Some(v),
                    Err(err) => {
                        outcome.rejected_count = outcome.rejected_count.saturating_add(1);
                        outcome
                            .errors
                            .push(format!("item {idx}: invalid metadata_json: {err}"));
                        continue;
                    }
                }
            } else {
                None
            };

            let title = if item.title.trim().is_empty() {
                summarize_title(&item.content, 72)
            } else {
                item.title.trim().to_string()
            };
            let content = if item.content.trim().is_empty() {
                title.clone()
            } else {
                item.content.trim().to_string()
            };

            let embedding = if item.embedding.is_empty() {
                self.try_embed_non_fatal(&format!("{title}\n{content}"))
                    .await
            } else if item.embedding.len() == EXPECTED_EMBEDDING_DIMS {
                Some(item.embedding.clone())
            } else {
                outcome.rejected_count = outcome.rejected_count.saturating_add(1);
                outcome.errors.push(format!(
                    "item {idx}: expected 768-dim embedding, got {}",
                    item.embedding.len()
                ));
                continue;
            };

            let scope_code =
                ScopeCode::try_from(item.scope_code as i16).unwrap_or(ScopeCode::Workspace);
            let domain_code =
                DomainCode::try_from(item.domain_code as i16).unwrap_or(DomainCode::General);

            if dry_run {
                let hash = compute_content_hash(&format!("{title}\n{content}"));
                let exists = deduplicate && self.memory_hash_exists(db, &hash).await?;
                if exists {
                    outcome.skipped_duplicate_count =
                        outcome.skipped_duplicate_count.saturating_add(1);
                } else {
                    outcome.imported_count = outcome.imported_count.saturating_add(1);
                }
                continue;
            }

            let item_ws = parsed_meta
                .as_ref()
                .and_then(|m| m.get("workspace_path"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let (dedup, proto_mem, rec_pub_id, rec_title) = if item.lesson_kind > 0 {
                let lkind = LessonKindCode::try_from(item.lesson_kind as i16)
                    .unwrap_or(LessonKindCode::Convention);
                let out = db
                    .create_team_lesson(CreateTeamLessonInput {
                        scope_code: Some(scope_code),
                        domain_code: Some(domain_code),
                        workspace_path: item_ws,
                        lesson_kind: Some(lkind),
                        title,
                        content,
                        tags: item.tags.clone(),
                        file_refs: item.file_refs.clone(),
                        embedding,
                        ..Default::default()
                    })
                    .await?;
                let hit = lesson_record_to_hit(&out.record);
                (
                    out.deduplicated,
                    hit.to_proto(),
                    out.record.public_id,
                    out.record.title,
                )
            } else if domain_code == DomainCode::Ea && scope_code == ScopeCode::User {
                let key = if !item.external_id.trim().is_empty() {
                    item.external_id.trim().to_string()
                } else {
                    title.to_ascii_lowercase()
                };
                let pref = db
                    .upsert_preference(UpsertPreferenceInput {
                        scope_code: Some(scope_code),
                        domain_code: Some(domain_code),
                        key,
                        title,
                        content,
                        embedding,
                        metadata: parsed_meta,
                        ..Default::default()
                    })
                    .await?;
                let hit = pref_record_to_hit(&pref.record);
                (
                    pref.deduplicated,
                    hit.to_proto(),
                    pref.record.public_id,
                    pref.record.title,
                )
            } else {
                let out = db
                    .create_fact(CreateFactInput {
                        scope_code: Some(scope_code),
                        domain_code: Some(domain_code),
                        workspace_path: item_ws,
                        key: (!item.external_id.trim().is_empty())
                            .then(|| item.external_id.trim().to_string()),
                        title,
                        content,
                        tags: item.tags.clone(),
                        file_refs: item.file_refs.clone(),
                        embedding,
                        metadata: parsed_meta,
                        ..Default::default()
                    })
                    .await?;
                let hit = fact_record_to_hit(&out.record);
                (
                    out.deduplicated,
                    hit.to_proto(),
                    out.record.public_id,
                    out.record.title,
                )
            };

            if deduplicate && dedup {
                outcome.skipped_duplicate_count = outcome.skipped_duplicate_count.saturating_add(1);
            } else {
                outcome.imported_count = outcome.imported_count.saturating_add(1);
                self.event_bus.publish_with_proto(
                    tenant_id,
                    team_id,
                    EventOrigin::default(),
                    "memory.updated",
                    json!({ "id": rec_pub_id, "title": rec_title }),
                    Some(assistant_event::Payload::MemoryUpdated(proto_mem.clone())),
                );
                outcome.imported_memories.push(proto_mem);
            }
        }

        Ok(outcome)
    }

    /// Executes legacy `mem0` compatible operations (`add`, `search`, `get_all`, `update`, `delete`).
    pub async fn execute_mem0_compat(
        &self,
        db: &ScopedDb,
        tenant_id: &str,
        team_id: &str,
        req: &proto::Mem0CompatRequest,
    ) -> Result<proto::Mem0CompatResponse, DaemonError> {
        let op = req.operation.trim().to_ascii_lowercase();
        let mut meta_map = serde_json::Map::new();
        for kv in &req.metadata {
            meta_map.insert(kv.key.clone(), Value::String(kv.value.clone()));
        }
        let ctx_ref = req.context.as_ref();
        let raw_ws = ctx_ref
            .map(|c| c.workspace_root.trim())
            .filter(|s| !s.is_empty());
        let canonical_ws = match raw_ws {
            Some(ws) => {
                let gi = discover_git_info(ws).await;
                if !gi.workspace_root.trim().is_empty() {
                    Some(gi.workspace_root)
                } else {
                    Some(ws.to_string())
                }
            }
            None => None,
        };
        let canonical_ws_opt = canonical_ws.as_deref();
        let session_id = ctx_ref
            .map(|c| c.session_id.trim())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let pane_id = ctx_ref
            .map(|c| c.pane_id.trim())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        match op.as_str() {
            "add" => {
                if req.content.trim().is_empty() {
                    return Err(DaemonError::InvalidInput(
                        "mem0 add requires non-empty content".to_string(),
                    ));
                }
                let scope_code =
                    ScopeCode::try_from(req.scope_code as i16).unwrap_or(ScopeCode::User);
                let domain_code =
                    DomainCode::try_from(req.domain_code as i16).unwrap_or(DomainCode::Ea);
                let title = summarize_title(&req.content, 72);
                let embedding = self.try_embed_non_fatal(&req.content).await;
                let out = db
                    .create_fact(CreateFactInput {
                        scope_code: Some(scope_code),
                        domain_code: Some(domain_code),
                        workspace_path: canonical_ws.clone(),
                        title,
                        content: req.content.trim().to_string(),
                        tags: req.tags.clone(),
                        embedding,
                        metadata: Some(Value::Object(meta_map)),
                        ..Default::default()
                    })
                    .await?;
                let hit = fact_record_to_hit(&out.record);
                let proto_rec = hit.to_proto();
                self.event_bus.publish_with_proto(
                    tenant_id,
                    team_id,
                    EventOrigin::default(),
                    "memory.updated",
                    json!({ "id": out.record.public_id, "operation": "add" }),
                    Some(assistant_event::Payload::MemoryUpdated(proto_rec.clone())),
                );
                let msg = json!({
                    "id": out.record.public_id,
                    "memory": out.record.content,
                    "event": if out.deduplicated { "NONE" } else { "ADD" },
                    "metadata": out.record.metadata,
                })
                .to_string();
                Ok(proto::Mem0CompatResponse {
                    ok: true,
                    message: msg,
                    memory: Some(proto_rec),
                    memories: Vec::new(),
                })
            }
            "search" => {
                let limit = if req.limit == 0 {
                    10
                } else {
                    usize::try_from(req.limit).unwrap_or(10)
                };
                let modes = ModesConfig {
                    ea: true,
                    tpm: true,
                    dev: true,
                };
                let recall = self
                    .hybrid_recall_and_track(
                        db,
                        tenant_id,
                        "mem0",
                        HybridRecallQuery {
                            query_text: req.query.clone(),
                            workspace_path: canonical_ws.clone(),
                            session_id,
                            pane_id,
                            modes,
                            scope_filter: (req.scope_code > 0)
                                .then(|| ScopeCode::try_from(req.scope_code as i16).ok())
                                .flatten(),
                            domain_filter: (req.domain_code > 0)
                                .then(|| DomainCode::try_from(req.domain_code as i16).ok())
                                .flatten(),
                            limit,
                            ..Default::default()
                        },
                    )
                    .await?;

                let proto_mems: Vec<proto::MemoryRecord> = recall
                    .memories
                    .iter()
                    .map(RecalledMemory::to_proto)
                    .collect();
                let json_items: Vec<Value> = recall
                    .memories
                    .iter()
                    .map(|m| {
                        json!({
                            "id": m.public_id,
                            "memory": m.content,
                            "title": m.title,
                            "score": m.rrf_score,
                            "tags": m.tags,
                        })
                    })
                    .collect();
                Ok(proto::Mem0CompatResponse {
                    ok: true,
                    message: Value::Array(json_items).to_string(),
                    memory: None,
                    memories: proto_mems,
                })
            }
            "get_all" => {
                let limit = if req.limit == 0 {
                    50
                } else {
                    i64::from(req.limit.min(200))
                };
                let scope = (req.scope_code > 0)
                    .then(|| ScopeCode::try_from(req.scope_code as i16).ok())
                    .flatten();
                let raw = self
                    .list_memories_raw_scoped(db, canonical_ws_opt, None, scope, limit)
                    .await?;
                let mut proto_mems = Vec::with_capacity(raw.len());
                let mut json_items = Vec::with_capacity(raw.len());
                for item in &raw {
                    // `get_all` deliberately omits `score` in JSON output.
                    json_items.push(json!({
                        "id": item.id,
                        "memory": item.content,
                        "title": item.title,
                        "tags": item.tags,
                        "scope": item.scope,
                    }));
                    proto_mems.push(proto::MemoryRecord {
                        id: item.id.to_string(),
                        tenant_id: tenant_id.to_string(),
                        team_id: team_id.to_string(),
                        workspace_id: String::new(),
                        user_id: String::new(),
                        scope_code: i32::from(item.scope_code),
                        domain_code: i32::from(item.domain_code),
                        status_code: RecordStatus::Active.as_i32(),
                        lesson_kind: 0,
                        title: item.title.clone(),
                        content: item.content.clone(),
                        tags: item.tags.clone(),
                        file_refs: item.file_refs.clone(),
                        relevance_score: 0.0,
                        recall_count: item.recall_count.max(0) as u32,
                        created_at_unix_ms: 0,
                        updated_at_unix_ms: 0,
                        sanitized: item.sanitized,
                    });
                }
                Ok(proto::Mem0CompatResponse {
                    ok: true,
                    message: Value::Array(json_items).to_string(),
                    memory: None,
                    memories: proto_mems,
                })
            }
            "update" => {
                let target_id = Uuid::parse_str(req.memory_id.trim()).map_err(|_| {
                    DaemonError::InvalidInput(format!("invalid memory_id `{}`", req.memory_id))
                })?;
                if req.content.trim().is_empty() {
                    return Err(DaemonError::InvalidInput(
                        "mem0 update requires non-empty content".to_string(),
                    ));
                }
                let updated = self
                    .update_memory_content(db, target_id, req.content.trim())
                    .await?;
                self.event_bus.publish_with_proto(
                    tenant_id,
                    team_id,
                    EventOrigin::default(),
                    "memory.updated",
                    json!({ "id": target_id, "operation": "update" }),
                    Some(assistant_event::Payload::MemoryUpdated(updated.clone())),
                );
                let msg = json!({
                    "id": updated.id,
                    "memory": updated.content,
                    "event": "UPDATE",
                })
                .to_string();
                Ok(proto::Mem0CompatResponse {
                    ok: true,
                    message: msg,
                    memory: Some(updated),
                    memories: Vec::new(),
                })
            }
            "delete" => {
                let target_id = Uuid::parse_str(req.memory_id.trim()).map_err(|_| {
                    DaemonError::InvalidInput(format!("invalid memory_id `{}`", req.memory_id))
                })?;
                self.soft_delete_memory(db, target_id).await?;
                self.event_bus.publish(
                    tenant_id,
                    team_id,
                    "memory.deleted",
                    json!({ "id": target_id }),
                );
                Ok(proto::Mem0CompatResponse {
                    ok: true,
                    message: format!("Memory {target_id} deleted."),
                    memory: None,
                    memories: Vec::new(),
                })
            }
            other => Err(DaemonError::InvalidInput(format!(
                "unsupported mem0 operation `{other}`"
            ))),
        }
    }

    async fn update_memory_content(
        &self,
        db: &ScopedDb,
        public_id: Uuid,
        new_content: &str,
    ) -> Result<proto::MemoryRecord, DaemonError> {
        let sanitizer = PiiSanitizer::new();
        let clean = sanitizer.sanitize_text(new_content).into_owned();
        let title = summarize_title(&clean, 72);
        let new_hash = compute_content_hash(&format!("{title}\n{clean}"));
        let raw_vec = self.try_embed_non_fatal(&clean).await;

        let tenant_db_id = db.scope().tenant_id;
        let tenant_pub = db.scope().tenant_public_id;
        let clean_owned = clean.clone();

        let found = db
            .with_tx(|tx| {
                Box::pin(async move {
                    let backend = tx.get_database_backend();
                    let is_sqlite = backend == DbBackend::Sqlite;
                    for table in ["facts", "preferences", "team_lessons"] {
                        let row_opt = if is_sqlite {
                            let extra_cols = if table == "preferences" {
                                "'[]' AS tags, '[]' AS file_refs"
                            } else {
                                "tags, file_refs"
                            };
                            let sql = format!(
                                "UPDATE {table}
                                 SET content = $1,
                                     content_hash = $2,
                                     embedding = COALESCE($3, embedding),
                                     updated_at = $4
                                 WHERE tenant_id = $5 AND public_id = $6 AND status_code = $7
                                 RETURNING public_id, scope_code, domain_code, title, content, {extra_cols}, recall_count, created_at, updated_at"
                            );
                            let emb_blob: Option<Vec<u8>> =
                                raw_vec.as_deref().map(encode_embedding_blob);
                            tx.query_one_raw(Statement::from_sql_and_values(
                                DbBackend::Sqlite,
                                sql,
                                [
                                    clean_owned.clone().into(),
                                    new_hash.clone().into(),
                                    emb_blob.into(),
                                    sqlite_now_rfc3339().into(),
                                    tenant_db_id.into(),
                                    public_id.to_string().into(),
                                    RecordStatus::Active.as_i16().into(),
                                ],
                            ))
                            .await
                            .map_err(aa_db::DbError::from_db_err)?
                        } else {
                            let extra_cols = if table == "preferences" {
                                "ARRAY[]::text[] AS tags, ARRAY[]::text[] AS file_refs"
                            } else {
                                "tags, file_refs"
                            };
                            let sql = format!(
                                "UPDATE {table}
                                 SET content = $1,
                                     content_hash = $2,
                                     embedding = COALESCE($3, embedding),
                                     updated_at = NOW()
                                 WHERE tenant_id = $4 AND public_id = $5 AND status_code = $6
                                 RETURNING public_id, scope_code, domain_code, title, content, {extra_cols}, recall_count, created_at, updated_at"
                            );
                            let emb_vec = raw_vec.clone().map(Vector::from);
                            tx.query_one_raw(Statement::from_sql_and_values(
                                DbBackend::Postgres,
                                sql,
                                [
                                    clean_owned.clone().into(),
                                    new_hash.clone().into(),
                                    emb_vec.into(),
                                    tenant_db_id.into(),
                                    public_id.into(),
                                    RecordStatus::Active.as_i16().into(),
                                ],
                            ))
                            .await
                            .map_err(aa_db::DbError::from_db_err)?
                        };
                        if let Some(row) = row_opt {
                            let sc: i16 = row.try_get("", "scope_code")?;
                            let dc: i16 = row.try_get("", "domain_code")?;
                            let r_title: String = row.try_get("", "title")?;
                            let r_content: String = row.try_get("", "content")?;
                            let tags = parse_db_string_vec(&row, "tags", backend)?;
                            let file_refs = parse_db_string_vec(&row, "file_refs", backend)?;
                            let recall_count: i32 = row.try_get("", "recall_count")?;
                            let created_at = parse_db_ts(&row, "created_at", backend)?;
                            let updated_at = parse_db_ts(&row, "updated_at", backend)?;
                            return Ok(Some(proto::MemoryRecord {
                                id: public_id.to_string(),
                                tenant_id: tenant_pub.to_string(),
                                team_id: String::new(),
                                workspace_id: String::new(),
                                user_id: String::new(),
                                scope_code: i32::from(sc),
                                domain_code: i32::from(dc),
                                status_code: RecordStatus::Active.as_i32(),
                                lesson_kind: 0,
                                title: r_title,
                                content: r_content,
                                tags,
                                file_refs,
                                relevance_score: 1.0,
                                recall_count: recall_count.max(0) as u32,
                                created_at_unix_ms: aa_db::models::unix_ms(created_at),
                                updated_at_unix_ms: aa_db::models::unix_ms(updated_at),
                                sanitized: false,
                            }));
                        }
                    }
                    Ok(None)
                })
            })
            .await?;

        found.ok_or_else(|| DaemonError::NotFound(format!("memory {public_id} not found")))
    }

    async fn soft_delete_memory(&self, db: &ScopedDb, public_id: Uuid) -> Result<(), DaemonError> {
        let tenant_db_id = db.scope().tenant_id;
        let deleted = db
            .with_tx(|tx| {
                Box::pin(async move {
                    let backend = tx.get_database_backend();
                    for table in ["facts", "preferences", "team_lessons"] {
                        let res = if backend == DbBackend::Sqlite {
                            let sql = format!(
                                "UPDATE {table}
                                 SET status_code = $1, updated_at = $2
                                 WHERE tenant_id = $3 AND public_id = $4 AND status_code <> $1"
                            );
                            tx.execute_raw(Statement::from_sql_and_values(
                                DbBackend::Sqlite,
                                sql,
                                [
                                    RecordStatus::Archived.as_i16().into(),
                                    sqlite_now_rfc3339().into(),
                                    tenant_db_id.into(),
                                    public_id.to_string().into(),
                                ],
                            ))
                            .await
                        } else {
                            let sql = format!(
                                "UPDATE {table}
                                 SET status_code = $1, updated_at = NOW()
                                 WHERE tenant_id = $2 AND public_id = $3 AND status_code <> $1"
                            );
                            tx.execute_raw(Statement::from_sql_and_values(
                                DbBackend::Postgres,
                                sql,
                                [
                                    RecordStatus::Archived.as_i16().into(),
                                    tenant_db_id.into(),
                                    public_id.into(),
                                ],
                            ))
                            .await
                        }
                        .map_err(aa_db::DbError::from_db_err)?;
                        if res.rows_affected() > 0 {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                })
            })
            .await?;

        if !deleted {
            return Err(DaemonError::NotFound(format!(
                "memory {public_id} not found"
            )));
        }
        Ok(())
    }

    async fn memory_hash_exists(
        &self,
        db: &ScopedDb,
        content_hash: &str,
    ) -> Result<bool, DaemonError> {
        let tenant_db_id = db.scope().tenant_id;
        let hash = content_hash.to_string();
        let exists = db
            .with_tx(|tx| {
                Box::pin(async move {
                    let backend = tx.get_database_backend();
                    for table in ["facts", "preferences", "team_lessons"] {
                        let sql = format!(
                            "SELECT 1 AS hit FROM {table} WHERE tenant_id = $1 AND content_hash = $2 AND status_code = $3 LIMIT 1"
                        );
                        if tx
                            .query_one_raw(Statement::from_sql_and_values(
                                backend,
                                sql,
                                [
                                    tenant_db_id.into(),
                                    hash.clone().into(),
                                    RecordStatus::Active.as_i16().into(),
                                ],
                            ))
                            .await
                            .map_err(aa_db::DbError::from_db_err)?
                            .is_some()
                        {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                })
            })
            .await?;
        Ok(exists)
    }

    /// Attempts embedding without failing callers if the local/remote embedding server is down.
    pub async fn try_embed_non_fatal(&self, text: &str) -> Option<Vec<f32>> {
        match self.embedder.embed(text).await {
            Ok(vec) if vec.len() == EXPECTED_EMBEDDING_DIMS => Some(vec),
            Ok(vec) => {
                warn!(dims = vec.len(), "ignoring unexpected embedding dimension");
                None
            }
            Err(err) => {
                debug!(error = %err, "embedding unavailable; proceeding without vector");
                None
            }
        }
    }

    /// Subscribes to the daemon-wide shutdown signal for active streams and WebSockets.
    pub fn subscribe_shutdown(&self) -> tokio::sync::watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Flushes the background worker and signals active streams/workers to close cleanly.
    pub async fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.worker.flush().await;
        if let Ok(mut guard) = self.worker_forwarder.lock()
            && let Some(h) = guard.take()
        {
            h.abort();
        }
        if let Ok(mut guard) = self.worker_join.lock()
            && let Some(h) = guard.take()
        {
            h.abort();
        }
        if let Ok(mut guard) = self.age_off_join.lock()
            && let Some(h) = guard.take()
        {
            h.abort();
        }
    }
}

async fn bump_table_counts(
    tx: &DatabaseTransaction,
    table: &str,
    tenant_db_id: i64,
    ids: &[Uuid],
    increment_session: bool,
) -> aa_db::DbResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let backend = tx.get_database_backend();
    let session_inc = if increment_session { 1i32 } else { 0i32 };
    if backend == DbBackend::Sqlite {
        let placeholders: Vec<String> = (0..ids.len()).map(|idx| format!("${}", idx + 3)).collect();
        let sql = format!(
            "UPDATE {table}
             SET recall_count = recall_count + 1,
                 session_count = session_count + $1
             WHERE tenant_id = $2 AND public_id IN ({})",
            placeholders.join(", ")
        );
        let mut params: Vec<sea_orm::Value> = Vec::with_capacity(ids.len() + 2);
        params.push(session_inc.into());
        params.push(tenant_db_id.into());
        for id in ids {
            params.push(id.to_string().into());
        }
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            sql,
            params,
        ))
        .await
        .map_err(aa_db::DbError::from_db_err)?;
    } else {
        let sql = format!(
            "UPDATE {table}
             SET recall_count = recall_count + 1,
                 session_count = session_count + $1
             WHERE tenant_id = $2 AND public_id = ANY($3::uuid[])"
        );
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [session_inc.into(), tenant_db_id.into(), ids.to_vec().into()],
        ))
        .await
        .map_err(aa_db::DbError::from_db_err)?;
    }
    Ok(())
}

fn sqlite_row_to_memory_dto(row: &QueryResult, kind_label: &str) -> aa_db::DbResult<MemoryDto> {
    let pid_s: String = row.try_get("", "public_id")?;
    let public_id = aa_db::sqlite_vec::parse_sqlite_uuid(&pid_s)?;
    let sc: i16 = row.try_get("", "scope_code")?;
    let dc: i16 = row.try_get("", "domain_code")?;
    let title: String = row.try_get("", "title")?;
    let content: String = row.try_get("", "content")?;
    let tags_s: String = row.try_get("", "tags")?;
    let refs_s: String = row.try_get("", "file_refs")?;
    let recall_count: i32 = row.try_get("", "recall_count")?;
    let cr_s: String = row.try_get("", "created_at")?;
    let up_s: String = row.try_get("", "updated_at")?;
    let scope_enum = ScopeCode::try_from(sc).unwrap_or(ScopeCode::Workspace);
    let domain_enum = DomainCode::try_from(dc).unwrap_or(DomainCode::General);
    Ok(MemoryDto {
        id: public_id,
        scope: scope_slug(scope_enum).to_string(),
        scope_code: sc,
        domain: domain_slug(domain_enum).to_string(),
        domain_code: dc,
        status: "active".to_string(),
        kind: kind_label.to_string(),
        title,
        content,
        tags: serde_json::from_str(&tags_s).unwrap_or_default(),
        file_refs: serde_json::from_str(&refs_s).unwrap_or_default(),
        recall_count,
        relevance_score: None,
        sanitized: false,
        created_at: cr_s,
        updated_at: up_s,
    })
}

fn parse_db_uuid(row: &QueryResult, col: &str, backend: DbBackend) -> aa_db::DbResult<Uuid> {
    if backend == DbBackend::Sqlite {
        let raw: String = row.try_get("", col)?;
        parse_sqlite_uuid(&raw)
    } else {
        Ok(row.try_get("", col)?)
    }
}

fn parse_db_ts(
    row: &QueryResult,
    col: &str,
    backend: DbBackend,
) -> aa_db::DbResult<OffsetDateTime> {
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
) -> aa_db::DbResult<Vec<String>> {
    if backend == DbBackend::Sqlite {
        let raw: String = row.try_get("", col)?;
        Ok(decode_string_array(&raw))
    } else {
        Ok(row.try_get("", col)?)
    }
}

fn row_to_memory_dto(
    row: &QueryResult,
    kind_label: &str,
    relevance_score: Option<f64>,
    backend: DbBackend,
) -> aa_db::DbResult<MemoryDto> {
    let public_id = parse_db_uuid(row, "public_id", backend)?;
    let sc: i16 = row.try_get("", "scope_code")?;
    let dc: i16 = row.try_get("", "domain_code")?;
    let title: String = row.try_get("", "title")?;
    let content: String = row.try_get("", "content")?;
    let tags = parse_db_string_vec(row, "tags", backend)?;
    let file_refs = parse_db_string_vec(row, "file_refs", backend)?;
    let recall_count: i32 = row.try_get("", "recall_count")?;
    let created_at = parse_db_ts(row, "created_at", backend)?;
    let updated_at = parse_db_ts(row, "updated_at", backend)?;

    let scope_enum = ScopeCode::try_from(sc).unwrap_or(ScopeCode::Workspace);
    let domain_enum = DomainCode::try_from(dc).unwrap_or(DomainCode::General);

    Ok(MemoryDto {
        id: public_id,
        scope: scope_slug(scope_enum).to_string(),
        scope_code: sc,
        domain: domain_slug(domain_enum).to_string(),
        domain_code: dc,
        status: "active".to_string(),
        kind: kind_label.to_string(),
        title,
        content,
        tags,
        file_refs,
        recall_count,
        relevance_score,
        sanitized: false,
        created_at: format_rfc3339(created_at),
        updated_at: format_rfc3339(updated_at),
    })
}

/// Strips harness/system wrappers (`<USER_REQUEST>`, `<SYSTEM_MESSAGE>`, `[Orca: ...]`)
/// and returns clean trimmed user prompt text suitable for task titles and activity summaries.
pub fn clean_prompt_for_title(raw: &str) -> String {
    let prefiltered: String = raw
        .lines()
        .filter(|line| {
            let lower = line.trim().to_ascii_lowercase();
            !lower.starts_with("the following is a <system_message>")
                && !lower.starts_with("the following system message was injected")
        })
        .collect::<Vec<_>>()
        .join("\n");

    let mut cleaned = strip_xml_blocks(&prefiltered, "<system_message", "</system_message>");
    cleaned = strip_xml_blocks(&cleaned, "<system-reminder", "</system-reminder>");
    cleaned = strip_xml_blocks(&cleaned, "<assistant_context", "</assistant_context>");

    if let Some(inner) = extract_xml_inner(&cleaned, "<user_request", "</user_request>") {
        cleaned = inner;
    }

    let mut kept_lines = Vec::new();
    for raw_line in cleaned.lines() {
        let without_orca = strip_orca_brackets(raw_line);
        let trimmed = without_orca.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("the following is a <system_message>")
            || lower.starts_with("the following system message was injected")
            || lower.starts_with("[orca:")
        {
            continue;
        }
        kept_lines.push(trimmed.to_string());
    }
    kept_lines.join("\n").trim().to_string()
}

fn strip_xml_blocks(input: &str, open_prefix: &str, close_tag: &str) -> String {
    let mut out = input.to_string();
    loop {
        let lower = out.to_ascii_lowercase();
        let Some(start) = lower.find(open_prefix) else {
            break;
        };
        if !out.is_char_boundary(start) {
            break;
        }
        let after_open = &lower[start..];
        let Some(gt_rel) = after_open.find('>') else {
            out.truncate(start);
            break;
        };
        let content_start = start + gt_rel + 1;
        if let Some(close_rel) = lower[content_start..].find(close_tag) {
            let block_end = content_start + close_rel + close_tag.len();
            if out.is_char_boundary(block_end) {
                out.replace_range(start..block_end, " ");
                continue;
            }
        }
        out.truncate(start);
        break;
    }
    out
}

fn extract_xml_inner(input: &str, open_prefix: &str, close_tag: &str) -> Option<String> {
    let lower = input.to_ascii_lowercase();
    let start = lower.find(open_prefix)?;
    if !input.is_char_boundary(start) {
        return None;
    }
    let gt_rel = lower[start..].find('>')?;
    let content_start = start + gt_rel + 1;
    if !input.is_char_boundary(content_start) {
        return None;
    }
    if let Some(close_rel) = lower[content_start..].find(close_tag) {
        let content_end = content_start + close_rel;
        if input.is_char_boundary(content_end) {
            return Some(input[content_start..content_end].to_string());
        }
    }
    Some(input[content_start..].to_string())
}

fn strip_orca_brackets(line: &str) -> String {
    let mut out = line.to_string();
    loop {
        let lower = out.to_ascii_lowercase();
        let Some(start) = lower.find("[orca:") else {
            break;
        };
        if !out.is_char_boundary(start) {
            break;
        }
        if let Some(close_rel) = out[start..].find(']') {
            let end = start + close_rel + 1;
            if out.is_char_boundary(end) {
                out.replace_range(start..end, " ");
                continue;
            }
        }
        out.truncate(start);
        break;
    }
    out
}

fn is_plan_task(task: &TaskRecord) -> bool {
    task.title
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("[plan]")
}

fn is_branch_or_workspace_generic(title: &str, board_name: &str, branch: Option<&str>) -> bool {
    title.starts_with("Active work in ")
        || branch
            .is_some_and(|b| !b.is_empty() && (title == b || title == format!("{board_name}: {b}")))
}

fn is_generic_auto_title(title: &str, board_name: &str, branch: Option<&str>) -> bool {
    title.starts_with("Work on ") || is_branch_or_workspace_generic(title, board_name, branch)
}

fn first_filename_work_title(changed_paths: &[String]) -> Option<String> {
    let first_path = changed_paths.first()?;
    let file_name = Path::new(first_path).file_name().and_then(|s| s.to_str())?;
    let trimmed = file_name.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(format!("Work on {trimmed}"))
    }
}

fn derive_auto_task_title(
    board_name: &str,
    branch: Option<&str>,
    prompt: &str,
    changed_paths: &[String],
) -> String {
    let clean_prompt = clean_prompt_for_title(prompt);
    if !clean_prompt.is_empty() {
        if let Some(b) = branch
            && !b.is_empty()
        {
            let prompt_summary = summarize_title(&clean_prompt, 56);
            return summarize_title(&format!("{b}: {prompt_summary}"), 88);
        }
        return summarize_title(&clean_prompt, 72);
    }
    if let Some(work_title) = first_filename_work_title(changed_paths) {
        return work_title;
    }
    if let Some(b) = branch
        && !b.is_empty()
    {
        return format!("{board_name}: {b}");
    }
    format!("Active work in {board_name}")
}

fn summarize_title(text: &str, max_chars: usize) -> String {
    let first_line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(str::trim)
        .unwrap_or("Untitled");
    let count = first_line.chars().count();
    if count <= max_chars {
        first_line.to_string()
    } else {
        let mut out: String = first_line
            .chars()
            .take(max_chars.saturating_sub(3))
            .collect();
        out.push_str("...");
        out
    }
}

fn paths_match(watch_doc: &str, changed: &str) -> bool {
    let a = watch_doc.trim().trim_start_matches("./");
    let b = changed.trim().trim_start_matches("./");
    !a.is_empty() && (a == b || b.ends_with(&format!("/{a}")) || a.ends_with(&format!("/{b}")))
}

fn matches_any_glob(globs: &[String], paths: &[String]) -> bool {
    for pattern in globs {
        let Ok(glob) = Glob::new(pattern.trim()) else {
            continue;
        };
        let matcher = glob.compile_matcher();
        for path in paths {
            let clean = path.trim().trim_start_matches("./");
            if matcher.is_match(clean) {
                return true;
            }
        }
    }
    false
}

fn compute_content_hash(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

fn pref_record_to_hit(p: &aa_db::PreferenceRecord) -> RecalledMemory {
    RecalledMemory {
        public_id: p.public_id,
        kind: MemoryKind::Preference,
        tenant_public_id: p.tenant_public_id,
        scope_code: p.scope_code,
        domain_code: p.domain_code,
        status_code: p.status_code,
        lesson_kind: LessonKindCode::Preference,
        title: p.title.clone(),
        content: p.content.clone(),
        tags: Vec::new(),
        file_refs: Vec::new(),
        recall_count: u32::try_from(p.recall_count.max(0)).unwrap_or(0),
        rrf_score: 1.0,
        created_at: p.created_at,
        updated_at: p.updated_at,
    }
}

fn fact_record_to_hit(f: &aa_db::FactRecord) -> RecalledMemory {
    RecalledMemory {
        public_id: f.public_id,
        kind: MemoryKind::Fact,
        tenant_public_id: f.tenant_public_id,
        scope_code: f.scope_code,
        domain_code: f.domain_code,
        status_code: f.status_code,
        lesson_kind: LessonKindCode::Convention,
        title: f.title.clone(),
        content: f.content.clone(),
        tags: f.tags.clone(),
        file_refs: f.file_refs.clone(),
        recall_count: u32::try_from(f.recall_count.max(0)).unwrap_or(0),
        rrf_score: 1.0,
        created_at: f.created_at,
        updated_at: f.updated_at,
    }
}

fn lesson_record_to_hit(l: &aa_db::TeamLessonRecord) -> RecalledMemory {
    RecalledMemory {
        public_id: l.public_id,
        kind: MemoryKind::TeamLesson,
        tenant_public_id: l.tenant_public_id,
        scope_code: l.scope_code,
        domain_code: l.domain_code,
        status_code: l.status_code,
        lesson_kind: l.lesson_kind,
        title: l.title.clone(),
        content: l.content.clone(),
        tags: l.tags.clone(),
        file_refs: l.file_refs.clone(),
        recall_count: u32::try_from(l.recall_count.max(0)).unwrap_or(0),
        rrf_score: 1.0,
        created_at: l.created_at,
        updated_at: l.updated_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_prompt_strips_system_wrappers_and_orca_boilerplate() {
        let wrapped = "<SYSTEM_MESSAGE>\nActive Tasks:\n- [in_progress] Active work\n</SYSTEM_MESSAGE>\n<USER_REQUEST>\nFix OIDC token cache refresh\n</USER_REQUEST>\n[Orca: your other chats active in the last 48 h]";
        assert_eq!(
            clean_prompt_for_title(wrapped),
            "Fix OIDC token cache refresh"
        );

        let orca_only = "[Orca: your other chats active in the last 48 h, newest first.\nThe following is a <SYSTEM_MESSAGE> not actually sent by the user.\n<SYSTEM_MESSAGE>ignored</SYSTEM_MESSAGE>";
        assert_eq!(clean_prompt_for_title(orca_only), "");

        let orca_inline = "[Orca: metadata] Refactor grpc handler\nAdd unit tests";
        assert_eq!(
            clean_prompt_for_title(orca_inline),
            "Refactor grpc handler\nAdd unit tests"
        );
    }

    #[test]
    fn derive_auto_task_title_prioritizes_prompt_over_branch_only() {
        let with_prompt = derive_auto_task_title(
            "demo-repo",
            Some("feature/auth"),
            "<USER_REQUEST>Add PKCE verifier</USER_REQUEST>",
            &["src/auth.rs".to_string()],
        );
        assert_eq!(with_prompt, "feature/auth: Add PKCE verifier");

        let with_file_only = derive_auto_task_title(
            "demo-repo",
            Some("feature/auth"),
            "",
            &["src/lib.rs".to_string()],
        );
        assert_eq!(with_file_only, "Work on lib.rs");

        let branch_only = derive_auto_task_title("demo-repo", Some("feature/auth"), "", &[]);
        assert_eq!(branch_only, "demo-repo: feature/auth");

        let fallback = derive_auto_task_title("demo-repo", None, "", &[]);
        assert_eq!(fallback, "Active work in demo-repo");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sqlite_state_memory_graph_task_clear_handoff_and_bump_roundtrip() {
        use aa_db::{
            CreateEntityInput, CreateHandoffInput, CreateRelationshipInput, DbConfig, connect_pool,
        };
        use aa_migration::Migrator;
        use aa_protocol::config::{AuthMode, LlmConfig};
        use aa_protocol::flags::FlagClientOptions;
        use sea_orm_migration::MigratorTrait;

        let mut db_cfg = DbConfig::new("sqlite::memory:");
        db_cfg.max_connections = 1;
        db_cfg.min_connections = 1;
        let pool = connect_pool(&db_cfg).await.unwrap();
        Migrator::up(&pool, None).await.unwrap();

        let scope = ScopedDb::resolve_local_scope(&pool, "default", "default", true)
            .await
            .unwrap();
        let db = ScopedDb::new(pool.clone(), scope);

        let mut cfg = AssistantConfig::default();
        cfg.auth.mode = AuthMode::Local;
        cfg.llm = LlmConfig {
            enabled: false,
            ..Default::default()
        };
        let auth = Arc::new(Authenticator::new(cfg.auth.clone()).unwrap());
        let flags = Arc::new(
            FlagClient::new(FlagClientOptions {
                cache_path: None,
                ..Default::default()
            })
            .unwrap(),
        );
        let state = AppState::from_parts(cfg, pool, auth, flags, None, None)
            .await
            .unwrap();

        let board = db
            .create_board(CreateBoardInput {
                workspace_path: Some("/tmp/ws".into()),
                name: "ws".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let task = db
            .create_task(CreateTaskInput {
                board_public_id: board.public_id,
                title: "Clear branch test".into(),
                branch: Some("feature/x".into()),
                assigned_to: Some("dev-1".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let cleared = state
            .update_task_with_clear(&db, task.public_id, UpdateTaskInput::default(), true, true)
            .await
            .unwrap();
        assert_eq!(cleared.branch, None);
        assert_eq!(cleared.assigned_to, "unassigned");

        let pref = db
            .upsert_preference(UpsertPreferenceInput {
                scope_code: Some(ScopeCode::User),
                key: "style.rust".into(),
                title: "Use Result".into(),
                content: "Propagate errors cleanly".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let fact = db
            .create_fact(CreateFactInput {
                scope_code: Some(ScopeCode::Workspace),
                title: "SQLite WAL".into(),
                content: "WAL mode enabled on sqlite connections".into(),
                tags: vec!["sqlite".into()],
                ..Default::default()
            })
            .await
            .unwrap();
        let lesson = db
            .create_team_lesson(CreateTeamLessonInput {
                scope_code: Some(ScopeCode::Team),
                lesson_kind: Some(LessonKindCode::Convention),
                title: "Zero fallback".into(),
                content: "Fail loud when config missing".into(),
                tags: vec!["safety".into()],
                ..Default::default()
            })
            .await
            .unwrap();

        let all_mems = state.list_memories_raw(&db, None, None, 50).await.unwrap();
        assert_eq!(all_mems.len(), 3);
        let prefs_only = state
            .list_memories_raw(&db, Some("preference"), Some(ScopeCode::User), 50)
            .await
            .unwrap();
        assert_eq!(prefs_only.len(), 1);
        assert_eq!(prefs_only[0].id, pref.record.public_id);

        let e1 = db
            .create_entity(CreateEntityInput {
                scope_code: Some(ScopeCode::Workspace),
                kind: "crate".into(),
                name: "aa-db".into(),
                summary: "DB".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let e2 = db
            .create_entity(CreateEntityInput {
                scope_code: Some(ScopeCode::Workspace),
                kind: "crate".into(),
                name: "aa-daemon".into(),
                summary: "Server".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        db.create_relationship(CreateRelationshipInput {
            scope_code: Some(ScopeCode::Workspace),
            workspace_path: None,
            team_public_id: None,
            from_entity_public_id: e2.public_id,
            to_entity_public_id: e1.public_id,
            relation: "uses".into(),
            weight: Some(0.9),
        })
        .await
        .unwrap();
        let edges = state.list_graph_edges_raw(&db, 20).await.unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].relation, "uses");

        assert!(
            state
                .memory_hash_exists(&db, &fact.record.content_hash)
                .await
                .unwrap()
        );
        let updated_mem = state
            .update_memory_content(&db, fact.record.public_id, "WAL + busy_timeout enabled")
            .await
            .unwrap();
        assert_eq!(updated_mem.content, "WAL + busy_timeout enabled");

        let tenant_db_id = db.scope().tenant_id;
        db.with_tx(|tx| {
            let pid = pref.record.public_id;
            let fid = fact.record.public_id;
            let lid = lesson.record.public_id;
            Box::pin(async move {
                bump_table_counts(tx, "preferences", tenant_db_id, &[pid], true).await?;
                bump_table_counts(tx, "facts", tenant_db_id, &[fid], true).await?;
                bump_table_counts(tx, "team_lessons", tenant_db_id, &[lid], false).await?;
                Ok(())
            })
        })
        .await
        .unwrap();

        state
            .soft_delete_memory(&db, fact.record.public_id)
            .await
            .unwrap();
        assert_eq!(
            state
                .list_memories_raw(&db, Some("fact"), None, 20)
                .await
                .unwrap()
                .len(),
            0
        );

        let handoff = db
            .create_handoff(CreateHandoffInput {
                from_session_id: "sess-1".into(),
                title: "Switch to SQLite".into(),
                summary: "Verify claims & acks".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let claimed = state
            .ack_or_claim_handoff(
                &db,
                &db.scope().tenant_public_id.to_string(),
                "default",
                handoff.public_id,
                "claim",
                Some("pane-2".into()),
            )
            .await
            .unwrap();
        assert_eq!(claimed.status_code, RecordStatus::Draft);
        let acked = state
            .ack_or_claim_handoff(
                &db,
                &db.scope().tenant_public_id.to_string(),
                "default",
                handoff.public_id,
                "ack",
                None,
            )
            .await
            .unwrap();
        assert_eq!(acked.status_code, RecordStatus::Archived);

        state.shutdown().await;
    }
}
