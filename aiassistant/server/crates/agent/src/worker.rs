//! Asynchronous bounded background turn-review worker extracting preferences,
//! facts, entity edges, build/test error-to-fix flash lessons, inline directives,
//! and Kanban task updates while respecting `modes.ea`, `modes.tpm`, and PostHog flags.

use std::collections::{HashMap, VecDeque};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

use aa_db::{
    CreateBoardInput, CreateEntityInput, CreateFactInput, CreatePackageInput,
    CreateRelationshipInput, CreateTaskInput, CreateTaskNoteInput, CreateTeamLessonInput,
    DatabaseConnection, ScopeContext, ScopedDb, TaskFilter, TaskRecord, UpdateTaskInput,
    UpsertPreferenceInput,
};
use aa_protocol::config::{LlmConfig, ModesConfig};
use aa_protocol::enums::{
    DomainCode, HarnessKind, LessonKindCode, NoteKindCode, ScopeCode, TaskStatusCode,
};
use aa_protocol::flags::FlagClient;
use aa_protocol::sanitize::PiiSanitizer;
use metrics::{counter, histogram};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use crate::directives::{SidecarAction, parse_inline_directives, slugify};
use crate::embedder::EmbeddingProvider;
use crate::error::AgentError;
use crate::llm::{ChatMessage, LlmRequest, SidecarLlm};

/// Default bounded channel capacity for queued [`TurnReviewJob`] items.
pub const DEFAULT_WORKER_QUEUE_CAPACITY: usize = 256;

const MAX_RECENT_ERRORS_PER_SESSIONS: usize = 32;

/// Background review job submitted on hook/turn events without blocking callers.
#[derive(Debug, Clone)]
pub struct TurnReviewJob {
    /// Authenticated tenant/team/user scope resolved at the gRPC/HTTP boundary.
    pub scope: ScopeContext,
    /// Active EA and TPM operational mode toggles for this turn.
    pub modes: ModesConfig,
    /// Workspace root path associated with this turn.
    pub workspace_root: String,
    /// Harness session identifier.
    pub session_id: String,
    /// Active wrapper pane identifier.
    pub pane_id: String,
    /// Harness source kind.
    pub harness: HarnessKind,
    /// User prompt text captured on `UserPromptSubmit` or `Stop`.
    pub user_prompt: String,
    /// Tool output or assistant summary text captured on `PostToolUse` or `Stop`.
    pub assistant_or_tool_output: String,
    /// Optional tool name (`Bash`, `Edit`, `Write`, ...).
    pub tool_name: Option<String>,
    /// Optional shell command line executed during the tool turn.
    pub command_line: Option<String>,
    /// Files modified during the turn.
    pub changed_paths: Vec<String>,
    /// Active git branch if known.
    pub git_branch: Option<String>,
    /// Active Kanban task UUID if already attached.
    pub active_task_id: Option<Uuid>,
    /// Active Kanban board UUID if already resolved.
    pub board_public_id: Option<Uuid>,
    /// Unix epoch milliseconds when the turn occurred.
    pub occurred_at_unix_ms: i64,
}

/// Real-time mutation notification emitted by [`SidecarWorker`] so the server
/// can broadcast live events to WebSocket and gRPC subscribers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerEvent {
    /// A preference, fact, or team lesson was created or updated.
    MemoryMutated {
        /// Tenant UUID boundary.
        tenant_public_id: Uuid,
        /// Mutated memory UUID.
        memory_public_id: Uuid,
        /// Kind label (`preference`, `fact`, `team_lesson`).
        memory_kind: String,
        /// Workspace path if applicable.
        workspace_root: String,
        /// Pane identifier.
        pane_id: String,
    },
    /// A Kanban task or note was created or updated.
    TaskMutated {
        /// Tenant UUID boundary.
        tenant_public_id: Uuid,
        /// Mutated task UUID.
        task_public_id: Uuid,
        /// Workspace path if applicable.
        workspace_root: String,
        /// Pane identifier.
        pane_id: String,
    },
    /// A candidate skill package was created from an inline directive.
    PackageCreated {
        /// Tenant UUID boundary.
        tenant_public_id: Uuid,
        /// Created package UUID.
        package_public_id: Uuid,
        /// Workspace path if applicable.
        workspace_root: String,
        /// Pane identifier.
        pane_id: String,
    },
}

enum WorkerMsg {
    Review(Box<TurnReviewJob>),
    Flush(oneshot::Sender<()>),
}

/// Non-blocking handle used by gRPC/hook handlers to enqueue [`TurnReviewJob`] items.
#[derive(Clone)]
pub struct SidecarWorkerHandle {
    tx: mpsc::Sender<WorkerMsg>,
    events_tx: broadcast::Sender<WorkerEvent>,
}

impl std::fmt::Debug for SidecarWorkerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SidecarWorkerHandle")
            .field("capacity", &self.tx.capacity())
            .finish()
    }
}

impl SidecarWorkerHandle {
    /// Attempts to enqueue `job` immediately without blocking the hook hot path.
    pub fn try_enqueue(&self, job: TurnReviewJob) -> Result<(), AgentError> {
        match self.tx.try_send(WorkerMsg::Review(Box::new(job))) {
            Ok(()) => {
                counter!("aa_agent_worker_enqueued_total").increment(1);
                Ok(())
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                counter!("aa_agent_worker_dropped_total", "reason" => "queue_full").increment(1);
                Err(AgentError::QueueUnavailable(
                    "turn review queue is full".to_string(),
                ))
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                counter!("aa_agent_worker_dropped_total", "reason" => "queue_closed").increment(1);
                Err(AgentError::QueueUnavailable(
                    "turn review worker has stopped".to_string(),
                ))
            }
        }
    }

    /// Subscribes to live [`WorkerEvent`] notifications emitted after DB writes.
    pub fn subscribe_events(&self) -> broadcast::Receiver<WorkerEvent> {
        self.events_tx.subscribe()
    }

    /// Waits until all previously enqueued jobs have finished processing.
    pub async fn flush(&self) -> Result<(), AgentError> {
        let (ack_tx, ack_rx) = oneshot::channel();
        self.tx
            .send(WorkerMsg::Flush(ack_tx))
            .await
            .map_err(|_| AgentError::QueueUnavailable("worker channel closed".to_string()))?;
        ack_rx.await.map_err(|_| {
            AgentError::QueueUnavailable("worker dropped before flush ack".to_string())
        })
    }
}

#[derive(Debug, Clone)]
struct PendingBuildError {
    command_or_tool: String,
    error_excerpt: String,
    touched_paths: Vec<String>,
}

/// Dependencies and runtime configuration for the background turn-review worker.
pub struct SidecarWorker {
    db_pool: DatabaseConnection,
    llm_config: LlmConfig,
    flags: Arc<FlagClient>,
    embedder: Option<Arc<dyn EmbeddingProvider>>,
    llm: Option<Arc<dyn SidecarLlm>>,
    events_tx: broadcast::Sender<WorkerEvent>,
    recent_errors: HashMap<(Uuid, String), PendingBuildError>,
    error_order: VecDeque<(Uuid, String)>,
}

