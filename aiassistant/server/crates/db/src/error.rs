//! Typed database error definitions for `aa-db`.

use aa_protocol::enums::EnumParseError;
use sea_orm::DbErr;

/// Errors raised by PostgreSQL pool initialization, RLS scoping, hybrid recall,
/// or Kanban/governance CRUD operations.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// Underlying SeaORM / SQLx database error.
    #[error("database error: {0}")]
    Database(#[from] DbErr),

    /// Input failed validation before reaching the database.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// Requested entity or parent relation does not exist in the current scope.
    #[error("not found: {0}")]
    NotFound(String),

    /// Operation denied by scope or administrative permission boundaries.
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    /// Stored numeric code could not be mapped to a known protocol enum.
    #[error("invalid enum code in database row: {0}")]
    EnumParse(#[from] EnumParseError),

    /// Missing or invalid database connection configuration.
    #[error("database configuration error: {0}")]
    Config(String),

    /// Exhausted exponential-backoff connection retries during startup.
    #[error("failed to connect to PostgreSQL after {attempts} attempts: {reason}")]
    ConnectionExhausted {
        /// Total attempts executed before failing.
        attempts: u32,
        /// Sanitized final connection error description.
        reason: String,
    },
}

/// Convenience result type returned by `aa-db` operations.
pub type DbResult<T> = Result<T, DbError>;

impl DbError {
    /// Classifies a PostgreSQL `DbErr` (mapping RLS 42501 policy failures into
    /// `PermissionDenied` so callers never conflate policy blocks with transient errors).
    pub fn from_db_err(err: DbErr) -> Self {
        let msg = err.to_string();
        if msg.contains("42501") || msg.contains("row-level security policy") {
            return Self::PermissionDenied(msg);
        }
        Self::Database(err)
    }
}
