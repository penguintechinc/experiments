//! Embedding provider abstraction (`768`-dim `pgvector` vectors) with
//! Ollama (`nomic-embed-text`), OpenAI, Gemini, and a `2,048`-entry bounded
//! `lru::LruCache` wrapper using pure-Rust `rustls` (`aws-lc-rs` + `webpki-roots`).

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use aa_db::EMBEDDING_DIM;
use aa_protocol::config::{LlmConfig, LlmProvider};
use aa_protocol::sanitize::PiiSanitizer;
use async_trait::async_trait;
use lru::LruCache;
use metrics::{counter, histogram};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::AgentError;

/// Default bounded capacity for [`CachedEmbedder`].
pub const DEFAULT_EMBEDDER_CACHE_CAPACITY: usize = 2_048;

/// Default local Ollama base URL.
pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434";

/// Default Ollama embedding model producing 768-dimensional vectors.
pub const DEFAULT_OLLAMA_EMBED_MODEL: &str = "nomic-embed-text";

/// Default OpenAI API base URL.
pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";

/// Default OpenAI embedding model.
pub const DEFAULT_OPENAI_EMBED_MODEL: &str = "text-embedding-3-small";

/// Default Gemini API base URL.
pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

/// Default Gemini embedding model.
pub const DEFAULT_GEMINI_EMBED_MODEL: &str = "gemini-embedding-2";

/// Asynchronous 768-dimensional text embedding provider abstraction.
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// Returns the provider identifier (for metrics and cache key scoping).
    fn provider_name(&self) -> &'static str;

    /// Returns the active embedding model name.
    fn model_name(&self) -> &str;

    /// Generates a validated 768-dimensional embedding vector for `text`.
    async fn embed(&self, text: &str) -> Result<Vec<f32>, AgentError>;

    /// Generates validated 768-dimensional embedding vectors for a slice of texts.
    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, AgentError> {
        let mut out = Vec::with_capacity(texts.len());
        for text in texts {
            out.push(self.embed(text).await?);
        }
        Ok(out)
    }
}

/// Ollama embedding client calling `POST {base}/api/embed` (defaulting to
/// `nomic-embed-text`) and strictly validating 768-dimensional outputs.
#[derive(Clone, Debug)]
pub struct OllamaEmbedder {
    base_url: String,
    model: String,
    http: reqwest::Client,
}

impl OllamaEmbedder {
    /// Creates an [`OllamaEmbedder`] targeting `base_url` and `model` using
    /// `rustls` (`aws-lc-rs` + `webpki-roots`).
    pub fn new(
        base_url: Option<&str>,
        model: Option<&str>,
        timeout: Duration,
    ) -> Result<Self, AgentError> {
        let base = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_OLLAMA_BASE_URL)
            .trim_end_matches('/')
            .to_string();
        let model_name = model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_OLLAMA_EMBED_MODEL)
            .to_string();
        let http = build_rustls_client(timeout)?;
        Ok(Self {
            base_url: base,
            model: model_name,
            http,
        })
    }
}

#[derive(Serialize)]
struct OllamaEmbedRequest<'a> {
    model: &'a str,
    input: &'a str,
}

#[derive(Deserialize)]
struct OllamaEmbedResponse {
    #[serde(default)]
    embeddings: Vec<Vec<f32>>,
    #[serde(default)]
    embedding: Vec<f32>,
}

#[async_trait]
impl EmbeddingProvider for OllamaEmbedder {
    fn provider_name(&self) -> &'static str {
        "ollama"
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    #[tracing::instrument(name = "aa_agent.ollama_embed", skip(self, text), fields(model = %self.model))]
    async fn embed(&self, text: &str) -> Result<Vec<f32>, AgentError> {
        let normalized = normalize_embed_input("ollama", text)?;
        let start = Instant::now();
        let url = format!("{}/api/embed", self.base_url);
        let resp = self
            .http
            .post(&url)
            .json(&OllamaEmbedRequest {
                model: &self.model,
                input: normalized,
            })
            .send()
            .await
            .map_err(|err| {
                counter!("aa_agent_embed_requests_total", "provider" => "ollama", "status" => "transport_err").increment(1);
                AgentError::Transport {
                    provider: "ollama".to_string(),
                    message: sanitize_error_text(&err.to_string()),
                }
            })?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            counter!("aa_agent_embed_requests_total", "provider" => "ollama", "status" => "http_err").increment(1);
            return Err(AgentError::ProviderStatus {
                provider: "ollama".to_string(),
                status: status.as_u16(),
                body: truncate_sanitized(&body, 256),
            });
        }

