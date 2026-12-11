//! Error types and HTTP/gRPC status conversions for the server daemon.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use thiserror::Error;
use tonic::Status;

/// Top-level error enum returned across `aa-daemon` CLI, gRPC, and HTTP surfaces.
#[derive(Debug, Error)]
pub enum DaemonError {
    /// Configuration loading or validation failure.
    #[error("configuration error: {0}")]
    Config(#[from] aa_protocol::config::ConfigError),

    /// Database persistence, RLS scoping, or sync query error.
    #[error("database error: {0}")]
    Db(#[from] aa_db::DbError),

    /// Database schema verification or migration error.
    #[error("migration error: {0}")]
    Migration(String),

    /// Authentication, OIDC, or scope verification error.
    #[error("authentication error: {0}")]
    Auth(#[from] aa_auth::AuthError),

    /// Guardrail rule compilation or evaluation error.
    #[error("guardrail error: {0}")]
    Guardrails(#[from] aa_guardrails::GuardrailError),

    /// Sidecar LLM, embedder, or worker error.
    #[error("agent error: {0}")]
    Agent(#[from] aa_agent::AgentError),

    /// Skill distillation error.
    #[error("distiller error: {0}")]
    Distiller(#[from] aa_distiller::DistillerError),

    /// Feature-flag / license client configuration error.
    #[error("feature flag error: {0}")]
    Flags(#[from] aa_protocol::flags::FlagError),

    /// Standard filesystem or network I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// TLS certificate or acceptor configuration failure.
    #[error("TLS configuration error: {0}")]
    Tls(String),

    /// Linux AF_VSOCK listener error.
    #[error("vsock error: {0}")]
    Vsock(String),

    /// Invalid client parameter, payload, or identifier.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// Requested record or resource does not exist.
    #[error("not found: {0}")]
    NotFound(String),

    /// Conflicting resource state or duplicate identifier.
    #[error("conflict: {0}")]
    Conflict(String),

    /// Unsupported or unconfigured optional integration.
    #[error("not implemented: {0}")]
    NotImplemented(String),

    /// Missing or invalid authentication credentials.
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    /// Caller lacks required tenant scope or RBAC permission.
    #[error("forbidden: {0}")]
    Forbidden(String),

    /// Local HTTP healthcheck probe failed or timed out.
    #[error("healthcheck failed: {0}")]
    HealthcheckFailed(String),

    /// OpenTelemetry or Prometheus initialization error.
    #[error("telemetry error: {0}")]
    Telemetry(String),

    /// Unexpected internal runtime failure.
    #[error("internal error: {0}")]
    Internal(String),
}

impl DaemonError {
    /// Maps the error variant into an HTTP status code and user-safe message.
    pub fn http_status_and_message(&self) -> (StatusCode, String) {
        match self {
            Self::InvalidInput(msg) => (StatusCode::BAD_REQUEST, msg.clone()),
            Self::NotFound(msg) => (StatusCode::NOT_FOUND, msg.clone()),
            Self::Conflict(msg) => (StatusCode::CONFLICT, msg.clone()),
            Self::NotImplemented(msg) => (StatusCode::NOT_IMPLEMENTED, msg.clone()),
            Self::Unauthorized(msg) => (StatusCode::UNAUTHORIZED, msg.clone()),
            Self::Forbidden(msg) => (StatusCode::FORBIDDEN, msg.clone()),
            Self::Db(aa_db::DbError::NotFound(msg)) => (StatusCode::NOT_FOUND, msg.clone()),
            Self::Db(aa_db::DbError::InvalidInput(msg)) | Self::Db(aa_db::DbError::Config(msg)) => {
                (StatusCode::BAD_REQUEST, msg.clone())
            }
            Self::Db(aa_db::DbError::PermissionDenied(msg)) => (StatusCode::FORBIDDEN, msg.clone()),
            Self::Guardrails(err) => (StatusCode::BAD_REQUEST, err.to_string()),
            Self::Distiller(aa_distiller::DistillerError::InvalidInput(msg)) => {
                (StatusCode::BAD_REQUEST, msg.clone())
            }
            Self::Distiller(aa_distiller::DistillerError::UnsafePath { .. }) => {
                (StatusCode::BAD_REQUEST, self.to_string())
            }
            Self::Distiller(aa_distiller::DistillerError::NotFound(msg)) => {
                (StatusCode::NOT_FOUND, msg.clone())
            }
            Self::Distiller(aa_distiller::DistillerError::Database(err)) => match err {
                aa_db::DbError::NotFound(msg) => (StatusCode::NOT_FOUND, msg.clone()),
                aa_db::DbError::InvalidInput(msg) => (StatusCode::BAD_REQUEST, msg.clone()),
                aa_db::DbError::PermissionDenied(msg) => (StatusCode::FORBIDDEN, msg.clone()),
                _ => (StatusCode::INTERNAL_SERVER_ERROR, self.to_string()),
            },
            Self::Auth(aa_auth::AuthError::Unauthenticated(_))
            | Self::Auth(aa_auth::AuthError::InvalidToken(_))
            | Self::Auth(aa_auth::AuthError::UnknownKeyId(_))
            | Self::Auth(aa_auth::AuthError::Discovery(_)) => {
                (StatusCode::UNAUTHORIZED, self.to_string())
            }
            Self::Auth(aa_auth::AuthError::InsufficientScope { .. })
            | Self::Auth(aa_auth::AuthError::TenantMismatch(_)) => {
                (StatusCode::FORBIDDEN, self.to_string())
            }
            _ => (StatusCode::INTERNAL_SERVER_ERROR, self.to_string()),
        }
    }
}

impl IntoResponse for DaemonError {
    fn into_response(self) -> Response {
        let (status, message) = self.http_status_and_message();
        (
            status,
            Json(json!({
                "error": message,
                "status": status.as_u16(),
            })),
        )
            .into_response()
    }
}

impl From<DaemonError> for Status {
    fn from(value: DaemonError) -> Self {
        match value {
            DaemonError::InvalidInput(msg) => Status::invalid_argument(msg),
            DaemonError::NotFound(msg) => Status::not_found(msg),
            DaemonError::Conflict(msg) => Status::already_exists(msg),
            DaemonError::NotImplemented(msg) => Status::unimplemented(msg),
            DaemonError::Unauthorized(msg) => Status::unauthenticated(msg),
            DaemonError::Forbidden(msg) => Status::permission_denied(msg),
            DaemonError::Db(aa_db::DbError::NotFound(msg)) => Status::not_found(msg),
            DaemonError::Db(aa_db::DbError::InvalidInput(msg))
            | DaemonError::Db(aa_db::DbError::Config(msg)) => Status::invalid_argument(msg),
            DaemonError::Db(aa_db::DbError::PermissionDenied(msg)) => {
                Status::permission_denied(msg)
            }
            DaemonError::Guardrails(err) => Status::invalid_argument(err.to_string()),
            DaemonError::Distiller(aa_distiller::DistillerError::InvalidInput(msg)) => {
                Status::invalid_argument(msg)
            }
            DaemonError::Distiller(aa_distiller::DistillerError::UnsafePath { .. }) => {
                Status::invalid_argument(value.to_string())
            }
            DaemonError::Distiller(aa_distiller::DistillerError::NotFound(msg)) => {
                Status::not_found(msg)
            }
            DaemonError::Auth(err) => Status::from(err),
            other => Status::internal(other.to_string()),
        }
    }
}
