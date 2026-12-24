//! Sidecar LLM provider trait and concrete `rustls`-backed clients for
//! Ollama (`/api/chat`), Anthropic (`/v1/messages`), OpenAI (`/chat/completions`),
//! and Gemini (`:generateContent`) reading API keys solely from `LlmConfig::api_key_env`.

use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aa_protocol::config::{LlmConfig, LlmProvider};
use async_trait::async_trait;
use metrics::{counter, histogram};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::embedder::{
    DEFAULT_GEMINI_BASE_URL, DEFAULT_OLLAMA_BASE_URL, DEFAULT_OPENAI_BASE_URL, build_rustls_client,
    read_api_key_env, read_api_key_env_with_openshell, sanitize_error_text, truncate_sanitized,
};
use crate::error::AgentError;

/// Default Anthropic API base URL.
pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";

/// Default Anthropic API version header.
pub const ANTHROPIC_API_VERSION: &str = "2023-06-01";

/// Conversation role for structured sidecar LLM chat messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    /// System instruction message.
    System,
    /// User / harness input message.
    User,
    /// Assistant response message.
    Assistant,
}

impl ChatRole {
    /// Returns the wire lowercase role string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

/// Single chat message supplied to [`SidecarLlm::complete`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Speaker role (`system`, `user`, or `assistant`).
    pub role: ChatRole,
    /// Message text payload.
    pub content: String,
}

impl ChatMessage {
    /// Convenience constructor for a `user` chat message.
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
        }
    }

    /// Convenience constructor for a `system` chat message.
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
        }
    }

    /// Convenience constructor for an `assistant` chat message.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
        }
    }
}

/// Provider-agnostic completion request sent to a [`SidecarLlm`] backend.
#[derive(Debug, Clone, Default)]
pub struct LlmRequest {
    /// Optional system-level instruction prepended/attached per provider API.
    pub system_prompt: Option<String>,
    /// Ordered conversation messages.
    pub messages: Vec<ChatMessage>,
    /// Optional per-request max output token override.
    pub max_tokens: Option<u32>,
    /// Optional per-request temperature override.
    pub temperature: Option<f32>,
    /// Requests structured JSON output when supported by the provider.
    pub json_mode: bool,
}

/// Provider-agnostic completion response returned by [`SidecarLlm::complete`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmResponse {
    /// Generated assistant text content.
    pub content: String,
    /// Model identifier that produced the completion.
    pub model: String,
    /// Prompt token count reported by the provider, if available.
    pub input_tokens: Option<u32>,
    /// Completion token count reported by the provider, if available.
    pub output_tokens: Option<u32>,
}

/// Asynchronous sidecar LLM inference trait implemented by concrete providers.
#[async_trait]
pub trait SidecarLlm: Send + Sync {
    /// Returns the provider backend discriminator.
    fn provider(&self) -> LlmProvider;

    /// Returns the configured model identifier.
    fn model(&self) -> &str;

    /// Executes a single completion request with bounded timeout.
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, AgentError>;
}

/// Ollama chat completion client targeting `POST {base}/api/chat`.
#[derive(Clone, Debug)]
pub struct OllamaLlm {
    base_url: String,
    model: String,
    max_tokens: u32,
    temperature: f32,
    http: reqwest::Client,
}

impl OllamaLlm {
    /// Constructs an [`OllamaLlm`] client from [`LlmConfig`].
    pub fn from_config(config: &LlmConfig) -> Result<Self, AgentError> {
        let base = config
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_OLLAMA_BASE_URL)
            .trim_end_matches('/')
            .to_string();
        let model = require_non_empty_model(&config.model)?;
        let http = build_rustls_client(Duration::from_millis(config.timeout_ms.max(1_000)))?;
        Ok(Self {
            base_url: base,
            model,
            max_tokens: config.max_tokens.max(64),
            temperature: config.temperature,
            http,
        })
    }
}

#[derive(Serialize)]
struct OllamaChatRequest<'a> {
    model: &'a str,
    messages: Vec<OllamaChatMessage<'a>>,
    stream: bool,
    options: OllamaChatOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<&'static str>,
}

#[derive(Serialize)]
struct OllamaChatMessage<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Serialize)]
struct OllamaChatOptions {
    temperature: f32,
    num_predict: u32,
}

#[derive(Deserialize)]
struct OllamaChatResponse {
    message: Option<OllamaChatMsgBody>,
    #[serde(default)]
    prompt_eval_count: Option<u32>,
    #[serde(default)]
    eval_count: Option<u32>,
}

#[derive(Deserialize)]
struct OllamaChatMsgBody {
    content: String,
}

#[async_trait]
impl SidecarLlm for OllamaLlm {
    fn provider(&self) -> LlmProvider {
        LlmProvider::Ollama
    }

    fn model(&self) -> &str {
        &self.model
    }

    #[tracing::instrument(name = "aa_agent.ollama_chat", skip(self, request), fields(model = %self.model))]
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, AgentError> {
        validate_llm_request("ollama", request)?;
        let start = Instant::now();
        let url = format!("{}/api/chat", self.base_url);

        let mut messages = Vec::new();
        if let Some(sys) = request
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            messages.push(OllamaChatMessage {
                role: "system",
                content: sys,
            });
        }
        for msg in &request.messages {
            messages.push(OllamaChatMessage {
                role: msg.role.as_str(),
                content: &msg.content,
            });
        }

