//! Typed errors for `aa-agent` embeddings, sidecar LLM providers, directive
//! parsing, and asynchronous turn-review workers.

use aa_db::DbError;

/// Errors returned by embedding providers, sidecar LLM clients, directive
/// parsers, and asynchronous turn-review workers.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// Invalid or incomplete provider configuration.
    #[error("agent configuration error: {0}")]
    Config(String),

    /// Required API key environment variable was unset or empty.
    #[error("missing required API key environment variable {env_var:?} for provider {provider}")]
    MissingCredential {
        /// Provider name requesting credentials.
        provider: String,
        /// Environment variable name configured via `api_key_env`.
        env_var: String,
    },

    /// Input failed validation before dispatching to a provider or store.
    #[error("invalid agent input: {0}")]
    InvalidInput(String),

    /// Failed to construct pure-Rust TLS HTTP client.
    #[error("HTTP client construction error: {0}")]
    HttpClient(String),

    /// Network transport error contacting an embedding or LLM endpoint.
    #[error("{provider} request error: {message}")]
    Transport {
        /// Provider label (`ollama`, `openai`, `anthropic`, `gemini`).
        provider: String,
        /// Sanitized transport error description.
        message: String,
    },

    /// Remote provider returned a non-2xx HTTP status code.
    #[error("{provider} returned HTTP {status}: {body}")]
    ProviderStatus {
        /// Provider label.
        provider: String,
        /// HTTP status code.
        status: u16,
        /// Sanitized response body excerpt.
        body: String,
    },

    /// Remote provider returned malformed JSON or missed expected fields.
    #[error("{provider} response decode error: {message}")]
    Decode {
        /// Provider label.
        provider: String,
        /// Detailed decode failure.
        message: String,
    },

    /// Returned embedding vector violated dimensionality (`768`) or finiteness.
    #[error(
        "invalid embedding vector from {provider}: expected {expected} finite floats, got {actual}"
    )]
    InvalidEmbedding {
        /// Provider label.
        provider: String,
        /// Required dimensionality (`768`).
        expected: usize,
        /// Observed dimensionality.
        actual: usize,
    },

    /// Database persistence failure while storing extracted memories or tasks.
    #[error("database error: {0}")]
    Database(#[from] DbError),

    /// Background turn-review queue is full or closed.
    #[error("sidecar worker queue unavailable: {0}")]
    QueueUnavailable(String),
}
