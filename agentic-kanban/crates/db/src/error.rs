use thiserror::Error;

/// Errors returned by database operations.
#[derive(Debug, Error)]
pub enum DbError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("database mutex poisoned")]
    LockPoisoned,
}

/// Result alias for database operations.
pub type Result<T> = std::result::Result<T, DbError>;
