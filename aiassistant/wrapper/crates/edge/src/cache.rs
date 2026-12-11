//! L1 Edge Cache backed by `Arc<tokio::sync::RwLock<EdgeSnapshot>>` and an
//! atomic `generation` counter synchronized from `GetEdgeSnapshot` and `SubscribeEvents`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use aa_protocol::enums::{RecordStatus, TaskStatusCode};
use aa_protocol::proto::{
    AssistantEvent, Diagnostic, DocWatch, GetEdgeSnapshotResponse, HandoffRecord, MemoryRecord,
    PaneActivity, RuleRecord, SkillPackage, TaskRecord, assistant_event,
};
use tokio::sync::RwLock;

use crate::matcher::LocalRuleMatcher;

const MAX_RECENT_ACTIVITIES: usize = 64;
const MAX_PINNED_MEMORIES: usize = 256;
const MAX_DIAGNOSTICS: usize = 128;

/// Immutable point-in-time snapshot held in the L1 [`EdgeCache`].
#[derive(Debug, Clone)]
pub struct EdgeSnapshot {
    /// Monotonic local generation counter bumped on every snapshot or event update.
    pub generation: u64,
    /// Server-side generation counter reported in `GetEdgeSnapshotResponse`.
    pub server_generation: u64,
    /// Timestamp of the last snapshot synchronization in Unix milliseconds.
    pub snapshot_unix_ms: i64,
    /// Independent Executive Assistant mode toggle.
    pub ea_enabled: bool,
    /// Independent Technical Program Manager mode toggle.
    pub tpm_enabled: bool,
    /// Active workspace/team governance rules.
    pub rules: Vec<RuleRecord>,
    /// Active documentation watches.
    pub doc_watches: Vec<DocWatch>,
    /// Recent cross-pane activities across concurrent harnesses.
    pub recent_activities: Vec<PaneActivity>,
    /// Pinned and recent high-signal memories & lessons.
    pub pinned_memories: Vec<MemoryRecord>,
    /// Active distilled skill packages.
    pub active_packages: Vec<SkillPackage>,
    /// Active context handoffs.
    pub active_handoffs: Vec<HandoffRecord>,
    /// Open Kanban tasks.
    pub open_tasks: Vec<TaskRecord>,
    /// Active diagnostics.
    pub active_diagnostics: Vec<Diagnostic>,
    /// Pre-compiled `<3ms` rule & doc-watch matcher matching `rules` and `doc_watches`.
    pub matcher: Arc<LocalRuleMatcher>,
}

impl Default for EdgeSnapshot {
    fn default() -> Self {
        Self {
            generation: 0,
            server_generation: 0,
            snapshot_unix_ms: 0,
            ea_enabled: true,
            tpm_enabled: true,
            rules: Vec::new(),
            doc_watches: Vec::new(),
            recent_activities: Vec::new(),
            pinned_memories: Vec::new(),
            active_packages: Vec::new(),
            active_handoffs: Vec::new(),
            open_tasks: Vec::new(),
            active_diagnostics: Vec::new(),
            matcher: Arc::new(LocalRuleMatcher::default()),
        }
    }
}

/// Thread-safe L1 edge cache storing synchronized server state and compiled
/// matchers for low-latency offline-resilient hook, MCP, and LSP evaluation.
#[derive(Debug)]
pub struct EdgeCache {
    generation: AtomicU64,
    server_connected: AtomicBool,
    ea_enabled: AtomicBool,
    tpm_enabled: AtomicBool,
    snapshot: RwLock<EdgeSnapshot>,
}

impl Default for EdgeCache {
    fn default() -> Self {
        Self::new(true, true)
    }
}

impl EdgeCache {
    /// Creates an empty [`EdgeCache`] initialized with default EA/TPM mode toggles.
    pub fn new(ea_enabled: bool, tpm_enabled: bool) -> Self {
        let initial = EdgeSnapshot {
            ea_enabled,
            tpm_enabled,
            ..Default::default()
        };
        Self {
            generation: AtomicU64::new(0),
            server_connected: AtomicBool::new(false),
            ea_enabled: AtomicBool::new(ea_enabled),
            tpm_enabled: AtomicBool::new(tpm_enabled),
            snapshot: RwLock::new(initial),
        }
    }

    /// Returns the current atomic local cache generation counter.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Returns `true` when the background connection to `aa-server` is currently healthy.
    pub fn is_server_connected(&self) -> bool {
        self.server_connected.load(Ordering::Acquire)
    }