        let parsed: OllamaEmbedResponse = resp.json().await.map_err(|err| AgentError::Decode {
            provider: "ollama".to_string(),
            message: err.to_string(),
        })?;

        let vec = if let Some(first) = parsed.embeddings.into_iter().next() {
            first
        } else if !parsed.embedding.is_empty() {
            parsed.embedding
        } else {
            return Err(AgentError::Decode {
                provider: "ollama".to_string(),
                message: "missing `embeddings` array in Ollama response".to_string(),
            });
        };

        let validated = validate_embedding_vec("ollama", vec)?;
        histogram!("aa_agent_embed_seconds", "provider" => "ollama")
            .record(start.elapsed().as_secs_f64());
        counter!("aa_agent_embed_requests_total", "provider" => "ollama", "status" => "ok")
            .increment(1);
        Ok(validated)
    }
}

/// OpenAI embeddings client calling `POST {base}/embeddings` with
/// `dimensions = 768` and reading credentials solely from `api_key_env`.
#[derive(Clone)]
pub struct OpenAiEmbedder {
    base_url: String,
    model: String,
    api_key_env: String,
    http: reqwest::Client,
    #[cfg(test)]
    test_env: Option<std::collections::BTreeMap<String, String>>,
}

impl std::fmt::Debug for OpenAiEmbedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiEmbedder")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key_env", &self.api_key_env)
            .finish()
    }
}

impl OpenAiEmbedder {
    /// Creates an [`OpenAiEmbedder`] reading its bearer key solely from `api_key_env`.
    pub fn new(
        base_url: Option<&str>,
        model: Option<&str>,
        api_key_env: &str,
        timeout: Duration,
    ) -> Result<Self, AgentError> {
        let env_name = api_key_env.trim();
        if env_name.is_empty() {
            return Err(AgentError::Config(
                "OpenAiEmbedder requires a non-empty api_key_env name".to_string(),
            ));
        }
        let base = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_OPENAI_BASE_URL)
            .trim_end_matches('/')
            .to_string();
        let model_name = model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_OPENAI_EMBED_MODEL)
            .to_string();
        let http = build_rustls_client(timeout)?;
        Ok(Self {
            base_url: base,
            model: model_name,
            api_key_env: env_name.to_string(),
            http,
            #[cfg(test)]
            test_env: None,
        })
    }

    #[cfg(test)]
    fn with_test_env(mut self, env: std::collections::BTreeMap<String, String>) -> Self {
        self.test_env = Some(env);
        self
    }

    fn resolve_api_key(&self) -> Result<String, AgentError> {
        #[cfg(test)]
        if let Some(ref map) = self.test_env {
            return read_api_key_from_map("openai", &self.api_key_env, map);
        }
        read_api_key_env("openai", &self.api_key_env)
    }
}

#[derive(Serialize)]
struct OpenAiEmbedRequest<'a> {
    model: &'a str,
    input: &'a str,
    dimensions: usize,
}

#[derive(Deserialize)]
struct OpenAiEmbedResponse {
    data: Vec<OpenAiEmbedItem>,
}

#[derive(Deserialize)]
struct OpenAiEmbedItem {
    embedding: Vec<f32>,
}

#[async_trait]
impl EmbeddingProvider for OpenAiEmbedder {
    fn provider_name(&self) -> &'static str {
        "openai"
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    #[tracing::instrument(name = "aa_agent.openai_embed", skip(self, text), fields(model = %self.model))]
    async fn embed(&self, text: &str) -> Result<Vec<f32>, AgentError> {
        let normalized = normalize_embed_input("openai", text)?;
        let api_key = self.resolve_api_key()?;
        let start = Instant::now();
        let url = format!("{}/embeddings", self.base_url);

        let resp = self
            .http
            .post(&url)
            .bearer_auth(api_key)
            .json(&OpenAiEmbedRequest {
                model: &self.model,
                input: normalized,
                dimensions: EMBEDDING_DIM,
            })
            .send()
            .await
            .map_err(|err| {
                counter!("aa_agent_embed_requests_total", "provider" => "openai", "status" => "transport_err").increment(1);
                AgentError::Transport {
                    provider: "openai".to_string(),
                    message: sanitize_error_text(&err.to_string()),
                }
            })?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            counter!("aa_agent_embed_requests_total", "provider" => "openai", "status" => "http_err").increment(1);
            return Err(AgentError::ProviderStatus {
                provider: "openai".to_string(),
                status: status.as_u16(),
                body: truncate_sanitized(&body, 256),
            });
        }