        let payload = OllamaChatRequest {
            model: &self.model,
            messages,
            stream: false,
            options: OllamaChatOptions {
                temperature: request.temperature.unwrap_or(self.temperature),
                num_predict: request.max_tokens.unwrap_or(self.max_tokens),
            },
            format: request.json_mode.then_some("json"),
        };

        let resp = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|err| {
                counter!("aa_agent_llm_requests_total", "provider" => "ollama", "status" => "transport_err").increment(1);
                AgentError::Transport {
                    provider: "ollama".to_string(),
                    message: sanitize_error_text(&err.to_string()),
                }
            })?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            counter!("aa_agent_llm_requests_total", "provider" => "ollama", "status" => "http_err")
                .increment(1);
            return Err(AgentError::ProviderStatus {
                provider: "ollama".to_string(),
                status: status.as_u16(),
                body: truncate_sanitized(&body, 256),
            });
        }

        let parsed: OllamaChatResponse = resp.json().await.map_err(|err| AgentError::Decode {
            provider: "ollama".to_string(),
            message: err.to_string(),
        })?;
        let body = parsed.message.ok_or_else(|| AgentError::Decode {
            provider: "ollama".to_string(),
            message: "missing `message` object in Ollama chat response".to_string(),
        })?;

        histogram!("aa_agent_llm_seconds", "provider" => "ollama")
            .record(start.elapsed().as_secs_f64());
        counter!("aa_agent_llm_requests_total", "provider" => "ollama", "status" => "ok")
            .increment(1);
        Ok(LlmResponse {
            content: body.content,
            model: self.model.clone(),
            input_tokens: parsed.prompt_eval_count,
            output_tokens: parsed.eval_count,
        })
    }
}

/// Anthropic Messages API client targeting `POST {base}/v1/messages` and
/// reading its `x-api-key` solely from [`LlmConfig::api_key_env`].
#[derive(Clone)]
pub struct AnthropicLlm {
    base_url: String,
    model: String,
    api_key_env: String,
    max_tokens: u32,
    temperature: f32,
    http: reqwest::Client,
    #[cfg(test)]
    test_env: Option<std::collections::BTreeMap<String, String>>,
}

impl std::fmt::Debug for AnthropicLlm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnthropicLlm")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key_env", &self.api_key_env)
            .finish()
    }
}

impl AnthropicLlm {
    /// Constructs an [`AnthropicLlm`] client reading credentials solely from `config.api_key_env`.
    pub fn from_config(config: &LlmConfig) -> Result<Self, AgentError> {
        let env_name = require_api_key_env_name("anthropic", config.api_key_env.as_deref())?;
        let base = config
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_ANTHROPIC_BASE_URL)
            .trim_end_matches('/')
            .to_string();
        let model = require_non_empty_model(&config.model)?;
        let http = build_rustls_client(Duration::from_millis(config.timeout_ms.max(1_000)))?;
        Ok(Self {
            base_url: base,
            model,
            api_key_env: env_name,
            max_tokens: config.max_tokens.max(64),
            temperature: config.temperature,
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
            return crate::embedder::read_api_key_from_map("anthropic", &self.api_key_env, map);
        }
        read_api_key_env("anthropic", &self.api_key_env)
    }
}

#[derive(Serialize)]
struct AnthropicMessagesRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    temperature: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<&'a str>,
    messages: Vec<AnthropicMsg<'a>>,
}

#[derive(Serialize)]
struct AnthropicMsg<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Deserialize)]
struct AnthropicMessagesResponse {
    content: Vec<AnthropicContentBlock>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
}

#[derive(Deserialize)]
struct AnthropicContentBlock {
    #[serde(rename = "type")]
    block_type: String,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct AnthropicUsage {
    input_tokens: Option<u32>,
    output_tokens: Option<u32>,
}

#[async_trait]
impl SidecarLlm for AnthropicLlm {
    fn provider(&self) -> LlmProvider {
        LlmProvider::Anthropic
    }

    fn model(&self) -> &str {
        &self.model
    }

    #[tracing::instrument(name = "aa_agent.anthropic_messages", skip(self, request), fields(model = %self.model))]
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, AgentError> {
        validate_llm_request("anthropic", request)?;
        let api_key = self.resolve_api_key()?;
        let start = Instant::now();
        let url = format!("{}/v1/messages", self.base_url);

        let mut system_parts = Vec::new();
        if let Some(sys) = request
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            system_parts.push(sys.to_string());
        }
        let mut msgs = Vec::new();
        for msg in &request.messages {
            match msg.role {
                ChatRole::System => system_parts.push(msg.content.clone()),
                ChatRole::User => msgs.push(AnthropicMsg {
                    role: "user",
                    content: &msg.content,
                }),
                ChatRole::Assistant => msgs.push(AnthropicMsg {
                    role: "assistant",
                    content: &msg.content,
                }),
            }
        }
        let merged_system = (!system_parts.is_empty()).then(|| system_parts.join("\n\n"));

        let payload = AnthropicMessagesRequest {
            model: &self.model,
            max_tokens: request.max_tokens.unwrap_or(self.max_tokens),
            temperature: request.temperature.unwrap_or(self.temperature),
            system: merged_system.as_deref(),
            messages: msgs,
        };