impl SidecarWorker {
    /// Spawns a bounded background [`SidecarWorker`] task and returns its
    /// [`SidecarWorkerHandle`] plus `JoinHandle`.
    pub fn spawn(
        db_pool: DatabaseConnection,
        llm_config: LlmConfig,
        flags: Arc<FlagClient>,
        embedder: Option<Arc<dyn EmbeddingProvider>>,
        llm: Option<Arc<dyn SidecarLlm>>,
        queue_capacity: usize,
    ) -> (SidecarWorkerHandle, tokio::task::JoinHandle<()>) {
        let (tx, mut rx) = mpsc::channel::<WorkerMsg>(queue_capacity.max(1));
        let (events_tx, _) = broadcast::channel::<WorkerEvent>(256);
        let handle = SidecarWorkerHandle {
            tx,
            events_tx: events_tx.clone(),
        };

        let mut worker = Self {
            db_pool,
            llm_config,
            flags,
            embedder,
            llm,
            events_tx,
            recent_errors: HashMap::new(),
            error_order: VecDeque::new(),
        };

        let join = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                match msg {
                    WorkerMsg::Review(job) => {
                        if let Err(err) = worker.process_job(*job).await {
                            counter!("aa_agent_worker_errors_total").increment(1);
                            tracing::warn!(error = %err, "sidecar turn review failed");
                        }
                    }
                    WorkerMsg::Flush(ack) => {
                        let _ = ack.send(());
                    }
                }
            }
        });

        (handle, join)
    }

    /// Processes a single [`TurnReviewJob`] end-to-end (directives, error->fix
    /// flash lessons, and optional LLM extraction).
    #[tracing::instrument(
        name = "aa_agent.process_turn_job",
        skip(self, job),
        fields(session_id = %job.session_id, pane_id = %job.pane_id)
    )]
    pub async fn process_job(&mut self, job: TurnReviewJob) -> Result<(), AgentError> {
        if !job.modes.ea && !job.modes.tpm && !job.modes.dev {
            counter!("aa_agent_worker_jobs_total", "status" => "skipped_modes_off").increment(1);
            return Ok(());
        }

        let start = Instant::now();
        let scoped_db = ScopedDb::new(self.db_pool.clone(), job.scope.clone());

        // 1. Parse deterministic inline [[EA: ...]] and [[TPM: ...]] markers.
        let mut combined_text = String::new();
        if !job.user_prompt.trim().is_empty() {
            combined_text.push_str(&job.user_prompt);
            combined_text.push('\n');
        }
        if !job.assistant_or_tool_output.trim().is_empty() {
            combined_text.push_str(&job.assistant_or_tool_output);
        }
        let directives = parse_inline_directives(&combined_text);
        for action in directives {
            if let Err(err) = self.execute_directive(&scoped_db, &job, action).await {
                tracing::warn!(error = %err, "failed executing inline directive");
            }
        }

        // 2. Track build/test error -> fix transitions when TPM mode is enabled.
        let flash_transition = if job.modes.tpm {
            self.detect_error_fix_transition(&job)
        } else {
            None
        };

        // 3. Invoke SidecarLlm ONLY if enabled by config AND `agentic-assistant.disable-sidecar-llm` is OFF.
        let llm_allowed = self.llm_config.enabled && self.flags.sidecar_llm_enabled();
        let mut llm_extracted_lesson = false;

        if llm_allowed
            && let Some(ref llm) = self.llm
            && should_invoke_llm(&job, flash_transition.is_some())
        {
            let open_tasks = if job.modes.tpm {
                self.list_open_board_tasks(&scoped_db, &job).await
            } else {
                Vec::new()
            };
            match self
                .extract_with_llm(llm.as_ref(), &job, flash_transition.as_ref(), &open_tasks)
                .await
            {
                Ok(extracted) => {
                    llm_extracted_lesson = !extracted.flash_lessons.is_empty();
                    self.persist_llm_extraction(&scoped_db, &job, extracted)
                        .await?;
                }
                Err(err) => {
                    counter!("aa_agent_worker_llm_failures_total").increment(1);
                    tracing::warn!(error = %err, "sidecar LLM extraction failed");
                }
            }
        }

        // 4. Deterministic fallback flash-lesson when error->fix resolved cleanly without LLM output.
        if job.modes.tpm
            && !llm_extracted_lesson
            && let Some((prior, fix_summary)) = flash_transition
        {
            self.persist_deterministic_flash_lesson(&scoped_db, &job, &prior, &fix_summary)
                .await?;
        }

        histogram!("aa_agent_worker_job_seconds").record(start.elapsed().as_secs_f64());
        counter!("aa_agent_worker_jobs_total", "status" => "ok").increment(1);
        Ok(())
    }

    async fn execute_directive(
        &self,
        db: &ScopedDb,
        job: &TurnReviewJob,
        action: SidecarAction,
    ) -> Result<(), AgentError> {
        match action {
            SidecarAction::UpsertPreference {
                key,
                title,
                content,
                scope,
            } => {
                if !job.modes.ea {
                    return Ok(());
                }
                let embedding = self.try_embed(&format!("{title}\n{content}")).await;
                let out = db
                    .upsert_preference(UpsertPreferenceInput {
                        scope_code: scope.or(Some(ScopeCode::User)),
                        domain_code: Some(DomainCode::Ea),
                        workspace_path: (!job.workspace_root.trim().is_empty()
                            && scope.unwrap_or(ScopeCode::User) != ScopeCode::User)
                            .then(|| job.workspace_root.clone()),
                        key,
                        title,
                        content,
                        embedding,
                        ..Default::default()
                    })
                    .await?;
                self.emit_memory_event(out.record.public_id, "preference", job);
            }
            SidecarAction::CreateFact {
                title,
                content,
                scope,
                tags,
            } => {
                if !job.modes.ea {
                    return Ok(());
                }
                let embedding = self.try_embed(&format!("{title}\n{content}")).await;
                let out = db
                    .create_fact(CreateFactInput {
                        scope_code: scope.or(Some(ScopeCode::Workspace)),
                        domain_code: Some(DomainCode::Ea),
                        workspace_path: (!job.workspace_root.trim().is_empty())
                            .then(|| job.workspace_root.clone()),
                        source_harness: Some(job.harness),
                        title,
                        content,
                        tags,
                        file_refs: job.changed_paths.clone(),
                        embedding,
                        ..Default::default()
                    })
                    .await?;
                self.emit_memory_event(out.record.public_id, "fact", job);
            }
            SidecarAction::CreateNote {
                title,
                content,
                kind,
            } => {
                if !job.modes.ea {
                    return Ok(());
                }
                if let Some(task_id) = self.resolve_active_task_id(db, job).await? {
                    let body = format!("{title}: {content}");
                    let _ = db
                        .create_task_note(CreateTaskNoteInput {
                            task_public_id: task_id,
                            author: harness_assignee_label(job.harness).to_string(),
                            kind_code: Some(kind),
                            content: body,
                        })
                        .await?;
                    self.emit_task_event(task_id, job);
                } else {
                    let embedding = self.try_embed(&format!("{title}\n{content}")).await;
                    let out = db
                        .create_fact(CreateFactInput {
                            scope_code: Some(ScopeCode::Workspace),
                            domain_code: Some(DomainCode::Ea),
                            workspace_path: (!job.workspace_root.trim().is_empty())
                                .then(|| job.workspace_root.clone()),
                            source_harness: Some(job.harness),
                            title,
                            content,
                            tags: vec!["note".to_string(), kind.as_str().to_string()],
                            file_refs: job.changed_paths.clone(),
                            embedding,
                            ..Default::default()
                        })
                        .await?;
                    self.emit_memory_event(out.record.public_id, "fact", job);
                }
            }
            SidecarAction::CreateReminder {
                title,
                content,
                priority,
            } => {
                if !job.modes.ea {
                    return Ok(());
                }
                let board_id = self.ensure_workspace_board(db, job).await?;
                let task = db
                    .create_task(CreateTaskInput {
                        board_public_id: board_id,
                        title,
                        description: Some(content),
                        status_code: Some(TaskStatusCode::Todo),
                        priority_code: Some(priority),
                        domain_code: Some(DomainCode::Ea),
                        assigned_to: Some(harness_assignee_label(job.harness).to_string()),
                        branch: job.git_branch.clone(),
                        touched_paths: job.changed_paths.clone(),
                        ..Default::default()
                    })
                    .await?;
                self.emit_task_event(task.public_id, job);
            }
            SidecarAction::CreateLesson {
                kind,
                title,
                content,
                scope,
                tags,
            } => {
                if !job.modes.tpm {
                    return Ok(());
                }
                let embedding = self.try_embed(&format!("{title}\n{content}")).await;
                let out = db
                    .create_team_lesson(CreateTeamLessonInput {
                        scope_code: scope.or(Some(ScopeCode::Team)),
                        domain_code: Some(DomainCode::Tpm),
                        workspace_path: (!job.workspace_root.trim().is_empty())
                            .then(|| job.workspace_root.clone()),
                        lesson_kind: Some(kind),
                        title,
                        content,
                        tags,
                        file_refs: job.changed_paths.clone(),
                        embedding,
                        ..Default::default()
                    })
                    .await?;
                self.emit_memory_event(out.record.public_id, "team_lesson", job);
            }
            SidecarAction::CreatePackage {
                slug,
                name,
                summary,
                instructions_markdown,
            } => {
                if !job.modes.tpm {
                    return Ok(());
                }
                let pkg = db
                    .create_package(CreatePackageInput {
                        scope_code: Some(ScopeCode::Team),
                        domain_code: Some(DomainCode::Tpm),
                        workspace_path: Some(job.workspace_root.clone()),
                        slug,
                        name,
                        summary,
                        instructions_markdown,
                        ..Default::default()
                    })
                    .await?;
                let _ = self.events_tx.send(WorkerEvent::PackageCreated {
                    tenant_public_id: job.scope.tenant_public_id,
                    package_public_id: pkg.public_id,
                    workspace_root: job.workspace_root.clone(),
                    pane_id: job.pane_id.clone(),
                });
            }
            SidecarAction::CreateTask {
                title,
                description,
                priority,
                domain,
            } => {
                if !job.modes.tpm {
                    return Ok(());
                }
                let board_id = self.ensure_workspace_board(db, job).await?;
                let task = db
                    .create_task(CreateTaskInput {
                        board_public_id: board_id,
                        title,
                        description: Some(description),
                        status_code: Some(TaskStatusCode::Todo),
                        priority_code: Some(priority),
                        domain_code: Some(domain),
                        assigned_to: Some(harness_assignee_label(job.harness).to_string()),
                        branch: job.git_branch.clone(),
                        touched_paths: job.changed_paths.clone(),
                        ..Default::default()
                    })
                    .await?;
                self.emit_task_event(task.public_id, job);
            }
            SidecarAction::CompleteTask {
                target,
                resolution_note,
            } => {
                if !job.modes.tpm {
                    return Ok(());
                }
                let task_id = if let Ok(uuid) = Uuid::parse_str(target.trim()) {
                    Some(uuid)
                } else {
                    let tasks = db.list_tasks(TaskFilter::default()).await?;
                    let target_lower = target.trim().to_ascii_lowercase();
                    tasks
                        .into_iter()
                        .find(|t| t.title.to_ascii_lowercase() == target_lower)
                        .map(|t| t.public_id)
                };
                if let Some(id) = task_id {
                    let updated = db
                        .update_task(
                            id,
                            UpdateTaskInput {
                                status_code: Some(TaskStatusCode::Done),
                                ..Default::default()
                            },
                        )
                        .await?;
                    if let Some(note) = resolution_note.filter(|s| !s.trim().is_empty()) {
                        let _ = db
                            .create_task_note(CreateTaskNoteInput {
                                task_public_id: updated.public_id,
                                author: harness_assignee_label(job.harness).to_string(),
                                kind_code: Some(NoteKindCode::Reference),
                                content: note,
                            })
                            .await?;
                    }
                    self.emit_task_event(updated.public_id, job);
                }
            }
        }
        Ok(())
    }

    fn detect_error_fix_transition(
        &mut self,
        job: &TurnReviewJob,
    ) -> Option<(PendingBuildError, String)> {
        let key = (job.scope.tenant_public_id, job.session_id.clone());
        let text = format!(
            "{}\n{}",
            job.command_line.as_deref().unwrap_or(""),
            job.assistant_or_tool_output
        );
        let cmd_or_tool = job
            .command_line
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(job.tool_name.as_deref())
            .unwrap_or("build_test")
            .to_string();

        if looks_like_build_or_test_error(&text) {
            let entry = PendingBuildError {
                command_or_tool: cmd_or_tool,
                error_excerpt: truncate_line(&job.assistant_or_tool_output, 260),
                touched_paths: job.changed_paths.clone(),
            };
            if !self.recent_errors.contains_key(&key) {
                self.error_order.push_back(key.clone());
                while self.error_order.len() > MAX_RECENT_ERRORS_PER_SESSIONS {
                    if let Some(evicted) = self.error_order.pop_front() {
                        self.recent_errors.remove(&evicted);
                    }
                }
            }
            self.recent_errors.insert(key, entry);
            return None;
        }

        if looks_like_build_or_test_success(&text)
            && let Some(prior) = self.recent_errors.remove(&key)
        {
            return Some((prior, truncate_line(&text, 220)));
        }

        None
    }

    async fn extract_with_llm(
        &self,
        llm: &dyn SidecarLlm,
        job: &TurnReviewJob,
        flash: Option<&(PendingBuildError, String)>,
        open_tasks: &[TaskRecord],
    ) -> Result<LlmExtractionPayload, AgentError> {
        let sanitizer = PiiSanitizer::new();
        let prompt_clean = sanitizer.sanitize_text(&job.user_prompt);
        let output_clean = sanitizer.sanitize_text(&job.assistant_or_tool_output);

        let flash_hint = match flash {
            Some((err, fix)) => format!(
                "\nDetected build/test error->fix transition:\nPrevious error ({}): {}\nResolution: {}",
                err.command_or_tool, err.error_excerpt, fix
            ),
            None => String::new(),
        };

        let tasks_hint = if open_tasks.is_empty() {
            String::new()
        } else {
            let lines: Vec<String> = open_tasks
                .iter()
                .take(20)
                .map(|t| format!("- {} [{}] {}", t.public_id, t.status_code.as_str(), t.title))
                .collect();
            format!("\nOpen Kanban tasks:\n{}", lines.join("\n"))
        };

        let sys_prompt = "You are the background memory & engineering intelligence extractor for Agentic Assistant. \
Respond with STRICT JSON only matching schema: \
{\"preferences\":[{\"key\":\"...\",\"title\":\"...\",\"content\":\"...\",\"scope\":\"user|team|workspace\"}], \
\"facts\":[{\"title\":\"...\",\"content\":\"...\",\"scope\":\"workspace|team\",\"tags\":[]}], \
\"dev_notes\":[{\"title\":\"...\",\"content\":\"...\",\"tags\":[]}], \
\"entities\":[{\"kind\":\"repository|service|crate|package|module|library|api|database|config\",\"name\":\"...\",\"summary\":\"...\"}], \
\"relationships\":[{\"from\":\"...\",\"relation\":\"contains|depends_on|uses_library|calls|exposes|persists_to|implements|configures\",\"to\":\"...\"}], \
\"flash_lessons\":[{\"kind\":\"debugging|anti_pattern|convention|architecture|security|workflow\",\"title\":\"...\",\"content\":\"...\",\"tags\":[]}], \
\"task_updates\":[{\"action\":\"create|update|complete|note\",\"task_id\":\"optional-uuid-from-open-tasks\",\"title\":\"...\",\"description\":\"...\",\"status\":\"backlog|todo|in_progress|blocked|in_review|done|cancelled\",\"note\":\"...\"}]}. \
Use action=\"update\" (with task_id or matching title from Open Kanban tasks) whenever work on an existing task starts (in_progress), hits a blocker (blocked), is ready for review (in_review), or finishes (done/complete). \
Role separation: EA (preferences, facts) and TPM (flash_lessons, task_updates) are flat/less-graphed—do NOT create graph entities or relationships for personal preferences, issues, or lessons learned. \
Reserve entities, relationships, and dev_notes strictly for DEV mode top-level code structure, preferred libraries/frameworks, services, APIs, and architectural metadata. \
Keep lists empty when nothing novel or reusable was observed.";

        let user_msg = format!(
            "Modes: ea={}, tpm={}, dev={}\nWorkspace: {}\nTool: {:?}\nCommand: {:?}\nChanged paths: {:?}\nUser prompt: {}\nTurn output: {}{}{}",
            job.modes.ea,
            job.modes.tpm,
            job.modes.dev,
            job.workspace_root,
            job.tool_name,
            job.command_line,
            job.changed_paths,
            truncate_line(&prompt_clean, 1_000),
            truncate_line(&output_clean, 1_800),
            flash_hint,
            tasks_hint,
        );

        let response = llm
            .complete(&LlmRequest {
                system_prompt: Some(sys_prompt.to_string()),
                messages: vec![ChatMessage::user(user_msg)],
                max_tokens: Some(self.llm_config.max_tokens.min(1_024)),
                temperature: Some(0.1),
                json_mode: true,
            })
            .await?;

        parse_llm_extraction_json(&response.content)
    }

    async fn persist_llm_extraction(
        &self,
        db: &ScopedDb,
        job: &TurnReviewJob,
        extracted: LlmExtractionPayload,
    ) -> Result<(), AgentError> {
        if job.modes.ea {
            for pref in extracted.preferences {
                if pref.title.trim().is_empty() || pref.content.trim().is_empty() {
                    continue;
                }
                let key = if pref.key.trim().is_empty() {
                    slugify(&pref.title, 48)
                } else {
                    pref.key.trim().to_string()
                };
                let scope = pref
                    .scope
                    .as_deref()
                    .and_then(|s| ScopeCode::from_str(s).ok())
                    .unwrap_or(ScopeCode::User);
                let embedding = self
                    .try_embed(&format!("{}\n{}", pref.title, pref.content))
                    .await;
                let out = db
                    .upsert_preference(UpsertPreferenceInput {
                        scope_code: Some(scope),
                        domain_code: Some(DomainCode::Ea),
                        workspace_path: (!job.workspace_root.trim().is_empty()
                            && scope != ScopeCode::User)
                            .then(|| job.workspace_root.clone()),
                        key,
                        title: pref.title,
                        content: pref.content,
                        embedding,
                        ..Default::default()
                    })
                    .await?;
                self.emit_memory_event(out.record.public_id, "preference", job);
            }

            for fact in extracted.facts {
                if fact.title.trim().is_empty() || fact.content.trim().is_empty() {
                    continue;
                }
                let scope = fact
                    .scope
                    .as_deref()
                    .and_then(|s| ScopeCode::from_str(s).ok())
                    .unwrap_or(ScopeCode::Workspace);
                let embedding = self
                    .try_embed(&format!("{}\n{}", fact.title, fact.content))
                    .await;
                let out = db
                    .create_fact(CreateFactInput {
                        scope_code: Some(scope),
                        domain_code: Some(DomainCode::Ea),
                        workspace_path: (!job.workspace_root.trim().is_empty())
                            .then(|| job.workspace_root.clone()),
                        source_harness: Some(job.harness),
                        title: fact.title,
                        content: fact.content,
                        tags: fact.tags,
                        file_refs: job.changed_paths.clone(),
                        embedding,
                        ..Default::default()
                    })
                    .await?;
                self.emit_memory_event(out.record.public_id, "fact", job);
            }
        }

        // Persist top-level codebase graph entities, relationships, and preferred-library notes
        // strictly when DEV mode is active (EA preferences/facts and TPM issues/lessons remain less-graphed).
        if job.modes.dev {
            for note in extracted.dev_notes {
                if note.title.trim().is_empty() || note.content.trim().is_empty() {
                    continue;
                }
                let embedding = self
                    .try_embed(&format!("{}\n{}", note.title, note.content))
                    .await;
                let mut tags = note.tags;
                if !tags.iter().any(|t| t.eq_ignore_ascii_case("dev")) {
                    tags.push("dev".to_string());
                }
                let out = db
                    .create_fact(CreateFactInput {
                        scope_code: Some(ScopeCode::Workspace),
                        domain_code: Some(DomainCode::Dev),
                        workspace_path: (!job.workspace_root.trim().is_empty())
                            .then(|| job.workspace_root.clone()),
                        source_harness: Some(job.harness),
                        title: note.title,
                        content: note.content,
                        tags,
                        file_refs: job.changed_paths.clone(),
                        embedding,
                        ..Default::default()
                    })
                    .await?;
                self.emit_memory_event(out.record.public_id, "dev_note", job);
            }

            let mut entity_ids: HashMap<String, Uuid> = HashMap::new();
            for ent in extracted.entities {
                if ent.name.trim().is_empty() {
                    continue;
                }
                let kind = if ent.kind.trim().is_empty() {
                    "module".to_string()
                } else {
                    ent.kind.trim().to_string()
                };
                let embedding = self
                    .try_embed(&format!("{} {}\n{}", kind, ent.name, ent.summary))
                    .await;
                let rec = db
                    .create_entity(CreateEntityInput {
                        scope_code: Some(ScopeCode::Workspace),
                        workspace_path: (!job.workspace_root.trim().is_empty())
                            .then(|| job.workspace_root.clone()),
                        kind,
                        name: ent.name.clone(),
                        summary: ent.summary,
                        embedding,
                        ..Default::default()
                    })
                    .await?;
                entity_ids.insert(ent.name.trim().to_ascii_lowercase(), rec.public_id);
            }

            for rel in extracted.relationships {
                if rel.relation.trim().is_empty() {
                    continue;
                }
                let from_id = ensure_entity_uuid(
                    db,
                    &mut entity_ids,
                    &job.workspace_root,
                    rel.from.trim(),
                    &self.embedder,
                )
                .await?;
                let to_id = ensure_entity_uuid(
                    db,
                    &mut entity_ids,
                    &job.workspace_root,
                    rel.to.trim(),
                    &self.embedder,
                )
                .await?;
                if let (Some(from_uuid), Some(to_uuid)) = (from_id, to_id) {
                    let _ = db
                        .create_relationship(CreateRelationshipInput {
                            scope_code: Some(ScopeCode::Workspace),
                            workspace_path: (!job.workspace_root.trim().is_empty())
                                .then(|| job.workspace_root.clone()),
                            team_public_id: None,
                            from_entity_public_id: from_uuid,
                            to_entity_public_id: to_uuid,
                            relation: rel.relation,
                            weight: Some(1.0),
                        })
                        .await?;
                }
            }
        }

        if job.modes.tpm {
            for lesson in extracted.flash_lessons {
                if lesson.title.trim().is_empty() || lesson.content.trim().is_empty() {
                    continue;
                }
                let lesson_kind = lesson
                    .kind
                    .as_deref()
                    .and_then(|k| LessonKindCode::from_str(k).ok())
                    .unwrap_or(LessonKindCode::Debugging);
                let embedding = self
                    .try_embed(&format!("{}\n{}", lesson.title, lesson.content))
                    .await;
                let out = db
                    .create_team_lesson(CreateTeamLessonInput {
                        scope_code: Some(ScopeCode::Team),
                        domain_code: Some(DomainCode::Tpm),
                        workspace_path: (!job.workspace_root.trim().is_empty())
                            .then(|| job.workspace_root.clone()),
                        lesson_kind: Some(lesson_kind),
                        title: lesson.title,
                        content: lesson.content,
                        tags: lesson.tags,
                        file_refs: job.changed_paths.clone(),
                        embedding,
                        ..Default::default()
                    })
                    .await?;
                self.emit_memory_event(out.record.public_id, "team_lesson", job);
            }
        }

        for upd in extracted.task_updates {
            let action = upd.action.trim().to_ascii_lowercase();
            match action.as_str() {
                "create" if !upd.title.trim().is_empty() => {
                    let board_id = self.ensure_workspace_board(db, job).await?;
                    let status = upd
                        .status
                        .as_deref()
                        .and_then(|s| TaskStatusCode::from_str(s).ok())
                        .unwrap_or(TaskStatusCode::Todo);
                    let task = db
                        .create_task(CreateTaskInput {
                            board_public_id: board_id,
                            title: upd.title,
                            description: upd.description,
                            status_code: Some(status),
                            domain_code: Some(if job.modes.tpm {
                                DomainCode::Tpm
                            } else {
                                DomainCode::Ea
                            }),
                            assigned_to: Some(harness_assignee_label(job.harness).to_string()),
                            branch: job.git_branch.clone(),
                            touched_paths: job.changed_paths.clone(),
                            ..Default::default()
                        })
                        .await?;
                    self.emit_task_event(task.public_id, job);
                }
                "update" | "move" | "status" => {
                    if let Some(target_id) = self.resolve_target_task_id(db, job, &upd).await? {
                        let status_code = upd
                            .status
                            .as_deref()
                            .and_then(|s| TaskStatusCode::from_str(s.trim()).ok());
                        let description = upd.description.filter(|s| !s.trim().is_empty());
                        if status_code.is_some() || description.is_some() {
                            let _ = db
                                .update_task(
                                    target_id,
                                    UpdateTaskInput {
                                        status_code,
                                        description,
                                        ..Default::default()
                                    },
                                )
                                .await?;
                        }
                        if let Some(note) = upd.note.filter(|s| !s.trim().is_empty()) {
                            let _ = db
                                .create_task_note(CreateTaskNoteInput {
                                    task_public_id: target_id,
                                    author: harness_assignee_label(job.harness).to_string(),
                                    kind_code: Some(NoteKindCode::Context),
                                    content: note,
                                })
                                .await?;
                        }
                        self.emit_task_event(target_id, job);
                    }
                }
                "complete" => {
                    if let Some(target_id) = self.resolve_target_task_id(db, job, &upd).await? {
                        let _ = db
                            .update_task(
                                target_id,
                                UpdateTaskInput {
                                    status_code: Some(TaskStatusCode::Done),
                                    ..Default::default()
                                },
                            )
                            .await?;
                        if let Some(note) = upd.note.filter(|s| !s.trim().is_empty()) {
                            let _ = db
                                .create_task_note(CreateTaskNoteInput {
                                    task_public_id: target_id,
                                    author: harness_assignee_label(job.harness).to_string(),
                                    kind_code: Some(NoteKindCode::Reference),
                                    content: note,
                                })
                                .await?;
                        }
                        self.emit_task_event(target_id, job);
                    }
                }
                "note" => {
                    if let (Some(target_id), Some(note)) = (
                        self.resolve_target_task_id(db, job, &upd).await?,
                        upd.note.filter(|s| !s.trim().is_empty()),
                    ) {
                        let _ = db
                            .create_task_note(CreateTaskNoteInput {
                                task_public_id: target_id,
                                author: harness_assignee_label(job.harness).to_string(),
                                kind_code: Some(NoteKindCode::Context),
                                content: note,
                            })
                            .await?;
                        self.emit_task_event(target_id, job);
                    }
                }
                _ => {}
            }
        }

        Ok(())
    }

    async fn persist_deterministic_flash_lesson(
        &self,
        db: &ScopedDb,
        job: &TurnReviewJob,
        prior: &PendingBuildError,
        fix_summary: &str,
    ) -> Result<(), AgentError> {
        let title = format!("Resolved error in {}", prior.command_or_tool);
        let content = format!(
            "Encountered failure (`{}`) and fixed cleanly (`{}`).",
            prior.error_excerpt, fix_summary
        );
        let embedding = self.try_embed(&format!("{title}\n{content}")).await;
        let mut file_refs = prior.touched_paths.clone();
        for p in &job.changed_paths {
            if !file_refs.contains(p) {
                file_refs.push(p.clone());
            }
        }
        let out = db
            .create_team_lesson(CreateTeamLessonInput {
                scope_code: Some(ScopeCode::Team),
                domain_code: Some(DomainCode::Tpm),
                workspace_path: (!job.workspace_root.trim().is_empty())
                    .then(|| job.workspace_root.clone()),
                lesson_kind: Some(LessonKindCode::Debugging),
                title,
                content,
                tags: vec!["flash_lesson".to_string(), "build_fix".to_string()],
                file_refs,
                embedding,
                ..Default::default()
            })
            .await?;
        self.emit_memory_event(out.record.public_id, "team_lesson", job);
        Ok(())
    }

    async fn try_embed(&self, text: &str) -> Option<Vec<f32>> {
        let embedder = self.embedder.as_ref()?;
        match embedder.embed(text).await {
            Ok(v) => Some(v),
            Err(err) => {
                counter!("aa_agent_worker_embed_degraded_total").increment(1);
                tracing::warn!(error = %err, "background worker embedding unavailable; persisting FTS-only record");
                None
            }
        }
    }

    async fn ensure_workspace_board(
        &self,
        db: &ScopedDb,
        job: &TurnReviewJob,
    ) -> Result<Uuid, AgentError> {
        if let Some(id) = job.board_public_id {
            return Ok(id);
        }
        let boards = db.list_boards().await?;
        if let Some(found) = boards
            .iter()
            .find(|b| !job.workspace_root.is_empty() && b.workspace_path == job.workspace_root)
            .or_else(|| boards.first())
        {
            return Ok(found.public_id);
        }
        let name = std::path::Path::new(&job.workspace_root)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Workspace")
            .to_string();
        let created = db
            .create_board(CreateBoardInput {
                workspace_path: Some(job.workspace_root.clone()),
                name,
                ..Default::default()
            })
            .await?;
        Ok(created.public_id)
    }

    async fn list_open_board_tasks(&self, db: &ScopedDb, job: &TurnReviewJob) -> Vec<TaskRecord> {
        let board_id = if let Some(id) = job.board_public_id {
            Some(id)
        } else {
            db.list_boards()
                .await
                .ok()
                .and_then(|boards| {
                    boards.into_iter().find(|b| {
                        !job.workspace_root.is_empty() && b.workspace_path == job.workspace_root
                    })
                })
                .map(|b| b.public_id)
        };
        let Ok(tasks) = db
            .list_tasks(TaskFilter {
                board_public_id: board_id,
                ..Default::default()
            })
            .await
        else {
            return Vec::new();
        };
        tasks
            .into_iter()
            .filter(|t| {
                !matches!(
                    t.status_code,
                    TaskStatusCode::Done | TaskStatusCode::Cancelled
                )
            })
            .take(20)
            .collect()
    }

    async fn resolve_target_task_id(
        &self,
        db: &ScopedDb,
        job: &TurnReviewJob,
        upd: &LlmTaskUpdateItem,
    ) -> Result<Option<Uuid>, AgentError> {
        if let Some(raw_id) = upd.task_id.as_deref()
            && let Ok(parsed) = Uuid::parse_str(raw_id.trim())
        {
            return Ok(Some(parsed));
        }
        let needle = upd.title.trim().to_ascii_lowercase();
        if !needle.is_empty() {
            let open = self.list_open_board_tasks(db, job).await;
            if let Some(exact) = open
                .iter()
                .find(|t| t.title.trim().to_ascii_lowercase() == needle)
            {
                return Ok(Some(exact.public_id));
            }
            if let Some(partial) = open.iter().find(|t| {
                let title = t.title.trim().to_ascii_lowercase();
                title.contains(&needle) || needle.contains(&title)
            }) {
                return Ok(Some(partial.public_id));
            }
        }
        self.resolve_active_task_id(db, job).await
    }

    async fn resolve_active_task_id(
        &self,
        db: &ScopedDb,
        job: &TurnReviewJob,
    ) -> Result<Option<Uuid>, AgentError> {
        if let Some(id) = job.active_task_id {
            return Ok(Some(id));
        }
        let assignee = harness_assignee_label(job.harness).to_string();
        let tasks = db
            .list_tasks(TaskFilter {
                board_public_id: job.board_public_id,
                status_code: Some(TaskStatusCode::InProgress),
                assigned_to: Some(assignee),
                ..Default::default()
            })
            .await?;
        Ok(tasks.first().map(|t| t.public_id))
    }

    fn emit_memory_event(&self, memory_public_id: Uuid, kind: &str, job: &TurnReviewJob) {
        let _ = self.events_tx.send(WorkerEvent::MemoryMutated {
            tenant_public_id: job.scope.tenant_public_id,
            memory_public_id,
            memory_kind: kind.to_string(),
            workspace_root: job.workspace_root.clone(),
            pane_id: job.pane_id.clone(),
        });
    }

    fn emit_task_event(&self, task_public_id: Uuid, job: &TurnReviewJob) {
        let _ = self.events_tx.send(WorkerEvent::TaskMutated {
            tenant_public_id: job.scope.tenant_public_id,
            task_public_id,
            workspace_root: job.workspace_root.clone(),
            pane_id: job.pane_id.clone(),
        });
    }
}