        let parsed: OpenAiEmbedResponse = resp.json().await.map_err(|err| AgentError::Decode {
            provider: "openai".to_string(),
            message: err.to_string(),
        })?;
        let first = parsed
            .data
            .into_iter()
            .next()
            .ok_or_else(|| AgentError::Decode {
                provider: "openai".to_string(),
                message: "empty `data` array in OpenAI embedding response".to_string(),
            })?;

        let validated = validate_embedding_vec("openai", first.embedding)?;
        histogram!("aa_agent_embed_seconds", "provider" => "openai")
            .record(start.elapsed().as_secs_f64());
        counter!("aa_agent_embed_requests_total", "provider" => "openai", "status" => "ok")
            .increment(1);
        Ok(validated)
    }
}

/// Google Gemini embeddings client calling
/// `POST {base}/models/{model}:embedContent` with `outputDimensionality = 768`
/// and reading its API key solely from `api_key_env` (`x-goog-api-key` header).
#[derive(Clone)]
pub struct GeminiEmbedder {
    base_url: String,
    model: String,
    api_key_env: String,
    http: reqwest::Client,
    #[cfg(test)]
    test_env: Option<std::collections::BTreeMap<String, String>>,
}

impl std::fmt::Debug for GeminiEmbedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiEmbedder")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key_env", &self.api_key_env)
            .finish()
    }
}

impl GeminiEmbedder {
    /// Creates a [`GeminiEmbedder`] reading its key solely from `api_key_env`.
    pub fn new(
        base_url: Option<&str>,
        model: Option<&str>,
        api_key_env: &str,
        timeout: Duration,
    ) -> Result<Self, AgentError> {
        let env_name = api_key_env.trim();
        if env_name.is_empty() {
            return Err(AgentError::Config(
                "GeminiEmbedder requires a non-empty api_key_env name".to_string(),
            ));
        }
        let base = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_GEMINI_BASE_URL)
            .trim_end_matches('/')
            .to_string();
        let raw_model = model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_GEMINI_EMBED_MODEL);
        let model_name = raw_model
            .strip_prefix("models/")
            .unwrap_or(raw_model)
            .to_string();
        let http = build_rustls_client(timeout)?;
        Ok(Self {
            base_url: base,
            model: model_name,
            api_key_env: env_name.to_string(),
            http,
            #[cfg(test)]
            test_env: None,
        })
    }

    #[cfg(test)]
    fn with_test_env(mut self, env: std::collections::BTreeMap<String, String>) -> Self {
        self.test_env = Some(env);
        self
    }

    fn resolve_api_key(&self) -> Result<String, AgentError> {
        #[cfg(test)]
        if let Some(ref map) = self.test_env {
            return read_api_key_from_map("gemini", &self.api_key_env, map);
        }
        read_api_key_env("gemini", &self.api_key_env)
    }
}

#[derive(Serialize)]
struct GeminiEmbedRequest<'a> {
    content: GeminiContent<'a>,
    #[serde(rename = "outputDimensionality")]
    output_dimensionality: usize,
}

#[derive(Serialize)]
struct GeminiContent<'a> {
    parts: [GeminiPart<'a>; 1],
}

#[derive(Serialize)]
struct GeminiPart<'a> {
    text: &'a str,
}

#[derive(Deserialize)]
struct GeminiEmbedResponse {
    embedding: GeminiEmbeddingValues,
}

#[derive(Deserialize)]
struct GeminiEmbeddingValues {
    values: Vec<f32>,
}