        let resp = self
            .http
            .post(&url)
            .header("x-api-key", api_key)
            .header("anthropic-version", ANTHROPIC_API_VERSION)
            .json(&payload)
            .send()
            .await
            .map_err(|err| {
                counter!("aa_agent_llm_requests_total", "provider" => "anthropic", "status" => "transport_err").increment(1);
                AgentError::Transport {
                    provider: "anthropic".to_string(),
                    message: sanitize_error_text(&err.to_string()),
                }
            })?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            counter!("aa_agent_llm_requests_total", "provider" => "anthropic", "status" => "http_err").increment(1);
            return Err(AgentError::ProviderStatus {
                provider: "anthropic".to_string(),
                status: status.as_u16(),
                body: truncate_sanitized(&body, 256),
            });
        }

        let parsed: AnthropicMessagesResponse =
            resp.json().await.map_err(|err| AgentError::Decode {
                provider: "anthropic".to_string(),
                message: err.to_string(),
            })?;

        let text = parsed
            .content
            .into_iter()
            .filter(|b| b.block_type == "text")
            .map(|b| b.text)
            .collect::<Vec<_>>()
            .join("\n");

        histogram!("aa_agent_llm_seconds", "provider" => "anthropic")
            .record(start.elapsed().as_secs_f64());
        counter!("aa_agent_llm_requests_total", "provider" => "anthropic", "status" => "ok")
            .increment(1);
        Ok(LlmResponse {
            content: text,
            model: parsed.model.unwrap_or_else(|| self.model.clone()),
            input_tokens: parsed.usage.as_ref().and_then(|u| u.input_tokens),
            output_tokens: parsed.usage.as_ref().and_then(|u| u.output_tokens),
        })
    }
}

/// OpenAI Chat Completions client targeting `POST {base}/chat/completions`
/// and reading its bearer token solely from [`LlmConfig::api_key_env`].
#[derive(Clone)]
pub struct OpenAiLlm {
    base_url: String,
    model: String,
    api_key_env: String,
    max_tokens: u32,
    temperature: f32,
    http: reqwest::Client,
    #[cfg(test)]
    test_env: Option<std::collections::BTreeMap<String, String>>,
}

impl std::fmt::Debug for OpenAiLlm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiLlm")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key_env", &self.api_key_env)
            .finish()
    }
}

impl OpenAiLlm {
    /// Constructs an [`OpenAiLlm`] client reading credentials solely from `config.api_key_env`.
    pub fn from_config(config: &LlmConfig) -> Result<Self, AgentError> {
        let env_name = require_api_key_env_name("openai", config.api_key_env.as_deref())?;
        let base = config
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_OPENAI_BASE_URL)
            .trim_end_matches('/')
            .to_string();
        let model = require_non_empty_model(&config.model)?;
        let http = build_rustls_client(Duration::from_millis(config.timeout_ms.max(1_000)))?;
        Ok(Self {
            base_url: base,
            model,
            api_key_env: env_name,
            max_tokens: config.max_tokens.max(64),
            temperature: config.temperature,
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
            return crate::embedder::read_api_key_from_map("openai", &self.api_key_env, map);
        }
        read_api_key_env("openai", &self.api_key_env)
    }
}

#[derive(Serialize)]
struct OpenAiChatRequest<'a> {
    model: &'a str,
    messages: Vec<OllamaChatMessage<'a>>,
    max_tokens: u32,
    temperature: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<OpenAiResponseFormat>,
}

#[derive(Serialize)]
struct OpenAiResponseFormat {
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Deserialize)]
struct OpenAiChatResponse {
    choices: Vec<OpenAiChoice>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Option<OpenAiUsage>,
}

#[derive(Deserialize)]
struct OpenAiChoice {
    message: OpenAiChoiceMsg,
}

#[derive(Deserialize)]
struct OpenAiChoiceMsg {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize)]
struct OpenAiUsage {
    prompt_tokens: Option<u32>,
    completion_tokens: Option<u32>,
}

#[async_trait]
impl SidecarLlm for OpenAiLlm {
    fn provider(&self) -> LlmProvider {
        LlmProvider::Openai
    }

    fn model(&self) -> &str {
        &self.model
    }

    #[tracing::instrument(name = "aa_agent.openai_chat", skip(self, request), fields(model = %self.model))]
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, AgentError> {
        validate_llm_request("openai", request)?;
        let api_key = self.resolve_api_key()?;
        let start = Instant::now();
        let url = format!("{}/chat/completions", self.base_url);

        let mut messages = Vec::new();
        if let Some(sys) = request
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            messages.push(OllamaChatMessage {
                role: "system",
                content: sys,
            });
        }
        for msg in &request.messages {
            messages.push(OllamaChatMessage {
                role: msg.role.as_str(),
                content: &msg.content,
            });
        }

        let payload = OpenAiChatRequest {
            model: &self.model,
            messages,
            max_tokens: request.max_tokens.unwrap_or(self.max_tokens),
            temperature: request.temperature.unwrap_or(self.temperature),
            response_format: request.json_mode.then_some(OpenAiResponseFormat {
                kind: "json_object",
            }),
        };