    /// Updates the server connectivity indicator.
    pub fn set_server_connected(&self, connected: bool) {
        self.server_connected.store(connected, Ordering::Release);
    }

    /// Returns `(ea_enabled, tpm_enabled)` using atomic loads with zero lock contention.
    pub fn modes(&self) -> (bool, bool) {
        (
            self.ea_enabled.load(Ordering::Acquire),
            self.tpm_enabled.load(Ordering::Acquire),
        )
    }

    /// Updates independent EA and TPM mode toggles atomically and bumps generation.
    pub async fn set_modes(&self, ea: Option<bool>, tpm: Option<bool>) -> (bool, bool) {
        let mut guard = self.snapshot.write().await;
        if let Some(val) = ea {
            self.ea_enabled.store(val, Ordering::Release);
            guard.ea_enabled = val;
        }
        if let Some(val) = tpm {
            self.tpm_enabled.store(val, Ordering::Release);
            guard.tpm_enabled = val;
        }
        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        guard.generation = next_gen;
        (guard.ea_enabled, guard.tpm_enabled)
    }

    /// Returns a cloned copy of the current [`EdgeSnapshot`].
    pub async fn snapshot(&self) -> EdgeSnapshot {
        self.snapshot.read().await.clone()
    }

    /// Returns an `Arc` handle to the current compiled [`LocalRuleMatcher`].
    pub async fn matcher(&self) -> Arc<LocalRuleMatcher> {
        Arc::clone(&self.snapshot.read().await.matcher)
    }

    /// Replaces the L1 cache contents from an authoritative [`GetEdgeSnapshotResponse`],
    /// recompiling the `<3ms` rule matcher outside the write lock so readers never stall.
    pub async fn apply_snapshot(&self, resp: GetEdgeSnapshotResponse) -> u64 {
        let next_gen = self.generation.load(Ordering::Acquire) + 1;
        let compiled_matcher = Arc::new(LocalRuleMatcher::compile_resilient(
            next_gen,
            resp.rules.clone(),
            resp.doc_watches.clone(),
        ));

        let mut guard = self.snapshot.write().await;
        let final_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        guard.generation = final_gen;
        guard.server_generation = resp.generation;
        guard.snapshot_unix_ms = resp.snapshot_unix_ms;
        guard.rules = resp.rules;
        guard.doc_watches = resp.doc_watches;
        guard.recent_activities = resp.recent_activities;
        guard.pinned_memories = resp.pinned_memories;
        guard.active_packages = resp.active_packages;
        guard.active_handoffs = resp.active_handoffs;
        guard.open_tasks = resp.open_tasks;
        guard.active_diagnostics = resp.active_diagnostics;
        guard.matcher = compiled_matcher;
        self.server_connected.store(true, Ordering::Release);
        final_gen
    }

