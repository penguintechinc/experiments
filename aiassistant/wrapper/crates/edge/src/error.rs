//! Error definitions returned across the `aa-edge` cache, matcher, TLS/WSS
//! transport, JWT auth, offline spool, and Tonic gRPC client modules.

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

    /// Malformed HTTP/1.1 request or response received during TLS/WSS upgrade.
    #[error("edge HTTP/1.1 protocol error: {0}")]
    HttpProtocol(String),

    /// HTTP/WS request to `aia edge` failed with a non-2xx status.
    #[error("edge WSS returned status {status}: {body}")]
    HttpStatus {
        /// HTTP status code.
        status: u16,
        /// Truncated response body.
        body: String,
    },

    /// Bind address is already in use by an active `aia edge` daemon instance.
    #[error("edge address {0} is already active")]
    BindInUse(String),

    /// Missing, expired, or invalid JWT credentials (never falls back silently).
    #[error("edge unauthorized: {0}")]
    Unauthorized(String),

    /// Authenticated caller lacks required OIDC scope or tenant boundary match.
    #[error("edge forbidden: {0}")]
    Forbidden(String),

    /// TLS certificate generation, loading, or verification failure.
    #[error("edge TLS error: {0}")]
    Tls(String),

    /// WebSocket framing or upgrade protocol error.
    #[error("edge WebSocket error: {0}")]
    WebSocket(String),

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
    /// Returns `true` when the failure indicates an unreachable daemon/server
    /// rather than an authentication, authorization, TLS, or validation error.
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
            Self::Unauthorized(_)
            | Self::Forbidden(_)
            | Self::Tls(_)
            | Self::InvalidRequest(_)
            | Self::BindInUse(_)
            | Self::HttpStatus { .. }
            | Self::HttpProtocol(_)
            | Self::WebSocket(_)
            | Self::Json(_)
            | Self::Config(_)
            | Self::Pattern { .. }
            | Self::Grpc { .. } => false,
        }
    }
}