        let resp = self
            .http
            .post(&url)
            .bearer_auth(api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|err| {
                counter!("aa_agent_llm_requests_total", "provider" => "openai", "status" => "transport_err").increment(1);
                AgentError::Transport {
                    provider: "openai".to_string(),
                    message: sanitize_error_text(&err.to_string()),
                }
            })?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            counter!("aa_agent_llm_requests_total", "provider" => "openai", "status" => "http_err")
                .increment(1);
            return Err(AgentError::ProviderStatus {
                provider: "openai".to_string(),
                status: status.as_u16(),
                body: truncate_sanitized(&body, 256),
            });
        }

        let parsed: OpenAiChatResponse = resp.json().await.map_err(|err| AgentError::Decode {
            provider: "openai".to_string(),
            message: err.to_string(),
        })?;
        let first = parsed
            .choices
            .into_iter()
            .next()
            .and_then(|c| c.message.content)
            .ok_or_else(|| AgentError::Decode {
                provider: "openai".to_string(),
                message: "empty `choices[0].message.content` in OpenAI response".to_string(),
            })?;

        histogram!("aa_agent_llm_seconds", "provider" => "openai")
            .record(start.elapsed().as_secs_f64());
        counter!("aa_agent_llm_requests_total", "provider" => "openai", "status" => "ok")
            .increment(1);
        Ok(LlmResponse {
            content: first,
            model: parsed.model.unwrap_or_else(|| self.model.clone()),
            input_tokens: parsed.usage.as_ref().and_then(|u| u.prompt_tokens),
            output_tokens: parsed.usage.as_ref().and_then(|u| u.completion_tokens),
        })
    }
}

/// Google Gemini completion client targeting `POST {base}/models/{model}:generateContent`
/// and reading its API key solely from [`LlmConfig::api_key_env`] via `x-goog-api-key`.
#[derive(Clone)]
pub struct GeminiLlm {
    base_url: String,
    model: String,
    thinking_level: Option<String>,
    api_key_env: String,
    openshell_gateway: Option<String>,
    openshell_provider: Option<String>,
    max_tokens: u32,
    temperature: f32,
    http: reqwest::Client,
    #[cfg(test)]
    test_env: Option<std::collections::BTreeMap<String, String>>,
}

impl std::fmt::Debug for GeminiLlm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiLlm")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("thinking_level", &self.thinking_level)
            .field("api_key_env", &self.api_key_env)
            .finish()
    }
}

impl GeminiLlm {
    /// Constructs a [`GeminiLlm`] client reading credentials solely from `config.api_key_env`.
    pub fn from_config(config: &LlmConfig) -> Result<Self, AgentError> {
        let env_name = require_api_key_env_name("gemini", config.api_key_env.as_deref())?;
        let base = config
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_GEMINI_BASE_URL)
            .trim_end_matches('/')
            .to_string();
        let raw_model = require_non_empty_model(&config.model)?;
        let model = raw_model
            .strip_prefix("models/")
            .unwrap_or(&raw_model)
            .to_string();
        let thinking_level = normalize_thinking_level(config.thinking_level.as_deref())?;
        let http = build_rustls_client(Duration::from_millis(config.timeout_ms.max(1_000)))?;
        Ok(Self {
            base_url: base,
            model,
            thinking_level,
            api_key_env: env_name,
            openshell_gateway: config.openshell_gateway.clone(),
            openshell_provider: config.openshell_provider.clone(),
            max_tokens: config.max_tokens.max(64),
            temperature: config.temperature,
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
            return crate::embedder::read_api_key_from_map("gemini", &self.api_key_env, map);
        }
        read_api_key_env_with_openshell(
            "gemini",
            &self.api_key_env,
            self.openshell_gateway.as_deref(),
            self.openshell_provider.as_deref(),
        )
    }
}

#[derive(Serialize)]
struct GeminiGenerateRequest<'a> {
    contents: Vec<GeminiTurn<'a>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "systemInstruction")]
    system_instruction: Option<GeminiInstruction<'a>>,
    #[serde(rename = "generationConfig")]
    generation_config: GeminiGenerationConfig<'a>,
}

#[derive(Serialize)]
struct GeminiInstruction<'a> {
    parts: [GeminiTextPart<'a>; 1],
}

#[derive(Serialize)]
struct GeminiTurn<'a> {
    role: &'a str,
    parts: [GeminiTextPart<'a>; 1],
}

#[derive(Serialize)]
struct GeminiTextPart<'a> {
    text: &'a str,
}

#[derive(Serialize)]
struct GeminiThinkingConfig<'a> {
    #[serde(rename = "thinkingLevel")]
    thinking_level: &'a str,
}

#[derive(Serialize)]
struct GeminiGenerationConfig<'a> {
    temperature: f32,
    #[serde(rename = "maxOutputTokens")]
    max_output_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none", rename = "responseMimeType")]
    response_mime_type: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "thinkingConfig")]
    thinking_config: Option<GeminiThinkingConfig<'a>>,
}

#[derive(Deserialize)]
struct GeminiGenerateResponse {
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
    #[serde(default, rename = "usageMetadata")]
    usage_metadata: Option<GeminiUsageMetadata>,
}

#[derive(Deserialize)]
struct GeminiCandidate {
    content: GeminiCandidateContent,
}

#[derive(Deserialize)]
struct GeminiCandidateContent {
    #[serde(default)]
    parts: Vec<GeminiCandidatePart>,
}

#[derive(Deserialize)]
struct GeminiCandidatePart {
    #[serde(default)]
    text: String,
    #[serde(default)]
    thought: bool,
}