async fn ensure_entity_uuid(
    db: &ScopedDb,
    entity_ids: &mut HashMap<String, Uuid>,
    workspace_root: &str,
    raw_name: &str,
    embedder: &Option<Arc<dyn EmbeddingProvider>>,
) -> Result<Option<Uuid>, AgentError> {
    if raw_name.is_empty() {
        return Ok(None);
    }
    let key = raw_name.to_ascii_lowercase();
    if let Some(existing) = entity_ids.get(&key) {
        return Ok(Some(*existing));
    }
    let embedding = match embedder {
        Some(emb) => emb.embed(raw_name).await.ok(),
        None => None,
    };
    let created = db
        .create_entity(CreateEntityInput {
            scope_code: Some(ScopeCode::Workspace),
            workspace_path: (!workspace_root.trim().is_empty()).then(|| workspace_root.to_string()),
            kind: "component".to_string(),
            name: raw_name.to_string(),
            summary: String::new(),
            embedding,
            ..Default::default()
        })
        .await?;
    entity_ids.insert(key, created.public_id);
    Ok(Some(created.public_id))
}

/// Maps a [`HarnessKind`] code to the canonical WebUI assignee label (`claude`, `agy`, `codex`, `opencode`, `orca`).
pub fn harness_assignee_label(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::ClaudeCode => "claude",
        HarnessKind::GeminiCli => "agy",
        HarnessKind::Codex => "codex",
        HarnessKind::OpenCode => "opencode",
        HarnessKind::Cursor
        | HarnessKind::Windsurf
        | HarnessKind::Zed
        | HarnessKind::VsCode
        | HarnessKind::GenericMcp => "orca",
    }
}