#[async_trait]
impl EmbeddingProvider for GeminiEmbedder {
    fn provider_name(&self) -> &'static str {
        "gemini"
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    #[tracing::instrument(name = "aa_agent.gemini_embed", skip(self, text), fields(model = %self.model))]
    async fn embed(&self, text: &str) -> Result<Vec<f32>, AgentError> {
        let normalized = normalize_embed_input("gemini", text)?;
        let api_key = self.resolve_api_key()?;
        let start = Instant::now();
        let url = format!("{}/models/{}:embedContent", self.base_url, self.model);

        let resp = self
            .http
            .post(&url)
            .header("x-goog-api-key", api_key)
            .json(&GeminiEmbedRequest {
                content: GeminiContent {
                    parts: [GeminiPart { text: normalized }],
                },
                output_dimensionality: EMBEDDING_DIM,
            })
            .send()
            .await
            .map_err(|err| {
                counter!("aa_agent_embed_requests_total", "provider" => "gemini", "status" => "transport_err").increment(1);
                AgentError::Transport {
                    provider: "gemini".to_string(),
                    message: sanitize_error_text(&err.to_string()),
                }
            })?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            counter!("aa_agent_embed_requests_total", "provider" => "gemini", "status" => "http_err").increment(1);
            return Err(AgentError::ProviderStatus {
                provider: "gemini".to_string(),
                status: status.as_u16(),
                body: truncate_sanitized(&body, 256),
            });
        }

        let parsed: GeminiEmbedResponse = resp.json().await.map_err(|err| AgentError::Decode {
            provider: "gemini".to_string(),
            message: err.to_string(),
        })?;
        let validated = validate_embedding_vec("gemini", parsed.embedding.values)?;
        histogram!("aa_agent_embed_seconds", "provider" => "gemini")
            .record(start.elapsed().as_secs_f64());
        counter!("aa_agent_embed_requests_total", "provider" => "gemini", "status" => "ok")
            .increment(1);
        Ok(validated)
    }
}

/// Bounded `lru::LruCache` (default `2,048` entries) wrapping an
/// [`EmbeddingProvider`] without ever holding a mutex guard across `.await`.
pub struct CachedEmbedder {
    inner: Arc<dyn EmbeddingProvider>,
    cache: Mutex<LruCache<String, Vec<f32>>>,
    generation: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl std::fmt::Debug for CachedEmbedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedEmbedder")
            .field("provider", &self.inner.provider_name())
            .field("model", &self.inner.model_name())
            .field("capacity", &self.cache_capacity())
            .field("len", &self.cache_len())
            .field("hits", &self.hits())
            .field("misses", &self.misses())
            .finish()
    }
}

impl CachedEmbedder {
    /// Wraps `inner` with a 2,048-entry bounded [`LruCache`].
    pub fn new(inner: Arc<dyn EmbeddingProvider>) -> Self {
        Self::with_capacity(inner, DEFAULT_EMBEDDER_CACHE_CAPACITY)
    }

