//! Typed authentication and authorization errors for `aa-auth` with clean
//! mappings to gRPC [`tonic::Status`] codes.

use aa_db::DbError;

/// Errors returned during OIDC discovery, JWKS refresh, JWT validation, or
/// scope/tenant authorization checks.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// Missing or malformed `authorization: Bearer <token>` metadata header.
    #[error("unauthenticated: {0}")]
    Unauthenticated(String),

    /// JWT signature, expiry (`exp`), not-before (`nbf`), issuer (`iss`), or audience (`aud`) invalid.
    #[error("invalid token: {0}")]
    InvalidToken(String),

    /// Missing mandatory `tenant` claim or mismatch between JWT `tenant` and request tenant.
    #[error("tenant isolation mismatch: {0}")]
    TenantMismatch(String),

    /// Valid JWT lacks the required OIDC `scope` (`resource:action`) permission.
    #[error("insufficient scope: required {required}")]
    InsufficientScope {
        /// Scope string required by the endpoint or operation.
        required: String,
    },

    /// Signing key ID (`kid`) not present in JWKS even after lazy cache reload.
    #[error("unknown signing key id: {0}")]
    UnknownKeyId(String),

    /// OIDC configuration invalid or missing required fields for `AuthMode::Oidc`.
    #[error("auth configuration error: {0}")]
    Config(String),

    /// OIDC discovery or JWKS HTTP fetch failed.
    #[error("oidc discovery/jwks network error: {0}")]
    Discovery(String),

    /// Database resolution of tenant/team/user scope failed.
    #[error("scope resolution failed: {0}")]
    Database(#[from] DbError),
}

impl From<AuthError> for tonic::Status {
    fn from(err: AuthError) -> Self {
        match err {
            AuthError::Unauthenticated(msg) => tonic::Status::unauthenticated(msg),
            AuthError::InvalidToken(msg) => tonic::Status::unauthenticated(msg),
            AuthError::UnknownKeyId(kid) => {
                tonic::Status::unauthenticated(format!("unknown signing key id: {kid}"))
            }
            AuthError::TenantMismatch(msg) => tonic::Status::permission_denied(msg),
            AuthError::InsufficientScope { required } => {
                tonic::Status::permission_denied(format!("missing required scope: {required}"))
            }
            AuthError::Config(msg) => tonic::Status::internal(msg),
            AuthError::Discovery(msg) => tonic::Status::unavailable(msg),
            AuthError::Database(db_err) => match db_err {
                DbError::PermissionDenied(msg) => tonic::Status::permission_denied(msg),
                DbError::NotFound(msg) => tonic::Status::not_found(msg),
                DbError::InvalidInput(msg) => tonic::Status::invalid_argument(msg),
                other => tonic::Status::internal(other.to_string()),
            },
        }
    }
}
