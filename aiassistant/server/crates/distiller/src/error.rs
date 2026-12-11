//! Typed errors for skill distillation, path-safe `SKILL.md` materialization,
//! and rule proposal graduation.

use aa_db::DbError;
use aa_guardrails::GuardrailError;

/// Errors returned during signal distillation, clustering, or `SKILL.md`
/// package approval and filesystem materialization.
#[derive(Debug, thiserror::Error)]
pub enum DistillerError {
    /// Underlying PostgreSQL / RLS database operation failed.
    #[error("database error: {0}")]
    Database(#[from] DbError),

    /// Proposed guardrail rule regex or glob pattern failed compilation.
    #[error("invalid distilled rule pattern: {0}")]
    Guardrail(#[from] GuardrailError),

    /// Invalid distillation parameters or unsafe skill slug.
    #[error("invalid distiller input: {0}")]
    InvalidInput(String),

    /// Slug or destination path failed path-traversal or symlink containment checks.
    #[error("unsafe skill package path rejected ({slug:?}): {reason}")]
    UnsafePath {
        /// Package slug rejected during path validation.
        slug: String,
        /// Exact path safety rejection reason.
        reason: String,
    },

    /// Requested package or proposal UUID was not found in scope.
    #[error("not found: {0}")]
    NotFound(String),

    /// Filesystem I/O failure writing `SKILL.md` to `.agents/skills/<slug>/SKILL.md`.
    #[error("filesystem I/O error at {path}: {source}")]
    Io {
        /// Target filesystem path.
        path: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
}