fn should_invoke_llm(job: &TurnReviewJob, has_flash: bool) -> bool {
    has_flash
        || job.user_prompt.trim().len() >= 16
        || job.assistant_or_tool_output.trim().len() >= 24
}

fn looks_like_build_or_test_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("error[e")
        || lower.contains("could not compile")
        || lower.contains("test result: failed")
        || lower.contains("panicked at")
        || lower.contains("assertionerror")
        || lower.contains("exited with status 1")
        || lower.contains("command failed")
        || lower.contains("build failed")
}

fn looks_like_build_or_test_success(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    (lower.contains("test result: ok")
        || lower.contains("finished `dev` profile")
        || lower.contains("finished `test` profile")
        || lower.contains("all tests passed")
        || lower.contains("0 failed"))
        && !looks_like_build_or_test_error(&lower)
}

fn truncate_line(raw: &str, max_chars: usize) -> String {
    let single = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.chars().count() <= max_chars {
        return single;
    }
    let prefix: String = single.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{prefix}...")
}

#[derive(Debug, Default, Deserialize)]
struct LlmExtractionPayload {
    #[serde(default)]
    preferences: Vec<LlmPrefItem>,
    #[serde(default)]
    facts: Vec<LlmFactItem>,
    #[serde(default)]
    dev_notes: Vec<LlmFactItem>,
    #[serde(default)]
    entities: Vec<LlmEntityItem>,
    #[serde(default)]
    relationships: Vec<LlmRelationshipItem>,
    #[serde(default)]
    flash_lessons: Vec<LlmLessonItem>,
    #[serde(default)]
    task_updates: Vec<LlmTaskUpdateItem>,
}

