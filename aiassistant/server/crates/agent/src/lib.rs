//! Server-plane sidecar intelligence crate providing 768-dimensional embedding
//! providers with a 2,048-entry bounded LRU cache, `SidecarLlm` clients,
//! deterministic `[[EA: ...]]` / `[[TPM: ...]]` directive parsing, and an
//! asynchronous bounded background turn-review worker.

pub mod directives;
pub mod embedder;
pub mod error;
pub mod llm;
pub mod worker;

pub use directives::{SidecarAction, parse_inline_directives};
pub use embedder::{
    CachedEmbedder, DEFAULT_EMBEDDER_CACHE_CAPACITY, EmbeddingProvider, GeminiEmbedder,
    OllamaEmbedder, OpenAiEmbedder, build_cached_embedder,
};
pub use error::AgentError;
pub use llm::{
    AnthropicLlm, ChatMessage, ChatRole, GeminiLlm, LlmRequest, LlmResponse, OllamaLlm, OpenAiLlm,
    SidecarLlm, build_sidecar_llm,
};
pub use worker::{
    DEFAULT_WORKER_QUEUE_CAPACITY, SidecarWorker, SidecarWorkerHandle, TurnReviewJob, WorkerEvent,
    harness_assignee_label,
};
