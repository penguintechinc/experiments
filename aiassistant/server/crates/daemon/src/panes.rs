//! Cross-pane live activity tracking, collision radar, and once-per-turn `Stop`-hook state.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use aa_db::TaskRecord;
use aa_guardrails::{FileCollision, check_file_collisions};
use aa_protocol::enums::{DomainCode, HarnessKind, RecordStatus};
use aa_protocol::proto;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::events::now_unix_ms;

const MAX_PANE_ENTRIES: usize = 1024;
const MAX_PANE_PATHS: usize = 64;
const MAX_STOP_NAG_ENTRIES: usize = 4096;

/// Input update describing one observed pane/agent activity event.
#[derive(Debug, Clone)]
pub struct RecordPaneActivityInput {
    /// Owning tenant identifier.
    pub tenant_id: String,
    /// Owning team identifier.
    pub team_id: String,
    /// Workspace root path for emitted `PaneActivity`.
    pub workspace_id: String,
    /// Pane or editor instance identifier (for example `ORCA_PANE_KEY`).
    pub pane_id: String,
    /// Session identifier inside that pane.
    pub session_id: String,
    /// Calling harness kind.
    pub harness: HarnessKind,
    /// Activity category (`tool_use`, `prompt`, `session_start`, `stop`, etc.).
    pub activity_kind: String,
    /// Short summary of active work.
    pub summary: String,
    /// Currently active file path if known.
    pub active_file_path: Option<String>,
    /// Tool name involved in the event if applicable.
    pub tool_name: Option<String>,
    /// Active git branch if discovered.
    pub git_branch: Option<String>,
    /// Paths touched in this event or accumulated in the pane.
    pub touched_paths: Vec<String>,
}

/// Snapshot returned by `/api/v1/panes` and gRPC `HandleHook` `peer_activities`.
#[derive(Debug, Clone)]
pub struct PaneSnapshot {
    /// Deterministic activity record UUID.
    pub id: Uuid,
    /// Owning tenant identifier.
    pub tenant_id: String,
    /// Owning team identifier.
    pub team_id: String,
    /// Associated workspace root path.
    pub workspace_id: String,
    /// Pane identifier.
    pub pane_id: String,
    /// Active session identifier.
    pub session_id: String,
    /// Harness kind.
    pub harness: HarnessKind,
    /// Normalized activity kind string.
    pub activity_kind: String,
    /// Short activity summary.
    pub summary: String,
    /// Active file path if available.
    pub active_file_path: Option<String>,
    /// Tool name if available.
    pub tool_name: Option<String>,
    /// Active git branch if available.
    pub git_branch: Option<String>,
    /// Recent touched file paths.
    pub touched_paths: Vec<String>,
    /// Unix timestamp in milliseconds of the last update.
    pub occurred_at_unix_ms: i64,
    /// RFC-3339 formatted timestamp of the last update.
    pub occurred_at_rfc3339: String,
}

impl PaneSnapshot {
    /// Converts this pane snapshot into the protobuf `PaneActivity` message.
    pub fn to_proto(&self, workspace_id_override: &str) -> proto::PaneActivity {
        let workspace_id = if workspace_id_override.trim().is_empty() {
            self.workspace_id.clone()
        } else {
            workspace_id_override.to_string()
        };
        proto::PaneActivity {
            id: self.id.to_string(),
            tenant_id: self.tenant_id.clone(),
            team_id: self.team_id.clone(),
            workspace_id,
            session_id: self.session_id.clone(),
            pane_id: self.pane_id.clone(),
            user_id: String::new(),
            harness_kind: self.harness.as_i32(),
            domain_code: DomainCode::Tpm.as_i32(),
            activity_kind: self.activity_kind.clone(),
            summary: self.summary.clone(),
            active_file_path: self.active_file_path.clone().unwrap_or_default(),
            tool_name: self.tool_name.clone().unwrap_or_default(),
            git_branch: self.git_branch.clone().unwrap_or_default(),
            touched_paths: self.touched_paths.clone(),
            status_code: RecordStatus::Active.as_i32(),
            occurred_at_unix_ms: self.occurred_at_unix_ms,
        }
    }
}

