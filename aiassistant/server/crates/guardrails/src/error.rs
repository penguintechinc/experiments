//! Typed errors for `aa-guardrails` rule compilation and evaluation.

/// Errors raised while compiling architectural rule globs, regexes, or doc watches.
#[derive(Debug, thiserror::Error)]
pub enum GuardrailError {
    /// Rule `pattern_glob` or doc watch glob failed `globset` syntax compilation.
    #[error("invalid glob pattern {pattern:?} for rule/watch {label}: {reason}")]
    InvalidGlob {
        /// Rule code or doc watch identifier.
        label: String,
        /// Invalid glob string.
        pattern: String,
        /// Underlying `globset` parse error.
        reason: String,
    },

    /// Rule `match_expression` failed Rust `regex` compilation.
    #[error("invalid regex expression {expression:?} for rule {code}: {reason}")]
    InvalidRegex {
        /// Rule code.
        code: String,
        /// Invalid regular expression.
        expression: String,
        /// Underlying `regex` compile error.
        reason: String,
    },
}