    /// Wraps `inner` with an explicit bounded LRU capacity (clamped to `>= 1`).
    pub fn with_capacity(inner: Arc<dyn EmbeddingProvider>, capacity: usize) -> Self {
        let cap = NonZeroUsize::new(capacity.max(1)).unwrap_or(NonZeroUsize::MIN);
        Self {
            inner,
            cache: Mutex::new(LruCache::new(cap)),
            generation: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// Returns the number of cached embedding entries currently retained.
    pub fn cache_len(&self) -> usize {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns the bounded maximum entry capacity of the LRU cache.
    pub fn cache_capacity(&self) -> usize {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cap()
            .get()
    }

    /// Returns total cache hits observed since construction.
    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    /// Returns total cache misses observed since construction.
    pub fn misses(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }

    /// Clears all cached entries and bumps the generation counter so any
    /// in-flight embedding call does not re-populate stale values.
    pub fn invalidate(&self) {
        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.generation.fetch_add(1, Ordering::AcqRel);
        guard.clear();
    }

    fn cache_key(&self, text: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.inner.provider_name().as_bytes());
        hasher.update(b":");
        hasher.update(self.inner.model_name().as_bytes());
        hasher.update(b":");
        hasher.update(text.trim().as_bytes());
        hex::encode(hasher.finalize())
    }
}

#[async_trait]
impl EmbeddingProvider for CachedEmbedder {
    fn provider_name(&self) -> &'static str {
        self.inner.provider_name()
    }

    fn model_name(&self) -> &str {
        self.inner.model_name()
    }

    async fn embed(&self, text: &str) -> Result<Vec<f32>, AgentError> {
        let trimmed = normalize_embed_input(self.inner.provider_name(), text)?;
        let key = self.cache_key(trimmed);
        let start_gen = self.generation.load(Ordering::Acquire);

        // Lock synchronously, clone cached vector if present, and drop guard before `.await`.
        if let Some(hit) = {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(&key).cloned()
        } {
            self.hits.fetch_add(1, Ordering::Relaxed);
            counter!("aa_agent_embed_cache_total", "result" => "hit").increment(1);
            return Ok(hit);
        }

        self.misses.fetch_add(1, Ordering::Relaxed);
        counter!("aa_agent_embed_cache_total", "result" => "miss").increment(1);

        let vec = self.inner.embed(trimmed).await?;

        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.generation.load(Ordering::Acquire) == start_gen {
            guard.put(key, vec.clone());
        }
        Ok(vec)
    }
}

/// Builds a [`CachedEmbedder`] from [`LlmConfig`], honoring provider selection
/// and `api_key_env` rules while failing loudly on missing cloud credentials.
pub fn build_cached_embedder(config: &LlmConfig) -> Result<Arc<CachedEmbedder>, AgentError> {
    let timeout = Duration::from_millis(config.timeout_ms.max(1_000));
    let provider: Arc<dyn EmbeddingProvider> = match config.provider {
        LlmProvider::Ollama
        | LlmProvider::Anthropic
        | LlmProvider::AntigravityCli
        | LlmProvider::ClaudeCli
        | LlmProvider::CodexCli => Arc::new(OllamaEmbedder::new(
            if config.provider == LlmProvider::Ollama {
                config.base_url.as_deref()
            } else {
                None
            },
            None,
            timeout,
        )?),
        LlmProvider::Openai => {
            let env_name = config.api_key_env.as_deref().ok_or_else(|| {
                AgentError::Config("llm.api_key_env is required for OpenAI embedder".to_string())
            })?;
            Arc::new(OpenAiEmbedder::new(
                config.base_url.as_deref(),
                None,
                env_name,
                timeout,
            )?)
        }
        LlmProvider::Gemini => {
            let env_name = config.api_key_env.as_deref().ok_or_else(|| {
                AgentError::Config("llm.api_key_env is required for Gemini embedder".to_string())
            })?;
            Arc::new(GeminiEmbedder::new(
                config.base_url.as_deref(),
                None,
                env_name,
                timeout,
            )?)
        }
    };
    Ok(Arc::new(CachedEmbedder::new(provider)))
}

pub(crate) fn build_rustls_client(timeout: Duration) -> Result<reqwest::Client, AgentError> {
    static CRYPTO_PROVIDER: OnceLock<()> = OnceLock::new();
    CRYPTO_PROVIDER.get_or_init(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });

    let root_store = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let tls_config = rustls::ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();

    reqwest::Client::builder()
        .use_preconfigured_tls(tls_config)
        .timeout(timeout)
        .build()
        .map_err(|err| AgentError::HttpClient(err.to_string()))
}

/// OS keychain service name shared with `aia auth` for API keys and OIDC tokens.
pub use aa_protocol::secrets::KEYRING_SERVICE;

/// Resolves an LLM/embedder API key without plaintext config files:
/// 1. Process environment variable (`env_var`, e.g. `GEMINI_API_KEY`)
/// 2. Unified secret store (`aa_protocol::secrets::load_api_key`, OS Keychain on
///    Linux/Windows or `0600` encrypted `api-keys.enc` on macOS)
/// 3. OpenShell Gateway (`openshell provider get <provider>`)
///
/// Fails loudly with [`AgentError::MissingCredential`] when none provides a non-empty secret.
pub(crate) fn read_api_key_env(provider: &str, env_var: &str) -> Result<String, AgentError> {
    read_api_key_env_with_openshell(provider, env_var, None, None)
}

pub(crate) fn read_api_key_env_with_openshell(
    provider: &str,
    env_var: &str,
    openshell_gateway: Option<&str>,
    openshell_provider: Option<&str>,
) -> Result<String, AgentError> {
    let trimmed_var = env_var.trim();
    if trimmed_var.is_empty() {
        return Err(AgentError::Config(format!(
            "empty api_key_env configured for {provider}"
        )));
    }
    resolve_api_key_chain(
        provider,
        trimmed_var,
        || std::env::var(trimmed_var).ok(),
        || read_api_key_from_keyring(provider, trimmed_var),
        || {
            read_api_key_from_openshell(
                provider,
                trimmed_var,
                openshell_gateway,
                openshell_provider,
            )
        },
    )
}