/// Outcome returned when recording an activity event and inspecting cross-pane overlap.
#[derive(Debug, Clone)]
pub struct PaneRadarOutcome {
    /// Other active panes in the same tenant/team sharing overlapping files or active work.
    pub peer_activities: Vec<PaneSnapshot>,
    /// Structured collision warnings produced by `aa_guardrails::check_file_collisions`.
    pub collisions: Vec<FileCollision>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PaneKey {
    tenant_id: String,
    team_id: String,
    pane_id: String,
}

/// Thread-safe in-memory tracker for cross-pane activity radar across workspaces and harnesses.
pub struct PaneTracker {
    stale_ms: i64,
    entries: Mutex<HashMap<PaneKey, PaneSnapshot>>,
}

impl PaneTracker {
    /// Creates a new pane tracker pruning entries older than `peer_stale_seconds`.
    pub fn new(peer_stale_seconds: u64) -> Self {
        Self {
            stale_ms: (peer_stale_seconds.max(1) as i64).saturating_mul(1000),
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Records a pane update, prunes stale entries, and computes overlapping peer activities.
    pub fn record_and_inspect(
        &self,
        input: RecordPaneActivityInput,
        open_tasks: &[TaskRecord],
    ) -> PaneRadarOutcome {
        let now_ms = now_unix_ms();
        let now_rfc3339 = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string());

        let incoming_paths = dedup_paths(&input.touched_paths, input.active_file_path.as_deref());
        let key = PaneKey {
            tenant_id: input.tenant_id.clone(),
            team_id: input.team_id.clone(),
            pane_id: input.pane_id.clone(),
        };

        let mut peer_snapshots = Vec::new();

        if let Ok(mut guard) = self.entries.lock() {
            prune_stale_locked(&mut guard, now_ms, self.stale_ms);

            if !input.pane_id.trim().is_empty() {
                let updated = match guard.get(&key) {
                    Some(prev) => {
                        let mut merged_paths = prev.touched_paths.clone();
                        for path in &incoming_paths {
                            if !merged_paths.iter().any(|existing| existing == path) {
                                merged_paths.push(path.clone());
                            }
                        }
                        if merged_paths.len() > MAX_PANE_PATHS {
                            let drain_to = merged_paths.len() - MAX_PANE_PATHS;
                            merged_paths.drain(0..drain_to);
                        }
                        PaneSnapshot {
                            id: prev.id,
                            tenant_id: input.tenant_id.clone(),
                            team_id: input.team_id.clone(),
                            workspace_id: if input.workspace_id.trim().is_empty() {
                                prev.workspace_id.clone()
                            } else {
                                input.workspace_id.clone()
                            },
                            pane_id: input.pane_id.clone(),
                            session_id: input.session_id.clone(),
                            harness: input.harness,
                            activity_kind: input.activity_kind.clone(),
                            summary: if input.summary.trim().is_empty() {
                                prev.summary.clone()
                            } else {
                                input.summary.clone()
                            },
                            active_file_path: input
                                .active_file_path
                                .clone()
                                .or_else(|| prev.active_file_path.clone()),
                            tool_name: input.tool_name.clone().or_else(|| prev.tool_name.clone()),
                            git_branch: input
                                .git_branch
                                .clone()
                                .or_else(|| prev.git_branch.clone()),
                            touched_paths: merged_paths,
                            occurred_at_unix_ms: now_ms,
                            occurred_at_rfc3339: now_rfc3339,
                        }
                    }
                    None => PaneSnapshot {
                        id: Uuid::new_v4(),
                        tenant_id: input.tenant_id.clone(),
                        team_id: input.team_id.clone(),
                        workspace_id: input.workspace_id.clone(),
                        pane_id: input.pane_id.clone(),
                        session_id: input.session_id.clone(),
                        harness: input.harness,
                        activity_kind: input.activity_kind.clone(),
                        summary: input.summary.clone(),
                        active_file_path: input.active_file_path.clone(),
                        tool_name: input.tool_name.clone(),
                        git_branch: input.git_branch.clone(),
                        touched_paths: incoming_paths.clone(),
                        occurred_at_unix_ms: now_ms,
                        occurred_at_rfc3339: now_rfc3339,
                    },
                };
                guard.insert(key, updated);
            }

            let candidate_set: HashSet<&str> = incoming_paths.iter().map(String::as_str).collect();
            for entry in guard.values() {
                if entry.tenant_id != input.tenant_id || entry.team_id != input.team_id {
                    continue;
                }
                if !input.workspace_id.trim().is_empty() && entry.workspace_id != input.workspace_id
                {
                    continue;
                }
                if !input.pane_id.is_empty() && entry.pane_id == input.pane_id {
                    continue;
                }
                if !input.session_id.is_empty() && entry.session_id == input.session_id {
                    continue;
                }
                let overlaps = entry
                    .touched_paths
                    .iter()
                    .any(|path| candidate_set.contains(path.as_str()));
                let active_prompt = matches!(
                    entry.activity_kind.as_str(),
                    "prompt"
                        | "userpromptsubmit"
                        | "user_prompt_submit"
                        | "preinvocation"
                        | "pre_invocation"
                        | "postinvocation"
                        | "post_invocation"
                        | "tool_use"
                        | "pretooluse"
                        | "pre_tool_use"
                        | "posttooluse"
                        | "post_tool_use"
                );
                if overlaps || active_prompt {
                    peer_snapshots.push(entry.clone());
                }
            }
        }

        let proto_peers: Vec<proto::PaneActivity> = peer_snapshots
            .iter()
            .map(|p| p.to_proto(&input.workspace_id))
            .collect();
        let collisions = check_file_collisions(
            &incoming_paths,
            (!input.pane_id.is_empty()).then_some(input.pane_id.as_str()),
            (!input.session_id.is_empty()).then_some(input.session_id.as_str()),
            &proto_peers,
            open_tasks,
        );

        peer_snapshots.sort_by_key(|a| std::cmp::Reverse(a.occurred_at_unix_ms));
        PaneRadarOutcome {
            peer_activities: peer_snapshots,
            collisions,
        }
    }

    /// Lists all active non-stale pane snapshots visible within the given tenant and optional team.
    pub fn list_active(&self, tenant_id: &str, team_id: Option<&str>) -> Vec<PaneSnapshot> {
        let now_ms = now_unix_ms();
        let mut items = Vec::new();
        if let Ok(mut guard) = self.entries.lock() {
            prune_stale_locked(&mut guard, now_ms, self.stale_ms);
            for entry in guard.values() {
                if tenant_id != "system" && entry.tenant_id != tenant_id {
                    continue;
                }
                if let Some(team) = team_id
                    && !team.is_empty()
                    && entry.team_id != team
                {
                    continue;
                }
                items.push(entry.clone());
            }
        }
        items.sort_by_key(|a| std::cmp::Reverse(a.occurred_at_unix_ms));
        items
    }
}

fn prune_stale_locked(map: &mut HashMap<PaneKey, PaneSnapshot>, now_ms: i64, stale_ms: i64) {
    map.retain(|_, val| now_ms.saturating_sub(val.occurred_at_unix_ms) <= stale_ms);
    if map.len() > MAX_PANE_ENTRIES {
        let mut ordered: Vec<(PaneKey, i64)> = map
            .iter()
            .map(|(k, v)| (k.clone(), v.occurred_at_unix_ms))
            .collect();
        ordered.sort_by_key(|(_, ts)| *ts);
        let remove_count = map.len() - MAX_PANE_ENTRIES;
        for (key, _) in ordered.into_iter().take(remove_count) {
            map.remove(&key);
        }
    }
}

fn dedup_paths(paths: &[String], active_file: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    for path in paths {
        let trimmed = path.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    if let Some(active) = active_file {
        let trimmed = active.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct StopTurnKey {
    tenant_id: String,
    session_id: String,
    turn_id: String,
}

#[derive(Debug, Default)]
struct StopNagState {
    nagged: HashSet<StopTurnKey>,
    order: VecDeque<StopTurnKey>,
    latest_turn: HashMap<(String, String), String>,
}

/// Tracks `(session_id, turn_id)` pairs that already emitted a `Stop`-hook nag block.
pub struct StopNagTracker {
    state: Mutex<StopNagState>,
}

impl StopNagTracker {
    /// Creates an empty once-per-turn `Stop`-hook tracker.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(StopNagState::default()),
        }
    }

    /// Records the active `turn_id` observed on `UserPromptSubmit` or non-stop hooks.
    pub fn record_turn(&self, tenant_id: &str, session_id: &str, turn_id: &str) {
        let tid = turn_id.trim();
        if session_id.trim().is_empty() || tid.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.state.lock() {
            guard.latest_turn.insert(
                (tenant_id.to_string(), session_id.to_string()),
                tid.to_string(),
            );
        }
    }

    /// Returns `true` on the first `Stop` in `(tenant, session, turn_id)` and `false` thereafter.
    pub fn claim_first_nag(&self, tenant_id: &str, session_id: &str, turn_id: &str) -> bool {
        let Ok(mut guard) = self.state.lock() else {
            return false;
        };

        let resolved_turn = if !turn_id.trim().is_empty() {
            turn_id.trim().to_string()
        } else {
            guard
                .latest_turn
                .get(&(tenant_id.to_string(), session_id.to_string()))
                .cloned()
                .unwrap_or_else(|| "default".to_string())
        };

        let key = StopTurnKey {
            tenant_id: tenant_id.to_string(),
            session_id: session_id.to_string(),
            turn_id: resolved_turn,
        };

        if guard.nagged.contains(&key) {
            return false;
        }

        while guard.order.len() >= MAX_STOP_NAG_ENTRIES {
            if let Some(old) = guard.order.pop_front() {
                guard.nagged.remove(&old);
            }
        }
        guard.nagged.insert(key.clone());
        guard.order.push_back(key);
        true
    }
}

impl Default for StopNagTracker {
    fn default() -> Self {
        Self::new()
    }
}

const MAX_SUBAGENT_ENTRIES: usize = 512;
const MAX_SUBAGENT_ACTIONS: usize = 16;
const MAX_SUBAGENT_FILES: usize = 32;
const SUBAGENT_STALE_IN_FLIGHT_MS: i64 = 30_000;
const SUBAGENT_STALE_IDLE_MS: i64 = 60_000;

/// Lifecycle state of a tracked subagent under a parent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentStatus {
    /// Subagent is actively executing tools or prompts.
    Running,
    /// Subagent exited cleanly via `SubagentStop`.
    Completed,
    /// Subagent stopped sending heartbeats mid-tool or without `SubagentStop`.
    CrashedOrStalled,
}

/// Input describing one observed subagent hook event.
#[derive(Debug, Clone)]
pub struct RecordSubagentEventInput {
    /// Owning tenant identifier.
    pub tenant_id: String,
    /// Parent session identifier that spawned this subagent.
    pub parent_session_id: String,
    /// Subagent identifier (`agent_id` / `subagent_id`).
    pub agent_id: String,
    /// Optional subagent role/type (`Codebase Researcher`, `Explore`, etc.).
    pub agent_type: String,
    /// Normalized lowercase hook event name (`subagentstart`, `pretooluse`, `posttooluse`, `subagentstop`).
    pub hook_lower: String,
    /// Short description of the action/tool/command/prompt.
    pub action_summary: String,
    /// Any file paths touched by this event.
    pub touched_paths: Vec<String>,
    /// Optional Auto-Kanban task UUID linked to this subagent session.
    pub auto_task_id: Option<Uuid>,
    /// Event timestamp in unix milliseconds (0 = now).
    pub now_ms: i64,
}

/// Report surfaced to the parent session (and persisted as a handoff on stop/crash).
#[derive(Debug, Clone)]
pub struct SubagentReport {
    /// Subagent identifier.
    pub agent_id: String,
    /// Subagent role/type label.
    pub agent_type: String,
    /// Current status (`Completed`, `CrashedOrStalled`, or `Running`).
    pub status: SubagentStatus,
    /// Initial task prompt/summary captured on `SubagentStart`.
    pub task_summary: String,
    /// Deduplicated list of files touched by this subagent.
    pub touched_files: Vec<String>,
    /// Completed tool/action breadcrumbs (most recent last).
    pub completed_actions: Vec<String>,
    /// Exact action that was in-flight when the subagent stopped responding (if any).
    pub in_flight_action: Option<String>,
    /// Final summary reported on `SubagentStop` (if clean exit).
    pub stop_summary: String,
    /// Linked Auto-Kanban task UUID if one was created for this subagent.
    pub auto_task_id: Option<Uuid>,
    /// `true` the first time this subagent finishes or is detected crashed/stalled so the daemon persists a DB handoff.
    pub needs_handoff_persist: bool,
}

#[derive(Debug, Clone)]
struct SubagentRecord {
    tenant_id: String,
    parent_session_id: String,
    agent_id: String,
    agent_type: String,
    status: SubagentStatus,
    task_summary: String,
    touched_files: Vec<String>,
    completed_actions: VecDeque<String>,
    in_flight_action: Option<String>,
    stop_summary: String,
    auto_task_id: Option<Uuid>,
    last_seen_ms: i64,
    revision: u64,
    last_reported_revision: u64,
    handoff_persisted: bool,
}

impl SubagentRecord {
    fn to_report(&self, needs_handoff_persist: bool) -> SubagentReport {
        SubagentReport {
            agent_id: self.agent_id.clone(),
            agent_type: self.agent_type.clone(),
            status: self.status,
            task_summary: self.task_summary.clone(),
            touched_files: self.touched_files.clone(),
            completed_actions: self.completed_actions.iter().cloned().collect(),
            in_flight_action: self.in_flight_action.clone(),
            stop_summary: self.stop_summary.clone(),
            auto_task_id: self.auto_task_id,
            needs_handoff_persist,
        }
    }
}

/// Tracks live subagent breadcrumbs, detects crashed/stalled subagents mid-tool,
/// and surfaces structured Done vs Interrupted/Undone reports to parent sessions.
pub struct SubagentTracker {
    entries: Mutex<HashMap<(String, String, String), SubagentRecord>>,
}

impl SubagentTracker {
    /// Creates an empty [`SubagentTracker`].
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Records a subagent lifecycle or tool event into the breadcrumb ledger.
    pub fn record_event(&self, input: RecordSubagentEventInput) -> Option<SubagentReport> {
        let parent_sid = input.parent_session_id.trim();
        let agent_id = input.agent_id.trim();
        if parent_sid.is_empty() || agent_id.is_empty() {
            return None;
        }
        let now_ms = if input.now_ms > 0 {
            input.now_ms
        } else {
            now_unix_ms()
        };
        let Ok(mut guard) = self.entries.lock() else {
            return None;
        };

        if guard.len() >= MAX_SUBAGENT_ENTRIES
            && let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, rec)| rec.last_seen_ms)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest_key);
        }

        let key = (
            input.tenant_id.clone(),
            parent_sid.to_string(),
            agent_id.to_string(),
        );
        let rec = guard.entry(key).or_insert_with(|| SubagentRecord {
            tenant_id: input.tenant_id.clone(),
            parent_session_id: parent_sid.to_string(),
            agent_id: agent_id.to_string(),
            agent_type: if input.agent_type.trim().is_empty() {
                "subagent".to_string()
            } else {
                input.agent_type.trim().to_string()
            },
            status: SubagentStatus::Running,
            task_summary: String::new(),
            touched_files: Vec::new(),
            completed_actions: VecDeque::new(),
            in_flight_action: None,
            stop_summary: String::new(),
            auto_task_id: input.auto_task_id,
            last_seen_ms: now_ms,
            revision: 0,
            last_reported_revision: 0,
            handoff_persisted: false,
        });

        if !input.agent_type.trim().is_empty() {
            rec.agent_type = input.agent_type.trim().to_string();
        }
        if input.auto_task_id.is_some() {
            rec.auto_task_id = input.auto_task_id;
        }
        for path in input.touched_paths {
            let trimmed = path.trim();
            if !trimmed.is_empty()
                && !rec.touched_files.iter().any(|p| p == trimmed)
                && rec.touched_files.len() < MAX_SUBAGENT_FILES
            {
                rec.touched_files.push(trimmed.to_string());
            }
        }
        rec.last_seen_ms = now_ms;

        let action = input.action_summary.trim().to_string();
        match input.hook_lower.as_str() {
            "subagentstart" | "subagent_start" | "sessionstart" | "session_start" => {
                rec.status = SubagentStatus::Running;
                rec.in_flight_action = None;
                rec.handoff_persisted = false;
                if !action.is_empty() {
                    rec.task_summary = action;
                }
            }
            "pretooluse" | "pre_tool_use" => {
                rec.status = SubagentStatus::Running;
                if !action.is_empty() {
                    rec.in_flight_action = Some(action);
                }
            }
            "preinvocation" | "pre_invocation" => {
                if rec.status != SubagentStatus::Running {
                    rec.handoff_persisted = false;
                }
                rec.status = SubagentStatus::Running;
                if !action.is_empty() {
                    if rec.task_summary.is_empty() {
                        rec.task_summary = action.clone();
                    }
                    rec.in_flight_action = Some(action);
                }
            }
            "posttooluse" | "post_tool_use" => {
                rec.status = SubagentStatus::Running;
                let completed = if !action.is_empty() {
                    action
                } else {
                    rec.in_flight_action.take().unwrap_or_default()
                };
                rec.in_flight_action = None;
                if !completed.is_empty() {
                    if rec.completed_actions.len() >= MAX_SUBAGENT_ACTIONS {
                        rec.completed_actions.pop_front();
                    }
                    rec.completed_actions.push_back(completed);
                }
            }
            "postinvocation" | "post_invocation" => {
                rec.status = SubagentStatus::Running;
                let completed = if !action.is_empty() {
                    action
                } else {
                    rec.in_flight_action.take().unwrap_or_default()
                };
                rec.in_flight_action = None;
                if !completed.is_empty() {
                    rec.stop_summary = completed.clone();
                    if rec.completed_actions.len() >= MAX_SUBAGENT_ACTIONS {
                        rec.completed_actions.pop_front();
                    }
                    rec.completed_actions.push_back(completed);
                }
            }
            "subagentstop" | "subagent_stop" | "stop" => {
                rec.status = SubagentStatus::Completed;
                rec.in_flight_action = None;
                if !action.is_empty() {
                    rec.stop_summary = action;
                }
            }
            _ => {}
        }

        rec.revision = rec.revision.saturating_add(1);
        let needs_handoff = rec.status == SubagentStatus::Completed && !rec.handoff_persisted;
        if needs_handoff {
            rec.handoff_persisted = true;
        }
        Some(rec.to_report(needs_handoff))
    }

    /// Collects completed or crashed/stalled subagent reports for `parent_session_id`
    /// that haven't yet been delivered to the parent at their latest revision.
    pub fn collect_parent_reports(
        &self,
        tenant_id: &str,
        parent_session_id: &str,
        now_ms_override: Option<i64>,
    ) -> Vec<SubagentReport> {
        let parent_sid = parent_session_id.trim();
        if parent_sid.is_empty() {
            return Vec::new();
        }
        let now_ms = now_ms_override.unwrap_or_else(now_unix_ms);
        let Ok(mut guard) = self.entries.lock() else {
            return Vec::new();
        };

        let mut reports = Vec::new();
        for rec in guard.values_mut() {
            if rec.tenant_id != tenant_id || rec.parent_session_id != parent_sid {
                continue;
            }
            let elapsed_ms = now_ms.saturating_sub(rec.last_seen_ms);
            if rec.status == SubagentStatus::Running {
                let stalled_mid_tool =
                    rec.in_flight_action.is_some() && elapsed_ms >= SUBAGENT_STALE_IN_FLIGHT_MS;
                let stalled_idle = elapsed_ms >= SUBAGENT_STALE_IDLE_MS;
                if stalled_mid_tool || stalled_idle {
                    rec.status = SubagentStatus::CrashedOrStalled;
                    rec.revision = rec.revision.saturating_add(1);
                }
            }

            let is_terminal = matches!(
                rec.status,
                SubagentStatus::Completed | SubagentStatus::CrashedOrStalled
            );
            if is_terminal && rec.revision > rec.last_reported_revision {
                let needs_handoff = !rec.handoff_persisted;
                if needs_handoff {
                    rec.handoff_persisted = true;
                }
                rec.last_reported_revision = rec.revision;
                reports.push(rec.to_report(needs_handoff));
            }
        }
        reports
    }
}

