//! Write-behind `0600` JSONL offline spool at `$XDG_STATE_HOME/agentic-assistant/spool.jsonl`
//! buffering write mutations while `aa-server` is unreachable and flushing on reconnect.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use aa_protocol::enums::HarnessKind;
use metrics::counter;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::client::ServerGrpcClient;
use crate::dto::{
    CreateHandoffHttpRequest, HookHttpRequest, Mem0CompatHttpRequest, ModesUpdateRequest,
    UniversalActionHttpRequest, now_unix_ms,
};
use crate::error::EdgeError;
use crate::paths::{open_private_append, write_private_atomic};

/// Individual write-behind operation serialized as a single JSONL line in `spool.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpoolPayload {
    /// Queued lifecycle hook event (`PostToolUse`, `Stop`, `SessionStart`, `UserPromptSubmit`).
    Hook(HookHttpRequest),
    /// Queued mutating universal action (`create`, `update`, `delete`, `claim`, `complete`).
    UniversalAction(UniversalActionHttpRequest),
    /// Queued cross-pane handoff creation.
    CreateHandoff(CreateHandoffHttpRequest),
    /// Queued Mem0 compatibility write (`add`, `update`, `delete`).
    Mem0Compat(Mem0CompatHttpRequest),
    /// Queued EA/TPM mode toggle update.
    ModesUpdate(ModesUpdateRequest),
}

/// Persisted offline spool envelope written to `spool.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpoolEntry {
    /// Unique spool entry UUID.
    pub id: String,
    /// Enqueue timestamp in Unix milliseconds.
    pub queued_at_unix_ms: i64,
    /// Queued mutation payload.
    pub payload: SpoolPayload,
}

impl SpoolEntry {
    /// Constructs a new [`SpoolEntry`] stamped at the current UTC timestamp.
    pub fn new(payload: SpoolPayload) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            queued_at_unix_ms: now_unix_ms(),
            payload,
        }
    }
}

/// Summary produced after flushing `spool.jsonl` against `aa-server`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpoolFlushReport {
    /// Number of spooled entries delivered or retired cleanly.
    pub flushed: usize,
    /// Number of entries still remaining in the spool after stopping on transport error.
    pub remaining: usize,
}

/// Async-safe `0600` JSONL offline write-behind spool manager.
#[derive(Debug)]
pub struct OfflineSpool {
    path: PathBuf,
    io_lock: Mutex<()>,
    pending: AtomicUsize,
}

impl OfflineSpool {
    /// Opens or initializes an [`OfflineSpool`] backed by `path` and counts any
    /// pre-existing pending entries from prior runs.
    pub fn new(path: PathBuf) -> Result<Self, EdgeError> {
        let initial_count = count_lines_if_exists(&path)?;
        Ok(Self {
            path,
            io_lock: Mutex::new(()),
            pending: AtomicUsize::new(initial_count),
        })
    }

    /// Returns the path of the underlying `spool.jsonl` file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the number of queued entries currently pending flush.
    pub fn pending_count(&self) -> usize {
        self.pending.load(Ordering::Acquire)
    }

    /// Appends `payload` atomically as one JSONL line with `0600` file permissions.
    pub async fn enqueue(&self, payload: SpoolPayload) -> Result<SpoolEntry, EdgeError> {
        let entry = SpoolEntry::new(payload);
        let line = serde_json::to_string(&entry)?;
        let _guard = self.io_lock.lock().await;

        let mut file = open_private_append(&self.path)?;
        writeln!(file, "{line}")?;
        file.sync_all()?;
        let new_count = count_lines_locked(&self.path)?;
        self.pending.store(new_count, Ordering::Release);
        counter!("aa_edge_spool_enqueued_total").increment(1);
        Ok(entry)
    }

    /// Reads all queued entries currently persisted in `spool.jsonl`.
    pub async fn read_all(&self) -> Result<Vec<SpoolEntry>, EdgeError> {
        let _guard = self.io_lock.lock().await;
        read_entries_locked(&self.path)
    }