    /// Applies an incremental [`AssistantEvent`] streamed from `SubscribeEvents`.
    pub async fn apply_event(&self, event: AssistantEvent) -> u64 {
        let Some(payload) = event.payload else {
            return self.generation();
        };

        let mut recompile_rules = None;
        {
            let mut guard = self.snapshot.write().await;
            match payload {
                assistant_event::Payload::PaneActivity(act) => {
                    upsert_by_id(
                        &mut guard.recent_activities,
                        act,
                        |a| a.id.as_str(),
                        |a| a.pane_id.as_str(),
                    );
                    if guard.recent_activities.len() > MAX_RECENT_ACTIVITIES {
                        guard.recent_activities.truncate(MAX_RECENT_ACTIVITIES);
                    }
                }
                assistant_event::Payload::Diagnostic(diag) => {
                    upsert_exact_id(&mut guard.active_diagnostics, diag, |d| d.id.as_str());
                    if guard.active_diagnostics.len() > MAX_DIAGNOSTICS {
                        guard.active_diagnostics.truncate(MAX_DIAGNOSTICS);
                    }
                }
                assistant_event::Payload::DocWatchHit(hit) => {
                    for w in &mut guard.doc_watches {
                        if w.id == hit.watch_id {
                            w.is_stale = hit.is_stale;
                        }
                    }
                }
                assistant_event::Payload::RuleUpdated(rule) => {
                    if rule.status_code == RecordStatus::Deleted.as_i32()
                        || rule.status_code == RecordStatus::Archived.as_i32()
                    {
                        guard.rules.retain(|r| r.id != rule.id);
                    } else {
                        upsert_exact_id(&mut guard.rules, rule, |r| r.id.as_str());
                    }
                    recompile_rules = Some((guard.rules.clone(), guard.doc_watches.clone()));
                }
                assistant_event::Payload::ProposalUpdated(_proposal) => {}
                assistant_event::Payload::MemoryUpdated(mem) => {
                    if mem.status_code == RecordStatus::Deleted.as_i32()
                        || mem.status_code == RecordStatus::Archived.as_i32()
                    {
                        guard.pinned_memories.retain(|m| m.id != mem.id);
                    } else {
                        upsert_exact_id(&mut guard.pinned_memories, mem, |m| m.id.as_str());
                        if guard.pinned_memories.len() > MAX_PINNED_MEMORIES {
                            guard.pinned_memories.truncate(MAX_PINNED_MEMORIES);
                        }
                    }
                }
                assistant_event::Payload::PackageUpdated(pkg) => {
                    upsert_exact_id(&mut guard.active_packages, pkg, |p| p.id.as_str());
                }
                assistant_event::Payload::HandoffCreated(handoff) => {
                    upsert_exact_id(&mut guard.active_handoffs, handoff, |h| h.id.as_str());
                }
                assistant_event::Payload::TaskUpdated(task) => {
                    let is_closed = TaskStatusCode::try_from(task.task_status).is_ok_and(|s| {
                        matches!(s, TaskStatusCode::Done | TaskStatusCode::Cancelled)
                    });
                    if is_closed {
                        guard.open_tasks.retain(|t| t.id != task.id);
                    } else {
                        upsert_exact_id(&mut guard.open_tasks, task, |t| t.id.as_str());
                    }
                }
            }
            let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
            guard.generation = next_gen;
        }

        if let Some((rules, doc_watches)) = recompile_rules {
            let compiled_gen = self.generation.load(Ordering::Acquire) + 1;
            let matcher = Arc::new(LocalRuleMatcher::compile_resilient(
                compiled_gen,
                rules,
                doc_watches,
            ));
            let mut guard = self.snapshot.write().await;
            let final_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
            guard.generation = final_gen;
            guard.matcher = matcher;
            return final_gen;
        }

        self.generation()
    }

    /// Inserts or updates a local [`PaneActivity`] immediately so concurrent panes see
    /// activity on the local workstation even before server round-trip completes.
    pub async fn record_local_activity(&self, activity: PaneActivity) {
        let mut guard = self.snapshot.write().await;
        upsert_by_id(
            &mut guard.recent_activities,
            activity,
            |a| a.id.as_str(),
            |a| a.pane_id.as_str(),
        );
        if guard.recent_activities.len() > MAX_RECENT_ACTIVITIES {
            guard.recent_activities.truncate(MAX_RECENT_ACTIVITIES);
        }
        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        guard.generation = next_gen;
    }

    /// Inserts a locally created handoff into the L1 cache so sibling sessions on the
    /// same host see it immediately even while `aa-server` is offline.
    pub async fn record_local_handoff(&self, handoff: HandoffRecord) {
        let mut guard = self.snapshot.write().await;
        upsert_exact_id(&mut guard.active_handoffs, handoff, |h| h.id.as_str());
        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        guard.generation = next_gen;
    }

    /// Inserts or updates a local memory record in L1 cache (for immediate offline recall).
    pub async fn record_local_memory(&self, memory: MemoryRecord) {
        let mut guard = self.snapshot.write().await;
        upsert_exact_id(&mut guard.pinned_memories, memory, |m| m.id.as_str());
        if guard.pinned_memories.len() > MAX_PINNED_MEMORIES {
            guard.pinned_memories.truncate(MAX_PINNED_MEMORIES);
        }
        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        guard.generation = next_gen;
    }
}

fn upsert_exact_id<T, F: Fn(&T) -> &str>(items: &mut Vec<T>, item: T, get_id: F) {
    let id = get_id(&item);
    if !id.is_empty()
        && let Some(pos) = items.iter().position(|existing| get_id(existing) == id)
    {
        items[pos] = item;
        return;
    }
    items.insert(0, item);
}

fn upsert_by_id<T, FId: Fn(&T) -> &str, FAlt: Fn(&T) -> &str>(
    items: &mut Vec<T>,
    item: T,
    get_id: FId,
    get_alt: FAlt,
) {
    let id = get_id(&item);
    let alt = get_alt(&item);
    if let Some(pos) = items.iter().position(|existing| {
        (!id.is_empty() && get_id(existing) == id) || (!alt.is_empty() && get_alt(existing) == alt)
    }) {
        items[pos] = item;
        return;
    }
    items.insert(0, item);
}