fn resolve_api_key_chain<FEnv, FKeyring, FOpenShell>(
    provider: &str,
    env_var: &str,
    from_env: FEnv,
    from_keyring: FKeyring,
    from_openshell: FOpenShell,
) -> Result<String, AgentError>
where
    FEnv: FnOnce() -> Option<String>,
    FKeyring: FnOnce() -> Option<String>,
    FOpenShell: FnOnce() -> Option<String>,
{
    if let Some(val) = from_env()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Ok(val);
    }
    if let Some(val) = from_keyring()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Ok(val);
    }
    if let Some(val) = from_openshell()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Ok(val);
    }
    Err(AgentError::MissingCredential {
        provider: provider.to_string(),
        env_var: env_var.to_string(),
    })
}

fn read_api_key_from_keyring(provider: &str, env_var: &str) -> Option<String> {
    let candidates = [env_var.to_string(), format!("llm:{provider}")];
    for account in candidates {
        match aa_protocol::secrets::load_api_key(&account) {
            Ok(Some((secret, _kind))) => {
                let trimmed = secret.trim().to_string();
                if !trimmed.is_empty() {
                    return Some(trimmed);
                }
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    account = %account,
                    error = %err,
                    "secret store unavailable while resolving API key; checking remaining fallbacks"
                );
            }
        }
    }
    None
}

fn read_api_key_from_openshell(
    provider: &str,
    env_var: &str,
    configured_gateway: Option<&str>,
    configured_provider: Option<&str>,
) -> Option<String> {
    let provider_name = configured_provider
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            std::env::var("AA_LLM_OPENSHELL_PROVIDER")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| provider.to_string());

    let mut cmd = std::process::Command::new("openshell");
    cmd.args(["provider", "get", &provider_name, "--color", "never"]);
    let gateway = configured_gateway
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            std::env::var("AA_LLM_OPENSHELL_GATEWAY")
                .or_else(|_| std::env::var("OPENSHELL_GATEWAY_ENDPOINT"))
                .or_else(|_| std::env::var("OPENSHELL_GATEWAY"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    if let Some(trimmed) = gateway {
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            cmd.args(["--gateway-endpoint", &trimmed]);
        } else {
            cmd.args(["--gateway", &trimmed]);
        }
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_openshell_provider_secret(&stdout, env_var)
}

fn is_redacted_placeholder(val: &str) -> bool {
    let v = val.trim();
    if v.is_empty() {
        return true;
    }
    let lower = v.to_ascii_lowercase();
    v.chars().all(|c| c == '*' || c == '•' || c == '.')
        || lower.contains("redacted")
        || lower == "<hidden>"
        || lower == "****"
}

fn parse_openshell_provider_secret(raw: &str, env_var: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate_keys = [env_var, "api_key", "API_KEY", "token", "TOKEN"];
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
        let scopes = [
            Some(&val),
            val.get("credentials"),
            val.get("provider").and_then(|p| p.get("credentials")),
        ];
        for scope in scopes.into_iter().flatten() {
            for key in candidate_keys {
                if let Some(s) = scope.get(key).and_then(serde_json::Value::as_str)
                    && !is_redacted_placeholder(s)
                {
                    return Some(s.trim().to_string());
                }
            }
        }
    }

    for line in trimmed.lines() {
        let l = line.trim();
        for key in candidate_keys {
            for sep in ['=', ':'] {
                let prefix = format!("{key}{sep}");
                if let Some(rest) = l.strip_prefix(&prefix) {
                    let unquoted = rest.trim().trim_matches('"').trim_matches('\'');
                    if !is_redacted_placeholder(unquoted) {
                        return Some(unquoted.to_string());
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
pub(crate) fn read_api_key_from_map(
    provider: &str,
    env_var: &str,
    env_map: &std::collections::BTreeMap<String, String>,
) -> Result<String, AgentError> {
    let trimmed_var = env_var.trim();
    if trimmed_var.is_empty() {
        return Err(AgentError::Config(format!(
            "empty api_key_env configured for {provider}"
        )));
    }
    let val = env_map
        .get(trimmed_var)
        .ok_or_else(|| AgentError::MissingCredential {
            provider: provider.to_string(),
            env_var: trimmed_var.to_string(),
        })?;
    let trimmed = val.trim().to_string();
    if trimmed.is_empty() {
        return Err(AgentError::MissingCredential {
            provider: provider.to_string(),
            env_var: trimmed_var.to_string(),
        });
    }
    Ok(trimmed)
}

pub(crate) fn sanitize_error_text(raw: &str) -> String {
    PiiSanitizer::new().sanitize_text(raw).into_owned()
}

pub(crate) fn truncate_sanitized(raw: &str, max_bytes: usize) -> String {
    let cleaned = sanitize_error_text(raw);
    if cleaned.len() <= max_bytes {
        return cleaned;
    }
    let mut idx = max_bytes;
    while idx > 0 && !cleaned.is_char_boundary(idx) {
        idx -= 1;
    }
    format!("{}...", &cleaned[..idx])
}

fn normalize_embed_input<'a>(provider: &str, text: &'a str) -> Result<&'a str, AgentError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(AgentError::InvalidInput(format!(
            "cannot embed empty text for {provider}"
        )));
    }
    Ok(trimmed)
}