#[derive(Debug, Deserialize)]
struct LlmPrefItem {
    #[serde(default)]
    key: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LlmFactItem {
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct LlmEntityItem {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    summary: String,
}

#[derive(Debug, Deserialize)]
struct LlmRelationshipItem {
    #[serde(default)]
    from: String,
    #[serde(default)]
    relation: String,
    #[serde(default)]
    to: String,
}

#[derive(Debug, Deserialize)]
struct LlmLessonItem {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct LlmTaskUpdateItem {
    #[serde(default)]
    action: String,
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

fn parse_llm_extraction_json(raw: &str) -> Result<LlmExtractionPayload, AgentError> {
    let trimmed = raw.trim();
    let stripped = if let Some(rest) = trimmed.strip_prefix("```json") {
        rest.trim().strip_suffix("```").unwrap_or(rest).trim()
    } else if let Some(rest) = trimmed.strip_prefix("```") {
        rest.trim().strip_suffix("```").unwrap_or(rest).trim()
    } else {
        trimmed
    };
    let json_slice = if let (Some(start), Some(end)) = (stripped.find('{'), stripped.rfind('}')) {
        &stripped[start..=end]
    } else {
        stripped
    };

    serde_json::from_str::<LlmExtractionPayload>(json_slice).map_err(|err| AgentError::Decode {
        provider: "sidecar-llm".to_string(),
        message: format!("invalid extraction JSON: {err}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embedder::OllamaEmbedder;
    use crate::llm::OllamaLlm;
    use aa_db::{DbConfig, EMBEDDING_DIM, HybridRecallQuery, connect_pool};
    use aa_migration::Migrator;
    use aa_protocol::config::LlmProvider;
    use aa_protocol::flags::{FLAG_DISABLE_SIDECAR_LLM, FlagClientOptions, LicenseTier};
    use sea_orm::{ConnectionTrait, Statement, TransactionTrait};
    use sea_orm_migration::MigratorTrait;
    use std::path::PathBuf;
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn load_test_db_urls() -> (String, String) {
        let mut app_url = std::env::var("DATABASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let mut migrate_url = std::env::var("AA_MIGRATE_DATABASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());

        if app_url.is_none() || migrate_url.is_none() {
            let env_path = std::env::var_os("AA_DB_ENV_FILE")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|h| PathBuf::from(h).join(".config/agentic-assistant/db.env"))
                })
                .expect("HOME or AA_DB_ENV_FILE must be set for live Postgres tests");
            let contents = std::fs::read_to_string(&env_path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", env_path.display()));
            for line in contents.lines() {
                if let Some((k, v)) = line.trim().split_once('=') {
                    let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                    if k.trim() == "DATABASE_URL" && app_url.is_none() {
                        app_url = Some(val);
                    } else if k.trim() == "AA_MIGRATE_DATABASE_URL" && migrate_url.is_none() {
                        migrate_url = Some(val);
                    }
                }
            }
        }
        (
            app_url.expect("DATABASE_URL"),
            migrate_url.expect("AA_MIGRATE_DATABASE_URL"),
        )
    }

    async fn setup_test_scope() -> (DatabaseConnection, DatabaseConnection, ScopeContext) {
        let (app_url, migrate_url) = load_test_db_urls();
        let mig_db = connect_pool(&DbConfig::new(migrate_url)).await.unwrap();
        let tx = mig_db.begin().await.unwrap();
        tx.execute_unprepared("SELECT pg_advisory_xact_lock(8421001)")
            .await
            .unwrap();
        Migrator::up(&tx, None).await.unwrap();
        tx.commit().await.unwrap();

        let app_db = connect_pool(&DbConfig::new(app_url)).await.unwrap();
        let scope = ScopedDb::resolve_oidc_scope(
            &app_db,
            Uuid::new_v4(),
            "agent-worker-test",
            &["eng".to_string()],
            None,
            Some("Worker Tester"),
            true,
        )
        .await
        .unwrap();
        (app_db, mig_db, scope)
    }

    async fn cleanup_tenant(mig_db: &DatabaseConnection, tenant_id: i64) {
        let tx = mig_db.begin().await.unwrap();
        tx.execute_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT set_config('app.tenant_id', $1, true), set_config('app.can_admin_rules', 'true', true)",
            [tenant_id.to_string().into()],
        ))
        .await
        .unwrap();
        tx.execute_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "DELETE FROM tenants WHERE id = $1",
            [tenant_id.into()],
        ))
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sidecar_worker_extracts_directives_llm_memories_edges_flash_lessons_and_respects_kill_switch()
     {
        let (app_db, mig_db, scope) = setup_test_scope().await;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = MockServer::builder().listener(listener).start().await;

        let mut vec = vec![0.0_f32; EMBEDDING_DIM];
        vec[0] = 0.88;
        vec[1] = 0.12;

        Mock::given(method("POST"))
            .and(path("/api/embed"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "embeddings": [vec],
            })))
            .mount(&server)
            .await;

        let extraction_json = serde_json::json!({
            "preferences": [{
                "key": "tls.provider",
                "title": "Use aws-lc-rs TLS provider",
                "content": "Always configure rustls with aws-lc-rs and webpki-roots",
                "scope": "user"
            }],
            "facts": [{
                "title": "Sidecar gRPC port",
                "content": "Tonic gRPC listens on 127.0.0.1:50055",
                "scope": "workspace",
                "tags": ["grpc"]
            }],
            "entities": [
                {"kind": "service", "name": "aa-server", "summary": "Server daemon"},
                {"kind": "crate", "name": "aa-agent", "summary": "Sidecar intelligence"}
            ],
            "relationships": [
                {"from": "aa-server", "relation": "embeds_worker", "to": "aa-agent"}
            ],
            "flash_lessons": [{
                "kind": "debugging",
                "title": "Avoid unsafe set_var in edition 2024",
                "content": "Pass test env maps instead of calling std::env::set_var",
                "tags": ["rust", "tests"]
            }],
            "task_updates": [{
                "action": "create",
                "title": "Follow up on OTel metrics",
                "description": "Verify histogram emission",
                "status": "todo"
            }]
        })
        .to_string();

        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": { "role": "assistant", "content": extraction_json }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let llm_cfg = LlmConfig {
            enabled: true,
            provider: LlmProvider::Ollama,
            model: "gemma4:e4b".to_string(),
            base_url: Some(server.uri()),
            ..Default::default()
        };
        let embedder: Arc<dyn EmbeddingProvider> = Arc::new(
            OllamaEmbedder::new(Some(&server.uri()), None, Duration::from_secs(5)).unwrap(),
        );
        let llm: Arc<dyn SidecarLlm> = Arc::new(OllamaLlm::from_config(&llm_cfg).unwrap());
        let flags = Arc::new(
            FlagClient::new(FlagClientOptions {
                cache_path: None,
                ..Default::default()
            })
            .unwrap(),
        );