#[derive(Deserialize)]
struct GeminiUsageMetadata {
    #[serde(rename = "promptTokenCount")]
    prompt_token_count: Option<u32>,
    #[serde(rename = "candidatesTokenCount")]
    candidates_token_count: Option<u32>,
}

#[async_trait]
impl SidecarLlm for GeminiLlm {
    fn provider(&self) -> LlmProvider {
        LlmProvider::Gemini
    }

    fn model(&self) -> &str {
        &self.model
    }

    #[tracing::instrument(name = "aa_agent.gemini_generate", skip(self, request), fields(model = %self.model))]
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, AgentError> {
        validate_llm_request("gemini", request)?;
        let api_key = self.resolve_api_key()?;
        let start = Instant::now();
        let url = format!("{}/models/{}:generateContent", self.base_url, self.model);

        let mut sys_parts = Vec::new();
        if let Some(sys) = request
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sys_parts.push(sys.to_string());
        }

        let mut contents = Vec::new();
        for msg in &request.messages {
            match msg.role {
                ChatRole::System => sys_parts.push(msg.content.clone()),
                ChatRole::User => contents.push(GeminiTurn {
                    role: "user",
                    parts: [GeminiTextPart { text: &msg.content }],
                }),
                ChatRole::Assistant => contents.push(GeminiTurn {
                    role: "model",
                    parts: [GeminiTextPart { text: &msg.content }],
                }),
            }
        }
        let merged_system = (!sys_parts.is_empty()).then(|| sys_parts.join("\n\n"));

        let payload = GeminiGenerateRequest {
            contents,
            system_instruction: merged_system.as_deref().map(|s| GeminiInstruction {
                parts: [GeminiTextPart { text: s }],
            }),
            generation_config: GeminiGenerationConfig {
                temperature: request.temperature.unwrap_or(self.temperature),
                max_output_tokens: request.max_tokens.unwrap_or(self.max_tokens),
                response_mime_type: request.json_mode.then_some("application/json"),
                thinking_config: self
                    .thinking_level
                    .as_deref()
                    .map(|thinking_level| GeminiThinkingConfig { thinking_level }),
            },
        };

        let resp = self
            .http
            .post(&url)
            .header("x-goog-api-key", api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|err| {
                counter!("aa_agent_llm_requests_total", "provider" => "gemini", "status" => "transport_err").increment(1);
                AgentError::Transport {
                    provider: "gemini".to_string(),
                    message: sanitize_error_text(&err.to_string()),
                }
            })?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            counter!("aa_agent_llm_requests_total", "provider" => "gemini", "status" => "http_err")
                .increment(1);
            return Err(AgentError::ProviderStatus {
                provider: "gemini".to_string(),
                status: status.as_u16(),
                body: truncate_sanitized(&body, 256),
            });
        }

        let parsed: GeminiGenerateResponse =
            resp.json().await.map_err(|err| AgentError::Decode {
                provider: "gemini".to_string(),
                message: err.to_string(),
            })?;
        let candidate = parsed
            .candidates
            .into_iter()
            .next()
            .ok_or_else(|| AgentError::Decode {
                provider: "gemini".to_string(),
                message: "empty `candidates` array in Gemini response".to_string(),
            })?;
        let text = candidate
            .content
            .parts
            .into_iter()
            .filter(|p| !p.thought && !p.text.is_empty())
            .map(|p| p.text)
            .collect::<Vec<_>>()
            .join("\n");

        histogram!("aa_agent_llm_seconds", "provider" => "gemini")
            .record(start.elapsed().as_secs_f64());
        counter!("aa_agent_llm_requests_total", "provider" => "gemini", "status" => "ok")
            .increment(1);
        Ok(LlmResponse {
            content: text,
            model: self.model.clone(),
            input_tokens: parsed
                .usage_metadata
                .as_ref()
                .and_then(|u| u.prompt_token_count),
            output_tokens: parsed
                .usage_metadata
                .as_ref()
                .and_then(|u| u.candidates_token_count),
        })
    }
}

/// Headless CLI subprocess LLM backend for `antigravity-cli` (`agy`), `claude-cli`, and `codex-cli`.
///
/// Spawns the configured local CLI with `AA_HOOKS_DISABLED=1` so sidecar extraction
/// never recurses back into `aa hook`, enforces `timeout_ms` with `kill_on_drop(true)`,
/// and unwraps JSON CLI envelopes into [`LlmResponse`].
#[derive(Debug, Clone)]
pub struct CliSubprocessLlm {
    provider: LlmProvider,
    binary: String,
    model: String,
    thinking_level: Option<String>,
    timeout: Duration,
}