impl Default for SubagentTracker {
    fn default() -> Self {
        Self::new()
    }
}

/// Renders subagent progress and crash-recovery breadcrumbs for parent `<assistant_context>`.
pub fn format_subagent_reports_block(reports: &[SubagentReport]) -> String {
    if reports.is_empty() {
        return String::new();
    }
    let mut lines = vec!["Subagent Progress / Crash Recovery:".to_string()];
    for rep in reports.iter().take(6) {
        let tag = match rep.status {
            SubagentStatus::Completed => "COMPLETED",
            SubagentStatus::CrashedOrStalled => "DIED/STALLED",
            SubagentStatus::Running => "RUNNING",
        };
        lines.push(format!("- [{tag}] {} ({})", rep.agent_type, rep.agent_id));
        if !rep.completed_actions.is_empty() {
            let recent: Vec<&str> = rep
                .completed_actions
                .iter()
                .rev()
                .take(5)
                .rev()
                .map(String::as_str)
                .collect();
            lines.push(format!(
                "  Done ({} action(s)): {}",
                rep.completed_actions.len(),
                recent.join(" -> ")
            ));
        } else {
            lines.push("  Done: 0 completed tool actions".to_string());
        }
        if !rep.touched_files.is_empty() {
            let files: Vec<&str> = rep
                .touched_files
                .iter()
                .take(8)
                .map(String::as_str)
                .collect();
            lines.push(format!("  Touched files: {}", files.join(", ")));
        }
        if let Some(ref in_flight) = rep.in_flight_action {
            lines.push(format!(
                "  Interrupted / Likely Undone (in-flight when stopped): {in_flight}"
            ));
        } else if rep.status == SubagentStatus::CrashedOrStalled {
            lines.push(
                "  Interrupted / Likely Undone: subagent stopped responding before SubagentStop"
                    .to_string(),
            );
        } else if !rep.stop_summary.is_empty() {
            lines.push(format!("  Summary: {}", rep.stop_summary));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_tracker_detects_mid_tool_crash_and_reports_done_vs_undone() {
        let tracker = SubagentTracker::new();
        tracker.record_event(RecordSubagentEventInput {
            tenant_id: "t1".into(),
            parent_session_id: "parent-1".into(),
            agent_id: "sub-42".into(),
            agent_type: "Developer".into(),
            hook_lower: "subagentstart".into(),
            action_summary: "Implement SQLite FTS5".into(),
            touched_paths: vec![],
            auto_task_id: None,
            now_ms: 1_000,
        });
        tracker.record_event(RecordSubagentEventInput {
            tenant_id: "t1".into(),
            parent_session_id: "parent-1".into(),
            agent_id: "sub-42".into(),
            agent_type: "Developer".into(),
            hook_lower: "posttooluse".into(),
            action_summary: "Edit src/sqlite_vec.rs".into(),
            touched_paths: vec!["src/sqlite_vec.rs".into()],
            auto_task_id: None,
            now_ms: 2_000,
        });
        // Subagent starts cargo test and dies before PostToolUse / SubagentStop
        tracker.record_event(RecordSubagentEventInput {
            tenant_id: "t1".into(),
            parent_session_id: "parent-1".into(),
            agent_id: "sub-42".into(),
            agent_type: "Developer".into(),
            hook_lower: "pretooluse".into(),
            action_summary: "Bash: cargo test --workspace".into(),
            touched_paths: vec![],
            auto_task_id: None,
            now_ms: 3_000,
        });

        // 10s later -> still considered running (no false crash)
        assert!(
            tracker
                .collect_parent_reports("t1", "parent-1", Some(13_000))
                .is_empty()
        );

        // 35s later -> detected as DIED/STALLED mid-tool!
        let reports = tracker.collect_parent_reports("t1", "parent-1", Some(38_000));
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].status, SubagentStatus::CrashedOrStalled);
        assert!(reports[0].needs_handoff_persist);
        assert_eq!(reports[0].touched_files, vec!["src/sqlite_vec.rs"]);
        assert_eq!(
            reports[0].in_flight_action.as_deref(),
            Some("Bash: cargo test --workspace")
        );

        let block = format_subagent_reports_block(&reports);
        assert!(block.contains("[DIED/STALLED] Developer (sub-42)"));
        assert!(block.contains("Edit src/sqlite_vec.rs"));
        assert!(block.contains("Bash: cargo test --workspace"));

        // Second poll does not duplicate already-reported crash
        assert!(
            tracker
                .collect_parent_reports("t1", "parent-1", Some(40_000))
                .is_empty()
        );
    }

    #[test]
    fn pane_tracker_treats_pre_and_post_invocation_as_active_peers() {
        let tracker = PaneTracker::new(60);
        let _ = tracker.record_and_inspect(
            RecordPaneActivityInput {
                tenant_id: "t1".into(),
                team_id: "default".into(),
                workspace_id: "/ws".into(),
                pane_id: "pane::subagent::w1".into(),
                session_id: "w1".into(),
                harness: HarnessKind::GeminiCli,
                activity_kind: "preinvocation".into(),
                summary: "Audit auth".into(),
                active_file_path: None,
                tool_name: None,
                git_branch: None,
                touched_paths: vec![],
            },
            &[],
        );
        let out = tracker.record_and_inspect(
            RecordPaneActivityInput {
                tenant_id: "t1".into(),
                team_id: "default".into(),
                workspace_id: "/ws".into(),
                pane_id: "pane".into(),
                session_id: "coord".into(),
                harness: HarnessKind::GeminiCli,
                activity_kind: "postinvocation".into(),
                summary: "Coordinating".into(),
                active_file_path: None,
                tool_name: None,
                git_branch: None,
                touched_paths: vec![],
            },
            &[],
        );
        assert!(
            out.peer_activities
                .iter()
                .any(|p| p.pane_id == "pane::subagent::w1")
        );
    }

    #[test]
    fn subagent_tracker_resets_handoff_on_swarm_worker_wakeup_and_keeps_postinvocation_summary() {
        let tracker = SubagentTracker::new();
        // Turn 1
        tracker.record_event(RecordSubagentEventInput {
            tenant_id: "t1".into(),
            parent_session_id: "coord".into(),
            agent_id: "w1".into(),
            agent_type: "worker".into(),
            hook_lower: "preinvocation".into(),
            action_summary: "Initial brief".into(),
            touched_paths: vec![],
            auto_task_id: None,
            now_ms: 1_000,
        });
        tracker.record_event(RecordSubagentEventInput {
            tenant_id: "t1".into(),
            parent_session_id: "coord".into(),
            agent_id: "w1".into(),
            agent_type: "worker".into(),
            hook_lower: "postinvocation".into(),
            action_summary: "Turn 1 result".into(),
            touched_paths: vec!["src/a.rs".into()],
            auto_task_id: None,
            now_ms: 2_000,
        });
        let stop1 = tracker
            .record_event(RecordSubagentEventInput {
                tenant_id: "t1".into(),
                parent_session_id: "coord".into(),
                agent_id: "w1".into(),
                agent_type: "worker".into(),
                hook_lower: "stop".into(),
                action_summary: String::new(),
                touched_paths: vec![],
                auto_task_id: None,
                now_ms: 3_000,
            })
            .unwrap();
        assert!(stop1.needs_handoff_persist);
        assert_eq!(stop1.stop_summary, "Turn 1 result");
        let rep1 = tracker.collect_parent_reports("t1", "coord", Some(4_000));
        assert_eq!(rep1.len(), 1);
        assert_eq!(rep1[0].stop_summary, "Turn 1 result");

        // Turn 2 wakeup from board message
        tracker.record_event(RecordSubagentEventInput {
            tenant_id: "t1".into(),
            parent_session_id: "coord".into(),
            agent_id: "w1".into(),
            agent_type: "worker".into(),
            hook_lower: "preinvocation".into(),
            action_summary: "Follow-up task".into(),
            touched_paths: vec![],
            auto_task_id: None,
            now_ms: 5_000,
        });
        tracker.record_event(RecordSubagentEventInput {
            tenant_id: "t1".into(),
            parent_session_id: "coord".into(),
            agent_id: "w1".into(),
            agent_type: "worker".into(),
            hook_lower: "postinvocation".into(),
            action_summary: "Turn 2 result".into(),
            touched_paths: vec!["src/b.rs".into()],
            auto_task_id: None,
            now_ms: 6_000,
        });
        let stop2 = tracker
            .record_event(RecordSubagentEventInput {
                tenant_id: "t1".into(),
                parent_session_id: "coord".into(),
                agent_id: "w1".into(),
                agent_type: "worker".into(),
                hook_lower: "stop".into(),
                action_summary: String::new(),
                touched_paths: vec![],
                auto_task_id: None,
                now_ms: 7_000,
            })
            .unwrap();
        assert!(stop2.needs_handoff_persist);
        assert_eq!(stop2.stop_summary, "Turn 2 result");
        let rep2 = tracker.collect_parent_reports("t1", "coord", Some(8_000));
        assert_eq!(rep2.len(), 1);
        assert_eq!(rep2[0].stop_summary, "Turn 2 result");
    }

    #[test]
    fn pane_tracker_isolates_different_repositories() {
        let tracker = PaneTracker::new(60);
        let _ = tracker.record_and_inspect(
            RecordPaneActivityInput {
                tenant_id: "t1".into(),
                team_id: "default".into(),
                workspace_id: "/repo-a".into(),
                pane_id: "pane-a".into(),
                session_id: "sess-a".into(),
                harness: HarnessKind::GeminiCli,
                activity_kind: "posttooluse".into(),
                summary: "Edited secret.rs".into(),
                active_file_path: Some("src/secret.rs".into()),
                tool_name: Some("Edit".into()),
                git_branch: None,
                touched_paths: vec!["src/secret.rs".into()],
            },
            &[],
        );
        let out_b = tracker.record_and_inspect(
            RecordPaneActivityInput {
                tenant_id: "t1".into(),
                team_id: "default".into(),
                workspace_id: "/repo-b".into(),
                pane_id: "pane-b".into(),
                session_id: "sess-b".into(),
                harness: HarnessKind::GeminiCli,
                activity_kind: "preinvocation".into(),
                summary: "Working in repo-b".into(),
                active_file_path: Some("src/secret.rs".into()),
                tool_name: None,
                git_branch: None,
                touched_paths: vec!["src/secret.rs".into()],
            },
            &[],
        );
        assert!(
            out_b.peer_activities.is_empty(),
            "repo-b must not see repo-a peer activity"
        );
        assert!(
            out_b.collisions.is_empty(),
            "repo-b must not collide with repo-a file paths"
        );
    }
}