        let (handle, join) = SidecarWorker::spawn(
            app_db.clone(),
            llm_cfg,
            Arc::clone(&flags),
            Some(embedder),
            Some(llm),
            32,
        );

        let mut events_rx = handle.subscribe_events();

        // Turn 1: error turn (records pending error, LLM extracts structured data + inline directive)
        handle
            .try_enqueue(TurnReviewJob {
                scope: scope.clone(),
                modes: ModesConfig {
                    ea: true,
                    tpm: true,
                    dev: true,
                },
                workspace_root: "/tmp/ws-worker".to_string(),
                session_id: "sess-w1".to_string(),
                pane_id: "pane-w1".to_string(),
                harness: HarnessKind::ClaudeCode,
                user_prompt: "Run cargo test and remember [[EA: note | Decision | Use PgVector]]"
                    .to_string(),
                assistant_or_tool_output:
                    "error[E0133]: call to unsafe function std::env::set_var is unsafe".to_string(),
                tool_name: Some("Bash".to_string()),
                command_line: Some("cargo test".to_string()),
                changed_paths: vec!["server/crates/agent/src/worker.rs".to_string()],
                git_branch: Some("release/v0.1.X".to_string()),
                active_task_id: None,
                board_public_id: None,
                occurred_at_unix_ms: 1_733_770_000_000,
            })
            .unwrap();
        handle.flush().await.unwrap();

