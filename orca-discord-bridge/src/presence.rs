use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

const DISCORD_MAX_FIELD_LEN: usize = 128;

/// Errors produced by the Discord Rich Presence transport.
#[derive(Debug, Error)]
pub enum PresenceError {
    #[error("discord IPC socket not found")]
    SocketNotFound,
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("presence transport error: {0}")]
    Transport(String),
}

/// Active Orca session metadata used to build Discord Rich Presence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceState {
    pub workspace: String,
    pub agent: String,
    pub model: String,
    pub started_at_unix: u64,
    pub status_note: Option<String>,
}

impl PresenceState {
    /// Create a new [`PresenceState`] anchored at the current Unix timestamp.
    pub fn new(
        workspace: impl Into<String>,
        agent: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let started_at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self {
            workspace: workspace.into(),
            agent: agent.into(),
            model: model.into(),
            started_at_unix,
            status_note: None,
        }
    }

    /// Attach an optional short status note (e.g. "Reviewing PR #42").
    pub fn with_status_note(mut self, note: impl Into<String>) -> Self {
        self.status_note = Some(note.into());
        self
    }

    /// Compute elapsed seconds relative to `now_unix`.
    pub fn elapsed_secs(&self, now_unix: u64) -> u64 {
        now_unix.saturating_sub(self.started_at_unix)
    }
}

/// Discord Rich Presence timestamps block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceTimestamps {
    pub start: u64,
}

/// Discord Rich Presence assets block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceAssets {
    pub large_image: String,
    pub large_text: String,
    pub small_image: String,
    pub small_text: String,
}

/// Serializable Discord Rich Presence activity payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordActivityPayload {
    pub details: String,
    pub state: String,
    pub timestamps: PresenceTimestamps,
    pub assets: PresenceAssets,
}

/// Builds Discord Rich Presence payloads from [`PresenceState`].
pub struct PresenceBuilder;

impl PresenceBuilder {
    /// Convert an Orca [`PresenceState`] into a [`DiscordActivityPayload`].
    pub fn build(state: &PresenceState) -> DiscordActivityPayload {
        let details_raw = match &state.status_note {
            Some(note) if !note.trim().is_empty() => {
                format!("Workspace: {} — {}", state.workspace, note.trim())
            }
            _ => format!("Workspace: {}", state.workspace),
        };
        let state_raw = format!("Agent: {} ({})", state.agent, state.model);

        DiscordActivityPayload {
            details: truncate_field(&details_raw, DISCORD_MAX_FIELD_LEN),
            state: truncate_field(&state_raw, DISCORD_MAX_FIELD_LEN),
            timestamps: PresenceTimestamps {
                start: state.started_at_unix,
            },
            assets: PresenceAssets {
                large_image: "orca-logo".to_string(),
                large_text: truncate_field(
                    &format!("Orca — {}", state.workspace),
                    DISCORD_MAX_FIELD_LEN,
                ),
                small_image: "agent-active".to_string(),
                small_text: truncate_field(&state.model, DISCORD_MAX_FIELD_LEN),
            },
        }
    }
}

fn truncate_field(input: &str, max_len: usize) -> String {
    if input.chars().count() <= max_len {
        return input.to_string();
    }
    let mut out: String = input.chars().take(max_len.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Abstraction over the Discord local IPC client so presence updates can be mocked in tests.
#[async_trait::async_trait]
pub trait PresenceTransport: Send + Sync {
    async fn connect(&mut self, app_id: u64) -> Result<(), PresenceError>;
    async fn set_activity(&mut self, payload: &DiscordActivityPayload)
    -> Result<(), PresenceError>;
    async fn clear_activity(&mut self) -> Result<(), PresenceError>;
}

/// Real Discord IPC transport over Unix domain sockets (`discord-ipc-0..9`).
pub struct DiscordIpcTransport {
    stream: Option<UnixStream>,
}

impl DiscordIpcTransport {
    pub fn new() -> Self {
        Self { stream: None }
    }

    fn candidate_sockets() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        for var in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
            if let Ok(val) = std::env::var(var)
                && !val.trim().is_empty()
            {
                dirs.push(PathBuf::from(val));
            }
        }
        dirs.push(PathBuf::from("/tmp"));

        let mut paths = Vec::new();
        for dir in dirs {
            for idx in 0..10 {
                paths.push(dir.join(format!("discord-ipc-{idx}")));
            }
        }
        paths
    }

    async fn send_frame(
        &mut self,
        opcode: u32,
        payload: &serde_json::Value,
    ) -> Result<(), PresenceError> {
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| PresenceError::Transport("not connected to Discord IPC".to_string()))?;
        let bytes = serde_json::to_vec(payload)?;
        let len = u32::try_from(bytes.len())
            .map_err(|_| PresenceError::Transport("IPC payload too large".to_string()))?;

        stream.write_all(&opcode.to_le_bytes()).await?;
        stream.write_all(&len.to_le_bytes()).await?;
        stream.write_all(&bytes).await?;
        stream.flush().await?;

        let mut header = [0u8; 8];
        stream.read_exact(&mut header).await?;
        let resp_len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let mut resp_buf = vec![0u8; resp_len];
        stream.read_exact(&mut resp_buf).await?;
        Ok(())
    }
}

