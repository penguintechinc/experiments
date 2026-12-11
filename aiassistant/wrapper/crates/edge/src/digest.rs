//! Per-`(harness, session_id)` session digest tracking for delta memory/context
//! injection, compaction resets, touched-file anchors, and deferred warnings.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};

use aa_protocol::proto::MemoryRecord;
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;

use crate::dto::MemoryJson;

#[derive(Debug, Default)]
struct SessionEntry {
    seen_records: HashMap<String, i64>,
    last_context_digest: Option<String>,
    pending_warnings: Vec<String>,
    touched_files: BTreeSet<String>,
}

/// Tracks already-injected memory records, context digests, touched files, and
/// queued post-invocation warnings per `(harness, session_id)` tuple.
#[derive(Debug, Default)]
pub struct SessionDigestTracker {
    generation: AtomicU64,
    sessions: RwLock<HashMap<(String, String), SessionEntry>>,
}

impl SessionDigestTracker {
    /// Creates an empty [`SessionDigestTracker`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the monotonic state mutation generation counter.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Filters `memories` to only items whose `(id, updated_at_unix_ms)` version has
    /// not yet been injected into `(harness, session_id)`, updating tracked state.
    pub async fn filter_delta_memories(
        &self,
        harness: &str,
        session_id: &str,
        memories: Vec<MemoryRecord>,
    ) -> Vec<MemoryRecord> {
        let key = session_key(harness, session_id);
        let mut guard = self.sessions.write().await;
        let entry = guard.entry(key).or_default();

        let mut delta = Vec::new();
        for mem in memories {
            let stamp = record_stamp(&mem.id, mem.updated_at_unix_ms, &mem.title, &mem.content);
            let record_key = if mem.id.trim().is_empty() {
                format!("anon:{stamp}")
            } else {
                mem.id.clone()
            };
            match entry.seen_records.get(&record_key) {
                Some(&prev) if prev == stamp => {}
                _ => {
                    entry.seen_records.insert(record_key, stamp);
                    delta.push(mem);
                }
            }
        }
        if !delta.is_empty() {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
        delta
    }

    /// Filters JSON memories in-place using the same `(id, updated_at_unix_ms)` tracking.
    pub async fn filter_delta_memory_json(
        &self,
        harness: &str,
        session_id: &str,
        memories: Vec<MemoryJson>,
    ) -> Vec<MemoryJson> {
        let key = session_key(harness, session_id);
        let mut guard = self.sessions.write().await;
        let entry = guard.entry(key).or_default();

        let mut delta = Vec::new();
        for mem in memories {
            let stamp = record_stamp(&mem.id, mem.updated_at_unix_ms, &mem.title, &mem.content);
            let record_key = if mem.id.trim().is_empty() {
                format!("anon:{stamp}")
            } else {
                mem.id.clone()
            };
            match entry.seen_records.get(&record_key) {
                Some(&prev) if prev == stamp => {}
                _ => {
                    entry.seen_records.insert(record_key, stamp);
                    delta.push(mem);
                }
            }
        }
        if !delta.is_empty() {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
        delta
    }

    /// Returns `true` when `context` differs from the previously injected digest
    /// for `(harness, session_id)`, recording the new digest if changed.
    pub async fn should_inject_context(
        &self,
        harness: &str,
        session_id: &str,
        context: &str,
    ) -> bool {
        let trimmed = context.trim();
        if trimmed.is_empty() {
            return false;
        }
        let digest = sha256_hex(trimmed.as_bytes());
        let key = session_key(harness, session_id);
        let mut guard = self.sessions.write().await;
        let entry = guard.entry(key).or_default();
        if entry.last_context_digest.as_deref() == Some(digest.as_str()) {
            return false;
        }
        entry.last_context_digest = Some(digest);
        self.generation.fetch_add(1, Ordering::AcqRel);
        true
    }

    /// Clears injected record digests and context hashes for `(harness, session_id)`
    /// cleanly on `PreCompact` or `PostCompact` so post-compaction turns re-inject
    /// essential memories and preferences.
    pub async fn clear_session_digests(&self, harness: &str, session_id: &str) {
        let key = session_key(harness, session_id);
        let mut guard = self.sessions.write().await;
        if let Some(entry) = guard.get_mut(&key) {
            entry.seen_records.clear();
            entry.last_context_digest = None;
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Records touched workspace file paths for `(harness, session_id)` so compaction
    /// `<state_anchor>` blocks preserve active file working sets.
    pub async fn record_touched_files(&self, harness: &str, session_id: &str, paths: &[String]) {
        if paths.is_empty() {
            return;
        }
        let key = session_key(harness, session_id);
        let mut guard = self.sessions.write().await;
        let entry = guard.entry(key).or_default();
        for p in paths {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                entry.touched_files.insert(trimmed.to_string());
            }
        }
    }

    /// Returns a snapshot of touched workspace files for `(harness, session_id)`.
    pub async fn touched_files(&self, harness: &str, session_id: &str) -> BTreeSet<String> {
        let key = session_key(harness, session_id);
        let guard = self.sessions.read().await;
        guard
            .get(&key)
            .map(|e| e.touched_files.clone())
            .unwrap_or_default()
    }

    /// Queues warnings (such as Antigravity `PreToolUse` rule/collision notices) to be
    /// surfaced on the next `PostInvocation` hook call for the same session.
    pub async fn queue_warnings(&self, harness: &str, session_id: &str, warnings: Vec<String>) {
        if warnings.is_empty() {
            return;
        }
        let key = session_key(harness, session_id);
        let mut guard = self.sessions.write().await;
        let entry = guard.entry(key).or_default();
        for w in warnings {
            let trimmed = w.trim();
            if !trimmed.is_empty() && !entry.pending_warnings.iter().any(|x| x == trimmed) {
                entry.pending_warnings.push(trimmed.to_string());
            }
        }
    }

    /// Drains all queued session warnings and returns them in insertion order.
    pub async fn drain_warnings(&self, harness: &str, session_id: &str) -> Vec<String> {
        let key = session_key(harness, session_id);
        let mut guard = self.sessions.write().await;
        guard
            .get_mut(&key)
            .map(|e| std::mem::take(&mut e.pending_warnings))
            .unwrap_or_default()
    }
}

fn session_key(harness: &str, session_id: &str) -> (String, String) {
    let h = harness.trim().to_ascii_lowercase();
    let s = session_id.trim();
    (
        if h.is_empty() {
            "generic".to_string()
        } else {
            h
        },
        if s.is_empty() {
            "default".to_string()
        } else {
            s.to_string()
        },
    )
}

fn record_stamp(_id: &str, updated_at_unix_ms: i64, title: &str, content: &str) -> i64 {
    if updated_at_unix_ms > 0 {
        return updated_at_unix_ms;
    }
    let mut hasher = Sha256::new();
    hasher.update(title.as_bytes());
    hasher.update(b"\x00");
    hasher.update(content.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    let raw = i64::from_le_bytes(bytes);
    if raw <= 0 {
        raw.wrapping_abs().saturating_add(1)
    } else {
        raw
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}