        // Now enable `disable-sidecar-llm` kill-switch -> Turn 2 MUST NOT invoke `/api/chat`!
        flags.override_state(
            HashMap::from([(FLAG_DISABLE_SIDECAR_LLM.to_string(), true)]),
            LicenseTier::Enterprise,
        );

        handle
            .try_enqueue(TurnReviewJob {
                scope: scope.clone(),
                modes: ModesConfig {
                    ea: true,
                    tpm: true,
                    dev: true,
                },
                workspace_root: "/tmp/ws-worker".to_string(),
                session_id: "sess-w1".to_string(),
                pane_id: "pane-w1".to_string(),
                harness: HarnessKind::ClaudeCode,
                user_prompt: "Fixed test env".to_string(),
                assistant_or_tool_output: "test result: ok. 12 passed; 0 failed".to_string(),
                tool_name: Some("Bash".to_string()),
                command_line: Some("cargo test".to_string()),
                changed_paths: vec!["server/crates/agent/src/worker.rs".to_string()],
                git_branch: Some("release/v0.1.X".to_string()),
                active_task_id: None,
                board_public_id: None,
                occurred_at_unix_ms: 1_733_770_005_000,
            })
            .unwrap();
        handle.flush().await.unwrap();

        // Verify persisted memories, graph edge, deterministic flash lesson, and Kanban task.
        let scoped_db = ScopedDb::new(app_db.clone(), scope.clone());
        let recalled = scoped_db
            .hybrid_recall(&HybridRecallQuery {
                query_text: "aws-lc-rs gRPC unsafe Resolved error aa-server".to_string(),
                modes: ModesConfig {
                    ea: true,
                    tpm: true,
                    dev: true,
                },
                max_graph_hops: 2,
                limit: 20,
                ..Default::default()
            })
            .await
            .unwrap();

