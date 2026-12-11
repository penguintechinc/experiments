//! Real-time mutation event bus driving both gRPC `SubscribeEvents` and Axum `/ws`.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::proto::{AssistantEvent, assistant_event};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use tokio::sync::broadcast;
use uuid::Uuid;

const DEFAULT_CHANNEL_CAPACITY: usize = 512;
const DEFAULT_REPLAY_CAPACITY: usize = 256;

/// Tenant-scoped mutation event emitted across gRPC hooks, REST mutations, worker, and distiller.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveEvent {
    /// Unique event identifier.
    pub event_id: String,
    /// Monotonic daemon sequence number for `SubscribeEvents`.
    pub sequence: i64,
    /// Event discriminator (`task.updated`, `hook.processed`, `distill.completed`, etc.).
    pub event_type: String,
    /// Owning tenant identifier for strict multi-tenant stream isolation.
    pub tenant_id: String,
    /// Owning team identifier (`default` when omitted).
    pub team_id: String,
    /// Optional workspace UUID or identifier.
    pub workspace_id: String,
    /// Optional originating session identifier.
    pub session_id: String,
    /// Optional originating pane identifier.
    pub pane_id: String,
    /// Unix timestamp in milliseconds when the event was published.
    pub occurred_at_unix_ms: i64,
    /// Structured JSON event payload consumed by `/ws` WebUI and plugin subscribers.
    pub payload: Value,
    /// Optional typed protobuf payload for gRPC `SubscribeEvents` subscribers.
    #[serde(skip)]
    pub proto_payload: Option<assistant_event::Payload>,
}

impl LiveEvent {
    /// Converts this event into a typed protobuf `AssistantEvent` if it carries a proto payload.
    pub fn to_proto_event(&self) -> Option<AssistantEvent> {
        let payload = self.proto_payload.clone()?;
        Some(AssistantEvent {
            api_version: SUPPORTED_API_VERSION.to_string(),
            event_id: self.event_id.clone(),
            sequence: self.sequence,
            occurred_at_unix_ms: self.occurred_at_unix_ms,
            workspace_id: self.workspace_id.clone(),
            session_id: self.session_id.clone(),
            pane_id: self.pane_id.clone(),
            payload: Some(payload),
        })
    }

    /// Serializes this event into the JSON frame emitted on `/ws`.
    pub fn to_ws_json_string(&self) -> String {
        serde_json::json!({
            "event_id": self.event_id,
            "sequence": self.sequence,
            "type": self.event_type,
            "event_type": self.event_type,
            "tenant_id": self.tenant_id,
            "team_id": self.team_id,
            "workspace_id": self.workspace_id,
            "session_id": self.session_id,
            "pane_id": self.pane_id,
            "occurred_at_unix_ms": self.occurred_at_unix_ms,
            "payload": self.payload,
        })
        .to_string()
    }
}

/// Optional context metadata attached to published live events.
#[derive(Debug, Clone, Default)]
pub struct EventOrigin {
    /// Workspace identifier.
    pub workspace_id: String,
    /// Session identifier.
    pub session_id: String,
    /// Pane identifier.
    pub pane_id: String,
}

/// Broadcast and bounded replay bus for live WebSocket and gRPC event streaming.
pub struct LiveEventBus {
    tx: broadcast::Sender<LiveEvent>,
    replay: Mutex<VecDeque<LiveEvent>>,
    replay_capacity: usize,
    seq: AtomicI64,
}

impl LiveEventBus {
    /// Creates a new live event bus with default broadcast and replay buffer capacities.
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(DEFAULT_CHANNEL_CAPACITY);
        Self {
            tx,
            replay: Mutex::new(VecDeque::with_capacity(DEFAULT_REPLAY_CAPACITY)),
            replay_capacity: DEFAULT_REPLAY_CAPACITY,
            seq: AtomicI64::new(1),
        }
    }

    /// Publishes an event into the bounded replay history and broadcasts it to active subscribers.
    pub fn publish(
        &self,
        tenant_id: impl Into<String>,
        team_id: impl Into<String>,
        event_type: impl Into<String>,
        payload: Value,
    ) -> LiveEvent {
        self.publish_with_proto(
            tenant_id,
            team_id,
            EventOrigin::default(),
            event_type,
            payload,
            None,
        )
    }

    /// Publishes an event carrying both JSON `/ws` payload and optional typed gRPC `AssistantEvent`.
    pub fn publish_with_proto(
        &self,
        tenant_id: impl Into<String>,
        team_id: impl Into<String>,
        origin: EventOrigin,
        event_type: impl Into<String>,
        payload: Value,
        proto_payload: Option<assistant_event::Payload>,
    ) -> LiveEvent {
        let now_ms = now_unix_ms();
        let sequence = self.seq.fetch_add(1, Ordering::Relaxed);
        let event = LiveEvent {
            event_id: Uuid::new_v4().to_string(),
            sequence,
            event_type: event_type.into(),
            tenant_id: tenant_id.into(),
            team_id: team_id.into(),
            workspace_id: origin.workspace_id,
            session_id: origin.session_id,
            pane_id: origin.pane_id,
            occurred_at_unix_ms: now_ms,
            payload,
            proto_payload,
        };

        if let Ok(mut guard) = self.replay.lock() {
            while guard.len() >= self.replay_capacity {
                guard.pop_front();
            }
            guard.push_back(event.clone());
        }

        let _ = self.tx.send(event.clone());
        event
    }

    /// Subscribes to future live events and returns replayed events matching `since_unix_ms`.
    pub fn subscribe_with_replay(
        &self,
        tenant_id: &str,
        since_unix_ms: i64,
    ) -> (Vec<LiveEvent>, broadcast::Receiver<LiveEvent>) {
        let rx = self.tx.subscribe();
        let mut history = Vec::new();
        if since_unix_ms > 0
            && let Ok(guard) = self.replay.lock()
        {
            for item in guard.iter() {
                if item.occurred_at_unix_ms >= since_unix_ms
                    && (tenant_id == "system" || item.tenant_id == tenant_id)
                {
                    history.push(item.clone());
                }
            }
        }
        (history, rx)
    }

    /// Subscribes directly to the live broadcast stream.
    pub fn subscribe(&self) -> broadcast::Receiver<LiveEvent> {
        self.tx.subscribe()
    }
}

impl Default for LiveEventBus {
    fn default() -> Self {
        Self::new()
    }
}

/// Returns current wall-clock time as Unix epoch milliseconds.
pub fn now_unix_ms() -> i64 {
    let nanos = OffsetDateTime::now_utc().unix_timestamp_nanos();
    (nanos / 1_000_000) as i64
}