impl Default for DiscordIpcTransport {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl PresenceTransport for DiscordIpcTransport {
    async fn connect(&mut self, app_id: u64) -> Result<(), PresenceError> {
        for path in Self::candidate_sockets() {
            if let Ok(stream) = UnixStream::connect(&path).await {
                self.stream = Some(stream);
                let handshake = serde_json::json!({
                    "v": 1,
                    "client_id": app_id.to_string(),
                });
                self.send_frame(0, &handshake).await?;
                return Ok(());
            }
        }
        Err(PresenceError::SocketNotFound)
    }

    async fn set_activity(
        &mut self,
        payload: &DiscordActivityPayload,
    ) -> Result<(), PresenceError> {
        let frame = serde_json::json!({
            "cmd": "SET_ACTIVITY",
            "args": {
                "pid": std::process::id(),
                "activity": payload,
            },
            "nonce": format!("orca-{}", std::process::id()),
        });
        self.send_frame(1, &frame).await
    }

    async fn clear_activity(&mut self) -> Result<(), PresenceError> {
        let frame = serde_json::json!({
            "cmd": "SET_ACTIVITY",
            "args": {
                "pid": std::process::id(),
                "activity": serde_json::Value::Null,
            },
            "nonce": format!("orca-clear-{}", std::process::id()),
        });
        self.send_frame(1, &frame).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockPresenceTransport {
        connected_app_id: Option<u64>,
        activities: Vec<DiscordActivityPayload>,
        cleared: bool,
    }

    impl MockPresenceTransport {
        fn new() -> Self {
            Self {
                connected_app_id: None,
                activities: Vec::new(),
                cleared: false,
            }
        }
    }

    #[async_trait::async_trait]
    impl PresenceTransport for MockPresenceTransport {
        async fn connect(&mut self, app_id: u64) -> Result<(), PresenceError> {
            self.connected_app_id = Some(app_id);
            Ok(())
        }

        async fn set_activity(
            &mut self,
            payload: &DiscordActivityPayload,
        ) -> Result<(), PresenceError> {
            self.activities.push(payload.clone());
            Ok(())
        }

        async fn clear_activity(&mut self) -> Result<(), PresenceError> {
            self.cleared = true;
            Ok(())
        }
    }

    #[test]
    fn builds_presence_payload_with_elapsed_time() {
        let state = PresenceState {
            workspace: "orca-discord-bridge".to_string(),
            agent: "penguin-green".to_string(),
            model: "gemini-3-pro".to_string(),
            started_at_unix: 1_700_000_000,
            status_note: Some("Scaffolding Rust bridge".to_string()),
        };

        assert_eq!(state.elapsed_secs(1_700_000_120), 120);

        let payload = PresenceBuilder::build(&state);
        assert_eq!(
            payload.details,
            "Workspace: orca-discord-bridge — Scaffolding Rust bridge"
        );
        assert_eq!(payload.state, "Agent: penguin-green (gemini-3-pro)");
        assert_eq!(payload.timestamps.start, 1_700_000_000);
        assert_eq!(payload.assets.large_image, "orca-logo");
        assert_eq!(payload.assets.small_text, "gemini-3-pro");
    }

    #[test]
    fn truncates_overlong_presence_fields() {
        let long_workspace = "w".repeat(200);
        let state = PresenceState::new(long_workspace, "agent", "model");
        let payload = PresenceBuilder::build(&state);
        assert_eq!(payload.details.chars().count(), DISCORD_MAX_FIELD_LEN);
        assert!(payload.details.ends_with('…'));
    }

    #[tokio::test]
    async fn mock_transport_records_lifecycle() {
        let mut transport = MockPresenceTransport::new();
        transport.connect(999_888).await.unwrap();
        let state = PresenceState::new("admin", "penguin-red", "claude-sonnet");
        let payload = PresenceBuilder::build(&state);
        transport.set_activity(&payload).await.unwrap();
        transport.clear_activity().await.unwrap();

        assert_eq!(transport.connected_app_id, Some(999_888));
        assert_eq!(transport.activities.len(), 1);
        assert_eq!(transport.activities[0], payload);
        assert!(transport.cleared);
    }
}