    /// Flushes queued mutations sequentially to `aa-server`, preserving any
    /// undelivered suffix atomically on `spool.jsonl` if the connection drops mid-flush.
    pub async fn flush(
        &self,
        client: &ServerGrpcClient,
        default_harness: HarnessKind,
    ) -> Result<SpoolFlushReport, EdgeError> {
        let entries = {
            let _guard = self.io_lock.lock().await;
            let loaded = read_entries_locked(&self.path)?;
            if loaded.is_empty() {
                self.pending.store(0, Ordering::Release);
                return Ok(SpoolFlushReport::default());
            }
            loaded
        };

        let mut flushed_count = 0_usize;
        let mut first_unflushed = entries.len();
        let timeout = Some(Duration::from_secs(5));

        for (idx, entry) in entries.iter().enumerate() {
            let send_res = match &entry.payload {
                SpoolPayload::Hook(req) => client
                    .handle_hook(req.into_proto(default_harness), timeout)
                    .await
                    .map(|_| ()),
                SpoolPayload::UniversalAction(req) => client
                    .universal_action(req.into_proto(default_harness), timeout)
                    .await
                    .map(|_| ()),
                SpoolPayload::CreateHandoff(req) => client
                    .create_handoff(req.into_proto(default_harness), timeout)
                    .await
                    .map(|_| ()),
                SpoolPayload::Mem0Compat(req) => client
                    .mem0_compat(req.into_proto(default_harness), timeout)
                    .await
                    .map(|_| ()),
                SpoolPayload::ModesUpdate(req) => {
                    let mut action = UniversalActionHttpRequest {
                        resource: "status".to_string(),
                        verb: "update".to_string(),
                        ..Default::default()
                    };
                    if let Some(ea) = req.ea_enabled {
                        action
                            .attributes
                            .insert("ea_enabled".to_string(), ea.to_string());
                    }
                    if let Some(tpm) = req.tpm_enabled {
                        action
                            .attributes
                            .insert("tpm_enabled".to_string(), tpm.to_string());
                    }
                    client
                        .universal_action(action.into_proto(default_harness), timeout)
                        .await
                        .map(|_| ())
                }
            };

            match send_res {
                Ok(()) => {
                    flushed_count += 1;
                    counter!("aa_edge_spool_flushed_total").increment(1);
                }
                Err(err) if err.is_unavailable() => {
                    first_unflushed = idx;
                    tracing::debug!(error = %err, entry_id = %entry.id, "pausing spool flush; server unavailable");
                    break;
                }
                Err(err) => {
                    // Application-level rejection (e.g. invalid args): drop poison entry loudly
                    // rather than permanently wedging subsequent queued writes.
                    tracing::warn!(error = %err, entry_id = %entry.id, "retiring rejected spool entry");
                    flushed_count += 1;
                }
            }
        }

        if flushed_count == 0 {
            return Ok(SpoolFlushReport {
                flushed: 0,
                remaining: entries.len(),
            });
        }

        let remaining_slice = &entries[first_unflushed..];
        let mut encoded = String::new();
        for rem in remaining_slice {
            encoded.push_str(&serde_json::to_string(rem)?);
            encoded.push('\n');
        }

        let _guard = self.io_lock.lock().await;
        // Re-read in case concurrent writers appended while we were flushing without holding io_lock.
        let current_disk = read_entries_locked(&self.path)?;
        let mut tail_entries: Vec<SpoolEntry> = remaining_slice.to_vec();
        if current_disk.len() > entries.len() {
            tail_entries.extend(current_disk.into_iter().skip(entries.len()));
        }
        let mut final_buf = String::new();
        for item in &tail_entries {
            final_buf.push_str(&serde_json::to_string(item)?);
            final_buf.push('\n');
        }
        write_private_atomic(&self.path, final_buf.as_bytes())?;
        self.pending.store(tail_entries.len(), Ordering::Release);

        Ok(SpoolFlushReport {
            flushed: flushed_count,
            remaining: tail_entries.len(),
        })
    }
}

fn count_lines_if_exists(path: &Path) -> Result<usize, EdgeError> {
    if !path.exists() {
        return Ok(0);
    }
    count_lines_locked(path)
}

fn count_lines_locked(path: &Path) -> Result<usize, EdgeError> {
    Ok(read_entries_locked(path)?.len())
}

fn read_entries_locked(path: &Path) -> Result<Vec<SpoolEntry>, EdgeError> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };
    let reader = BufReader::new(file);
    let mut entries = Vec::new();
    for (line_no, line_res) in reader.lines().enumerate() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<SpoolEntry>(trimmed) {
            Ok(entry) => entries.push(entry),
            Err(err) => {
                tracing::warn!(
                    line = line_no + 1,
                    error = %err,
                    "ignoring malformed JSONL line in edge offline spool"
                );
            }
        }
    }
    Ok(entries)
}