        assert!(
            recalled
                .memories
                .iter()
                .any(|m| m.title == "Use aws-lc-rs TLS provider")
        );
        assert!(
            recalled
                .memories
                .iter()
                .any(|m| m.title == "Sidecar gRPC port")
        );
        assert!(
            recalled
                .memories
                .iter()
                .any(|m| m.title == "Avoid unsafe set_var in edition 2024")
        );
        assert!(
            recalled
                .memories
                .iter()
                .any(|m| m.title.contains("Resolved error in cargo test"))
        );
        let recalled_graph = scoped_db
            .hybrid_recall(&HybridRecallQuery {
                query_text: "aa-server".to_string(),
                modes: ModesConfig {
                    ea: true,
                    tpm: true,
                    dev: true,
                },
                max_graph_hops: 2,
                limit: 20,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            recalled_graph
                .graph_edges
                .iter()
                .any(|e| e.relation == "embeds_worker")
        );
        assert!(
            recalled
                .open_tasks
                .iter()
                .any(|t| t.title == "Follow up on OTel metrics")
        );

        let mut received_events = 0;
        while events_rx.try_recv().is_ok() {
            received_events += 1;
        }
        assert!(received_events >= 4);

        drop(handle);
        join.await.unwrap();
        cleanup_tenant(&mig_db, scope.tenant_id).await;
    }

    #[tokio::test]
    async fn sidecar_updates_existing_task_status_from_hook_turn() {
        let (app_db, mig_db, scope) = setup_test_scope().await;

        let scoped_db = ScopedDb::new(app_db.clone(), scope.clone());
        let board = scoped_db
            .create_board(CreateBoardInput {
                workspace_path: Some("/tmp/ws-status".to_string()),
                name: "ws-status".to_string(),
                ..Default::default()
            })
            .await
            .unwrap();
        let existing_task = scoped_db
            .create_task(CreateTaskInput {
                board_public_id: board.public_id,
                title: "Wire OAuth callback".to_string(),
                status_code: Some(TaskStatusCode::Todo),
                domain_code: Some(DomainCode::Tpm),
                ..Default::default()
            })
            .await
            .unwrap();

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": {
                    "role": "assistant",
                    "content": serde_json::json!({
                        "preferences": [],
                        "facts": [],
                        "dev_notes": [],
                        "entities": [],
                        "relationships": [],
                        "flash_lessons": [],
                        "task_updates": [{
                            "action": "update",
                            "title": "Wire OAuth callback",
                            "status": "in_review",
                            "note": "Ready for PR review"
                        }]
                    }).to_string()
                }
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let llm_cfg = LlmConfig {
            enabled: true,
            provider: LlmProvider::Ollama,
            model: "gemma4:e4b".to_string(),
            base_url: Some(mock_server.uri()),
            timeout_ms: 5_000,
            ..Default::default()
        };
        let llm: Arc<dyn SidecarLlm> = Arc::new(OllamaLlm::from_config(&llm_cfg).unwrap());
        let flags = Arc::new(FlagClient::new(FlagClientOptions::default()).unwrap());

        let (handle, join) =
            SidecarWorker::spawn(app_db.clone(), llm_cfg, flags, None, Some(llm), 16);

        handle
            .try_enqueue(TurnReviewJob {
                scope: scope.clone(),
                modes: ModesConfig {
                    ea: false,
                    tpm: true,
                    dev: false,
                },
                workspace_root: "/tmp/ws-status".to_string(),
                session_id: "sess-status".to_string(),
                pane_id: "pane-status".to_string(),
                harness: HarnessKind::ClaudeCode,
                user_prompt: "Finished wiring OAuth callback, ready for review".to_string(),
                assistant_or_tool_output: "Opened PR for OAuth callback".to_string(),
                tool_name: None,
                command_line: None,
                changed_paths: vec![],
                git_branch: None,
                active_task_id: None,
                board_public_id: Some(board.public_id),
                occurred_at_unix_ms: 1_733_770_010_000,
            })
            .unwrap();
        handle.flush().await.unwrap();

        let tasks = scoped_db
            .list_tasks(TaskFilter {
                board_public_id: Some(board.public_id),
                ..Default::default()
            })
            .await
            .unwrap();
        let updated = tasks
            .iter()
            .find(|t| t.public_id == existing_task.public_id)
            .expect("existing task should still exist");
        assert_eq!(updated.status_code, TaskStatusCode::InReview);

        drop(handle);
        join.await.unwrap();
        cleanup_tenant(&mig_db, scope.tenant_id).await;
    }
}