impl CliSubprocessLlm {
    /// Constructs a [`CliSubprocessLlm`] for `AntigravityCli`, `ClaudeCli`, or `CodexCli`.
    pub fn from_config(config: &LlmConfig) -> Result<Self, AgentError> {
        let default_bin = match config.provider {
            LlmProvider::AntigravityCli => "agy",
            LlmProvider::ClaudeCli => "claude",
            LlmProvider::CodexCli => "codex",
            other => {
                return Err(AgentError::Config(format!(
                    "CliSubprocessLlm does not support provider {other}"
                )));
            }
        };
        let binary = config
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_bin)
            .to_string();
        let model = require_non_empty_model(&config.model)?;
        let thinking_level = normalize_thinking_level(config.thinking_level.as_deref())?
            .map(|lvl| lvl.to_ascii_lowercase());
        Ok(Self {
            provider: config.provider,
            binary,
            model,
            thinking_level,
            timeout: Duration::from_millis(config.timeout_ms.max(1_000)),
        })
    }

    fn build_prompt_parts(&self, request: &LlmRequest) -> (Option<String>, String) {
        let mut system_parts = Vec::new();
        if let Some(sys) = request
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            system_parts.push(sys.to_string());
        }
        let mut user_parts = Vec::new();
        for msg in &request.messages {
            match msg.role {
                ChatRole::System => system_parts.push(msg.content.clone()),
                ChatRole::User => user_parts.push(msg.content.clone()),
                ChatRole::Assistant => user_parts.push(format!("Assistant:\n{}", msg.content)),
            }
        }
        if request.json_mode {
            system_parts.push("Respond with ONLY valid JSON matching the requested schema.".into());
        }
        let system = (!system_parts.is_empty()).then(|| system_parts.join("\n\n"));
        let user = user_parts.join("\n\n");
        (system, user)
    }
}

#[async_trait]
impl SidecarLlm for CliSubprocessLlm {
    fn provider(&self) -> LlmProvider {
        self.provider
    }

    fn model(&self) -> &str {
        &self.model
    }

    #[tracing::instrument(name = "aa_agent.cli_llm", skip(self, request), fields(provider = %self.provider, model = %self.model))]
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, AgentError> {
        let provider_label = self.provider.as_str();
        validate_llm_request(provider_label, request)?;
        let start = Instant::now();
        let (system_prompt, user_prompt) = self.build_prompt_parts(request);
        let combined_prompt = match system_prompt.as_deref() {
            Some(sys) => format!("{sys}\n\n{user_prompt}"),
            None => user_prompt.clone(),
        };

        let mut cmd = Command::new(&self.binary);
        cmd.kill_on_drop(true)
            .env("AA_HOOKS_DISABLED", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let stdin_payload: Option<String> = match self.provider {
            LlmProvider::AntigravityCli => {
                cmd.args([
                    "--model",
                    &self.model,
                    "--output-format",
                    "json",
                    "--disable-slash-commands",
                    "--print-timeout",
                    &format!("{}s", self.timeout.as_secs().max(5)),
                ]);
                if let Some(ref effort) = self.thinking_level {
                    cmd.args(["--effort", effort]);
                }
                cmd.arg("-p").arg(&combined_prompt).stdin(Stdio::null());
                None
            }
            LlmProvider::ClaudeCli => {
                cmd.args([
                    "-p",
                    "--output-format",
                    "json",
                    "--no-session-persistence",
                    "--model",
                    &self.model,
                ]);
                if let Some(ref effort) = self.thinking_level {
                    cmd.args(["--effort", effort]);
                }
                if let Some(ref sys) = system_prompt {
                    cmd.args(["--system-prompt", sys]);
                }
                cmd.stdin(Stdio::piped());
                Some(user_prompt)
            }
            LlmProvider::CodexCli => {
                cmd.args([
                    "exec",
                    "-m",
                    &self.model,
                    "--skip-git-repo-check",
                    "--color",
                    "never",
                ]);
                if let Some(ref effort) = self.thinking_level {
                    cmd.args(["-c", &format!("model_reasoning_effort=\"{effort}\"")]);
                }
                cmd.arg("-").stdin(Stdio::piped());
                Some(combined_prompt)
            }
            _ => {
                return Err(AgentError::Config(format!(
                    "unsupported CLI provider {}",
                    self.provider
                )));
            }
        };

        let mut child = cmd.spawn().map_err(|err| {
            counter!("aa_agent_llm_requests_total", "provider" => provider_label, "status" => "transport_err").increment(1);
            AgentError::Transport {
                provider: provider_label.to_string(),
                message: format!("failed spawning `{}`: {err}", self.binary),
            }
        })?;

        if let Some(payload) = stdin_payload
            && let Some(mut stdin) = child.stdin.take()
        {
            let _ = stdin.write_all(payload.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }

        let output = tokio::time::timeout(self.timeout, child.wait_with_output())
            .await
            .map_err(|_| {
                counter!("aa_agent_llm_requests_total", "provider" => provider_label, "status" => "timeout").increment(1);
                AgentError::Transport {
                    provider: provider_label.to_string(),
                    message: format!("CLI `{}` timed out after {:?}", self.binary, self.timeout),
                }
            })?
            .map_err(|err| {
                counter!("aa_agent_llm_requests_total", "provider" => provider_label, "status" => "transport_err").increment(1);
                AgentError::Transport {
                    provider: provider_label.to_string(),
                    message: format!("CLI `{}` I/O error: {err}", self.binary),
                }
            })?;

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if !output.status.success() {
            counter!("aa_agent_llm_requests_total", "provider" => provider_label, "status" => "http_err").increment(1);
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(AgentError::ProviderStatus {
                provider: provider_label.to_string(),
                status: u16::try_from(output.status.code().unwrap_or(1).max(1)).unwrap_or(1),
                body: truncate_sanitized(&detail, 256),
            });
        }

        let content = unwrap_cli_json_content(&stdout);
        if content.trim().is_empty() {
            return Err(AgentError::Decode {
                provider: provider_label.to_string(),
                message: "CLI returned empty stdout".to_string(),
            });
        }

        histogram!("aa_agent_llm_seconds", "provider" => provider_label)
            .record(start.elapsed().as_secs_f64());
        counter!("aa_agent_llm_requests_total", "provider" => provider_label, "status" => "ok")
            .increment(1);
        Ok(LlmResponse {
            content,
            model: self.model.clone(),
            input_tokens: None,
            output_tokens: None,
        })
    }
}

fn unwrap_cli_json_content(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(extracted) = extract_cli_envelope_text(&val)
    {
        return extracted;
    }
    // Some CLIs print warnings before a trailing JSON object; parse from the last `{`.
    if let Some(idx) = trimmed.rfind('{')
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&trimmed[idx..])
        && let Some(extracted) = extract_cli_envelope_text(&val)
    {
        return extracted;
    }
    trimmed.to_string()
}

fn extract_cli_envelope_text(val: &serde_json::Value) -> Option<String> {
    for key in ["response", "result", "text", "content", "output"] {
        if let Some(s) = val.get(key).and_then(serde_json::Value::as_str)
            && !s.trim().is_empty()
        {
            return Some(s.trim().to_string());
        }
    }
    None
}

fn normalize_thinking_level(raw: Option<&str>) -> Result<Option<String>, AgentError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let upper = trimmed.to_ascii_uppercase();
    match upper.as_str() {
        "MINIMAL" | "LOW" | "MEDIUM" | "HIGH" | "XHIGH" => Ok(Some(upper)),
        other => Err(AgentError::Config(format!(
            "unsupported llm.thinking_level {other:?}; expected minimal|low|medium|high|xhigh"
        ))),
    }
}

