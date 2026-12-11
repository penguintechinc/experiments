//! Error definitions returned across the `aa-edge` cache, matcher, UDS HTTP
//! transport, offline spool, and Tonic gRPC client modules.

use std::path::PathBuf;

/// Unified error type for the `aa-edge` wrapper layer.
#[derive(Debug, thiserror::Error)]
pub enum EdgeError {
    /// Filesystem or socket I/O error.
    #[error("edge I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or deserialization failure.
    #[error("edge JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Configuration loading or validation failure.
    #[error("edge configuration error: {0}")]
    Config(#[from] aa_protocol::config::ConfigError),

    /// Invalid glob or regex rule pattern encountered while compiling snapshots.
    #[error("invalid rule pattern `{label}` ({pattern}): {reason}")]
    Pattern {
        /// Rule code or doc-watch label.
        label: String,
        /// Pattern text that failed compilation.
        pattern: String,
        /// Compiler diagnostic message.
        reason: String,
    },

    /// Malformed HTTP/1.1 request or response received over the UDS listener.
    #[error("edge HTTP/1.1 protocol error: {0}")]
    HttpProtocol(String),

    /// HTTP request to the local `aa edge` socket failed with a non-2xx status.
    #[error("edge UDS returned HTTP {status}: {body}")]
    HttpStatus {
        /// HTTP status code.
        status: u16,
        /// Truncated response body.
        body: String,
    },

    /// Socket path is already bound by an active `aa edge` daemon instance.
    #[error("edge socket {0} is already active")]
    SocketInUse(PathBuf),

    /// Underlying `aa-server` gRPC endpoint could not be reached or timed out.
    #[error("server gRPC transport unavailable: {0}")]
    ServerUnavailable(String),

    /// Server returned an application-level gRPC error status.
    #[error("server gRPC error ({code}): {message}")]
    Grpc {
        /// Tonic gRPC status code label.
        code: String,
        /// Server-returned status message.
        message: String,
    },

    /// Request payload failed validation before dispatch.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
}

impl EdgeError {
    /// Returns `true` when the failure indicates a disconnected or unreachable
    /// socket/server rather than an application rejection.
    pub fn is_unavailable(&self) -> bool {
        match self {
            Self::ServerUnavailable(_) => true,
            Self::Io(err) => matches!(
                err.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::TimedOut
            ),
            _ => false,
        }
    }
}