fn validate_embedding_vec(provider: &str, vec: Vec<f32>) -> Result<Vec<f32>, AgentError> {
    let actual = vec.len();
    if actual != EMBEDDING_DIM || vec.iter().any(|v| !v.is_finite()) {
        return Err(AgentError::InvalidEmbedding {
            provider: provider.to_string(),
            expected: EMBEDDING_DIM,
            actual,
        });
    }
    Ok(vec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn sample_vec(seed: f32) -> Vec<f32> {
        let mut v = vec![0.0_f32; EMBEDDING_DIM];
        v[0] = seed;
        v[1] = 1.0 - seed.abs().min(0.5);
        v
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ollama_embedder_validates_768_dim_and_caches_with_2048_lru() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = MockServer::builder().listener(listener).start().await;

        let expected_vec = sample_vec(0.75);
        Mock::given(method("POST"))
            .and(path("/api/embed"))
            .and(body_json(serde_json::json!({
                "model": "nomic-embed-text",
                "input": "hello agentic assistant",
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "embeddings": [expected_vec.clone()],
            })))
            .expect(1)
            .mount(&server)
            .await;

        let provider = Arc::new(
            OllamaEmbedder::new(Some(&server.uri()), None, Duration::from_secs(5)).unwrap(),
        );
        let cached = CachedEmbedder::new(provider);
        assert_eq!(cached.cache_capacity(), 2_048);

        let first = cached.embed("hello agentic assistant").await.unwrap();
        assert_eq!(first.len(), EMBEDDING_DIM);
        assert_eq!(first, expected_vec);
        assert_eq!(cached.misses(), 1);
        assert_eq!(cached.hits(), 0);

        // Second identical request hits LRU cache without hitting mock server again.
        let second = cached.embed("  hello agentic assistant  ").await.unwrap();
        assert_eq!(second, expected_vec);
        assert_eq!(cached.hits(), 1);
        assert_eq!(cached.misses(), 1);
        assert_eq!(cached.cache_len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ollama_embedder_fails_loudly_on_wrong_dimension() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = MockServer::builder().listener(listener).start().await;

        Mock::given(method("POST"))
            .and(path("/api/embed"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "embeddings": [[0.1_f32, 0.2_f32, 0.3_f32]],
            })))
            .mount(&server)
            .await;

        let provider =
            OllamaEmbedder::new(Some(&server.uri()), None, Duration::from_secs(5)).unwrap();
        let err = provider.embed("wrong dims").await.unwrap_err();
        assert!(matches!(
            err,
            AgentError::InvalidEmbedding {
                expected: 768,
                actual: 3,
                ..
            }
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn openai_and_gemini_embedders_read_env_keys_and_enforce_768_dims() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = MockServer::builder().listener(listener).start().await;

        let vec_oai = sample_vec(0.42);
        let vec_gem = sample_vec(0.61);

        Mock::given(method("POST"))
            .and(path("/embeddings"))
            .and(header("authorization", "Bearer test-oai-key-9999"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "embedding": vec_oai.clone() }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/models/gemini-embedding-2:embedContent"))
            .and(header("x-goog-api-key", "test-gem-key-8888"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "embedding": { "values": vec_gem.clone() }
            })))
            .mount(&server)
            .await;

        let env_map = std::collections::BTreeMap::from([
            (
                "AA_TEST_OAI_EMBED_KEY".to_string(),
                "test-oai-key-9999".to_string(),
            ),
            (
                "AA_TEST_GEM_EMBED_KEY".to_string(),
                "test-gem-key-8888".to_string(),
            ),
        ]);

        let openai = OpenAiEmbedder::new(
            Some(&server.uri()),
            None,
            "AA_TEST_OAI_EMBED_KEY",
            Duration::from_secs(5),
        )
        .unwrap()
        .with_test_env(env_map.clone());
        assert_eq!(openai.embed("test openai").await.unwrap(), vec_oai);

        let gemini = GeminiEmbedder::new(
            Some(&server.uri()),
            None,
            "AA_TEST_GEM_EMBED_KEY",
            Duration::from_secs(5),
        )
        .unwrap()
        .with_test_env(env_map.clone());
        assert_eq!(gemini.embed("test gemini").await.unwrap(), vec_gem);

        let missing = OpenAiEmbedder::new(
            Some(&server.uri()),
            None,
            "AA_TEST_MISSING_EMBED_KEY_XYZ",
            Duration::from_secs(5),
        )
        .unwrap()
        .with_test_env(env_map);
        let err = missing.embed("should fail loudly").await.unwrap_err();
        assert!(matches!(err, AgentError::MissingCredential { .. }));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cached_embedder_evicts_oldest_when_bounded_capacity_exceeded() {
        struct CountingEmbedder(AtomicU64);

        #[async_trait]
        impl EmbeddingProvider for CountingEmbedder {
            fn provider_name(&self) -> &'static str {
                "counting"
            }

            fn model_name(&self) -> &str {
                "test"
            }

            async fn embed(&self, _text: &str) -> Result<Vec<f32>, AgentError> {
                let n = self.0.fetch_add(1, Ordering::Relaxed) + 1;
                Ok(sample_vec((n as f32) * 0.01))
            }
        }

        let inner = Arc::new(CountingEmbedder(AtomicU64::new(0)));
        let cached = CachedEmbedder::with_capacity(inner, 2);
        let _ = cached.embed("one").await.unwrap();
        let _ = cached.embed("two").await.unwrap();
        let _ = cached.embed("three").await.unwrap();
        assert_eq!(cached.cache_len(), 2);
        // "one" was evicted; re-embedding triggers a miss.
        let _ = cached.embed("one").await.unwrap();
        assert_eq!(cached.misses(), 4);
    }

    #[test]
    fn resolve_api_key_chain_prefers_env_then_keyring_then_openshell() {
        let from_env = resolve_api_key_chain(
            "gemini",
            "GEMINI_API_KEY",
            || Some("env-key".to_string()),
            || Some("keyring-key".to_string()),
            || Some("openshell-key".to_string()),
        )
        .unwrap();
        assert_eq!(from_env, "env-key");

        let from_keyring = resolve_api_key_chain(
            "gemini",
            "GEMINI_API_KEY",
            || None,
            || Some("keyring-key".to_string()),
            || Some("openshell-key".to_string()),
        )
        .unwrap();
        assert_eq!(from_keyring, "keyring-key");

        let from_openshell = resolve_api_key_chain(
            "gemini",
            "GEMINI_API_KEY",
            || None,
            || None,
            || Some("openshell-key".to_string()),
        )
        .unwrap();
        assert_eq!(from_openshell, "openshell-key");

        let err = resolve_api_key_chain("gemini", "GEMINI_API_KEY", || None, || None, || None)
            .unwrap_err();
        assert!(matches!(err, AgentError::MissingCredential { .. }));
    }

    #[test]
    fn parse_openshell_provider_secret_reads_json_and_kv_and_ignores_redacted() {
        let json_raw = r#"{"name":"gemini","credentials":{"GEMINI_API_KEY":"mock-cred-1234"}}"#;
        assert_eq!(
            parse_openshell_provider_secret(json_raw, "GEMINI_API_KEY").as_deref(),
            Some("mock-cred-1234")
        );

        let kv_raw = "Provider: gemini\nGEMINI_API_KEY=mock-cred-5678\n";
        assert_eq!(
            parse_openshell_provider_secret(kv_raw, "GEMINI_API_KEY").as_deref(),
            Some("mock-cred-5678")
        );

        let redacted_raw = r#"{"credentials":{"GEMINI_API_KEY":"********"}}"#;
        assert_eq!(
            parse_openshell_provider_secret(redacted_raw, "GEMINI_API_KEY"),
            None
        );
    }
}