/// Builds a concrete [`SidecarLlm`] backend from [`LlmConfig`], returning an
/// error if credentials env var configuration or TLS setup is invalid.
pub fn build_sidecar_llm(config: &LlmConfig) -> Result<Arc<dyn SidecarLlm>, AgentError> {
    match config.provider {
        LlmProvider::Ollama => Ok(Arc::new(OllamaLlm::from_config(config)?)),
        LlmProvider::Anthropic => Ok(Arc::new(AnthropicLlm::from_config(config)?)),
        LlmProvider::Openai => Ok(Arc::new(OpenAiLlm::from_config(config)?)),
        LlmProvider::Gemini => Ok(Arc::new(GeminiLlm::from_config(config)?)),
        LlmProvider::AntigravityCli | LlmProvider::ClaudeCli | LlmProvider::CodexCli => {
            Ok(Arc::new(CliSubprocessLlm::from_config(config)?))
        }
    }
}

fn require_non_empty_model(model: &str) -> Result<String, AgentError> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Err(AgentError::Config(
            "llm.model must not be empty".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn require_api_key_env_name(provider: &str, env_var: Option<&str>) -> Result<String, AgentError> {
    let trimmed = env_var
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentError::Config(format!(
                "llm.api_key_env must be set for {provider} provider"
            ))
        })?;
    Ok(trimmed.to_string())
}

fn validate_llm_request(provider: &str, request: &LlmRequest) -> Result<(), AgentError> {
    let has_non_empty = request
        .messages
        .iter()
        .any(|m| !m.content.trim().is_empty());
    if !has_non_empty {
        return Err(AgentError::InvalidInput(format!(
            "{provider} request requires at least one non-empty message"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn all_four_sidecar_llm_providers_complete_cleanly_via_wiremock() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = MockServer::builder().listener(listener).start().await;

        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": { "role": "assistant", "content": "{\"facts\":[\"ollama ok\"]}" },
                "prompt_eval_count": 12,
                "eval_count": 8
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(header("x-api-key", "ant-secret-123"))
            .and(header("anthropic-version", ANTHROPIC_API_VERSION))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "model": "claude-sonnet-4-6",
                "content": [{ "type": "text", "text": "{\"facts\":[\"anthropic ok\"]}" }],
                "usage": { "input_tokens": 20, "output_tokens": 10 }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(header("authorization", "Bearer oai-secret-456"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "model": "gpt-5",
                "choices": [{ "message": { "role": "assistant", "content": "{\"facts\":[\"openai ok\"]}" } }],
                "usage": { "prompt_tokens": 18, "completion_tokens": 9 }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/models/gemini-2.5-flash:generateContent"))
            .and(header("x-goog-api-key", "gem-secret-789"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "candidates": [{
                    "content": { "parts": [{ "text": "{\"facts\":[\"gemini ok\"]}" }] }
                }],
                "usageMetadata": { "promptTokenCount": 14, "candidatesTokenCount": 7 }
            })))
            .mount(&server)
            .await;

        let req = LlmRequest {
            system_prompt: Some("Extract JSON".to_string()),
            messages: vec![ChatMessage::user("hello")],
            max_tokens: Some(128),
            temperature: Some(0.1),
            json_mode: true,
        };

        let env_map = BTreeMap::from([
            ("AA_TEST_ANT_KEY".to_string(), "ant-secret-123".to_string()),
            ("AA_TEST_OAI_KEY".to_string(), "oai-secret-456".to_string()),
            ("AA_TEST_GEM_KEY".to_string(), "gem-secret-789".to_string()),
        ]);

        let ollama = OllamaLlm::from_config(&LlmConfig {
            provider: LlmProvider::Ollama,
            model: "gemma4:e4b".to_string(),
            base_url: Some(server.uri()),
            ..Default::default()
        })
        .unwrap();
        let r_ol = ollama.complete(&req).await.unwrap();
        assert!(r_ol.content.contains("ollama ok"));

        let anthropic = AnthropicLlm::from_config(&LlmConfig {
            provider: LlmProvider::Anthropic,
            model: "claude-sonnet-4-6".to_string(),
            base_url: Some(server.uri()),
            api_key_env: Some("AA_TEST_ANT_KEY".to_string()),
            ..Default::default()
        })
        .unwrap()
        .with_test_env(env_map.clone());
        let r_ant = anthropic.complete(&req).await.unwrap();
        assert!(r_ant.content.contains("anthropic ok"));

        let openai = OpenAiLlm::from_config(&LlmConfig {
            provider: LlmProvider::Openai,
            model: "gpt-5".to_string(),
            base_url: Some(server.uri()),
            api_key_env: Some("AA_TEST_OAI_KEY".to_string()),
            ..Default::default()
        })
        .unwrap()
        .with_test_env(env_map.clone());
        let r_oai = openai.complete(&req).await.unwrap();
        assert!(r_oai.content.contains("openai ok"));

        let gemini = GeminiLlm::from_config(&LlmConfig {
            provider: LlmProvider::Gemini,
            model: "gemini-2.5-flash".to_string(),
            base_url: Some(server.uri()),
            api_key_env: Some("AA_TEST_GEM_KEY".to_string()),
            ..Default::default()
        })
        .unwrap()
        .with_test_env(env_map);
        let r_gem = gemini.complete(&req).await.unwrap();
        assert!(r_gem.content.contains("gemini ok"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cloud_llms_fail_loudly_when_api_key_env_missing_or_unset() {
        let err_cfg = AnthropicLlm::from_config(&LlmConfig {
            provider: LlmProvider::Anthropic,
            model: "claude-sonnet-4-6".to_string(),
            api_key_env: None,
            ..Default::default()
        })
        .unwrap_err();
        assert!(matches!(err_cfg, AgentError::Config(_)));

        let ant = AnthropicLlm::from_config(&LlmConfig {
            provider: LlmProvider::Anthropic,
            model: "claude-sonnet-4-6".to_string(),
            api_key_env: Some("AA_TEST_UNSET_KEY".to_string()),
            ..Default::default()
        })
        .unwrap()
        .with_test_env(BTreeMap::new());
        let err_cred = ant
            .complete(&LlmRequest {
                messages: vec![ChatMessage::user("hi")],
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(err_cred, AgentError::MissingCredential { .. }));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gemini_sends_thinking_level_and_skips_thought_parts() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/models/gemini-4-hydrogen:generateContent"))
            .and(header("x-goog-api-key", "gem-h2-key"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "generationConfig": {
                    "thinkingConfig": {
                        "thinkingLevel": "MEDIUM"
                    }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "candidates": [{
                    "content": {
                        "parts": [
                            { "text": "internal chain of thought", "thought": true },
                            { "text": "{\"facts\":[\"hydrogen medium ok\"]}" }
                        ]
                    }
                }],
                "usageMetadata": { "promptTokenCount": 10, "candidatesTokenCount": 6 }
            })))
            .mount(&server)
            .await;

        let gemini = GeminiLlm::from_config(&LlmConfig {
            provider: LlmProvider::Gemini,
            model: "gemini-4-hydrogen".to_string(),
            thinking_level: Some("medium".to_string()),
            base_url: Some(server.uri()),
            api_key_env: Some("AA_TEST_GEM_H2".to_string()),
            ..Default::default()
        })
        .unwrap()
        .with_test_env(BTreeMap::from([(
            "AA_TEST_GEM_H2".to_string(),
            "gem-h2-key".to_string(),
        )]));

        let resp = gemini
            .complete(&LlmRequest {
                system_prompt: Some("Extract JSON".to_string()),
                messages: vec![ChatMessage::user("remember rustls")],
                json_mode: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(resp.content, "{\"facts\":[\"hydrogen medium ok\"]}");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cli_subprocess_llms_support_gemini_claude_and_codex() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("aa-cli-llm-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("mock-cli.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nif [ \"$AA_HOOKS_DISABLED\" != \"1\" ]; then echo missing-hook-guard >&2; exit 2; fi\nprintf '{\"result\":\"{\\\\\"facts\\\\\":[\\\\\"cli ok\\\\\"]}\"}\\n'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let req = LlmRequest {
            system_prompt: Some("Extract JSON".to_string()),
            messages: vec![ChatMessage::user("hello")],
            json_mode: true,
            ..Default::default()
        };

        for (provider, model) in [
            (LlmProvider::AntigravityCli, "gemini-4-hydrogen-medium"),
            (LlmProvider::ClaudeCli, "claude-haiku-5-5"),
            (LlmProvider::CodexCli, "gpt-6.2-luna"),
        ] {
            let llm = build_sidecar_llm(&LlmConfig {
                provider,
                model: model.to_string(),
                thinking_level: Some("medium".to_string()),
                base_url: Some(script.to_string_lossy().into_owned()),
                timeout_ms: 5_000,
                ..Default::default()
            })
            .unwrap();
            let out = llm.complete(&req).await.unwrap();
            assert_eq!(out.content, "{\"facts\":[\"cli ok\"]}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
