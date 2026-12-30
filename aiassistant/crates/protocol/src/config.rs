//! Layered TOML and environment configuration for `agentic-assistant`.
//! Precedence from lowest to highest: built-in defaults, user-global config
//! (`~/.config/agentic-assistant/config.toml`), workspace config
//! (`<workspace>/.agentic-assistant.toml`), and `AA_*` environment variables.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::enums::HarnessKind;

/// Relative filename for user-global configuration under XDG config home.
pub const GLOBAL_CONFIG_REL_PATH: &str = "agentic-assistant/config.toml";

/// Filename for workspace-local configuration overrides.
pub const WORKSPACE_CONFIG_FILE: &str = ".agentic-assistant.toml";

/// Errors returned while loading, merging, or validating [`AssistantConfig`].
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// Reading an existing configuration file failed.
    #[error("failed to read config file {path}: {source}")]
    Io {
        /// Path of the unreadable config file.
        path: PathBuf,
        /// Underlying filesystem I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Parsing TOML syntax or schema failed.
    #[error("failed to parse config TOML ({origin}): {message}")]
    Toml {
        /// File path or logical origin label.
        origin: String,
        /// Detailed TOML parse or deserialization failure.
        message: String,
    },
    /// An `AA_*` environment override contained an invalid value.
    #[error("invalid environment override {key}={value:?}: {reason}")]
    InvalidEnv {
        /// Environment variable name.
        key: String,
        /// Raw environment value (never logged for secret fields).
        value: String,
        /// Parse or validation reason.
        reason: String,
    },
    /// Cross-field semantic validation failed.
    #[error("invalid configuration: {0}")]
    Validation(String),
}

/// Independent assistant persona toggles (`ea`, `tpm`, and `dev`) allowing
/// Executive Assistant workflows, TPM/Architect governance, and top-level Dev code graph monitoring.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModesConfig {
    /// Enables Executive Assistant mode (preferences, facts, notes, recall, handoffs — less graphed).
    pub ea: bool,
    /// Enables Technical Program Manager / Architect mode (Kanban, issues, rules, doc watches, lessons — less graphed).
    pub tpm: bool,
    /// Enables Developer / Codebase Intelligence mode (top-level code structure, libraries, metadata & relationship graph).
    pub dev: bool,
}

impl Default for ModesConfig {
    fn default() -> Self {
        Self {
            ea: true,
            tpm: true,
            dev: true,
        }
    }
}

/// Sidecar server listener, storage, TLS, and metrics configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    /// TCP socket address for the gRPC `AssistantService` listener.
    pub grpc_bind_addr: String,
    /// Optional TCP socket address for health/dashboard endpoints when enabled.
    pub http_bind_addr: String,
    /// Optional Unix domain socket path for local IPC gRPC transport.
    pub unix_socket_path: Option<PathBuf>,
    /// Environment variable name supplying the PostgreSQL connection string.
    pub database_url_env: String,
    /// Optional server TLS certificate PEM path (ECC P-256).
    pub tls_cert_path: Option<PathBuf>,
    /// Optional server TLS private key PEM path.
    pub tls_key_path: Option<PathBuf>,
    /// Optional CA bundle PEM path for mTLS / SPIFFE client verification.
    pub tls_ca_path: Option<PathBuf>,
    /// Per-RPC server execution timeout in milliseconds.
    pub request_timeout_ms: u64,
    /// Maximum concurrent HTTP/2 gRPC streams per connection.
    pub max_concurrent_streams: u32,
    /// Loopback Prometheus scrape listener port (overridden by `AA_METRICS_PORT`).
    pub metrics_port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            grpc_bind_addr: "127.0.0.1:50055".to_string(),
            http_bind_addr: "127.0.0.1:3847".to_string(),
            unix_socket_path: None,
            database_url_env: "DATABASE_URL".to_string(),
            tls_cert_path: None,
            tls_key_path: None,
            tls_ca_path: None,
            request_timeout_ms: 30_000,
            max_concurrent_streams: 256,
            metrics_port: 9090,
        }
    }
}

/// Thin wrapper client configuration for hooks, MCP stdio server, LSP, and CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WrapperConfig {
    /// Target gRPC endpoint URL for the `agentic-assistant` sidecar.
    pub server_endpoint: String,
    /// Optional Unix domain socket path preferred over TCP when present.
    pub unix_socket_path: Option<PathBuf>,
    /// Localhost bind address (`IP:PORT`) for the `aia edge` HTTPS WebSocket listener.
    pub edge_bind_addr: String,
    /// `wss://` endpoint URL used by hooks, CLI, MCP, and LSP to connect to `aia edge`.
    pub edge_endpoint: String,
    /// Optional TLS server leaf certificate PEM path for `aia edge`.
    pub edge_tls_cert_path: Option<PathBuf>,
    /// Optional TLS server leaf private key PEM path for `aia edge`.
    pub edge_tls_key_path: Option<PathBuf>,
    /// Optional local CA certificate PEM path trusted by `aia edge` clients.
    pub edge_tls_ca_path: Option<PathBuf>,
    /// Explicit opt-in required to bind `aia edge` on a non-loopback address (e.g. VMM bridge).
    pub edge_allow_non_loopback: bool,
    /// Connection establishment timeout in milliseconds.
    pub connect_timeout_ms: u64,
    /// Unary gRPC call timeout in milliseconds.
    pub request_timeout_ms: u64,
    /// Local edge snapshot cache TTL in seconds.
    pub edge_cache_ttl_secs: u64,
    /// Enables the LSP evaluation bridge in editor integrations.
    pub enable_lsp: bool,
    /// Enables the MCP stdio tool bridge.
    pub enable_mcp: bool,
    /// Default harness kind reported when caller does not specify one.
    pub default_harness: HarnessKind,
}

impl Default for WrapperConfig {
    fn default() -> Self {
        Self {
            server_endpoint: "http://127.0.0.1:50055".to_string(),
            unix_socket_path: None,
            edge_bind_addr: "127.0.0.1:3848".to_string(),
            edge_endpoint: "wss://127.0.0.1:3848/v1/ws".to_string(),
            edge_tls_cert_path: None,
            edge_tls_key_path: None,
            edge_tls_ca_path: None,
            edge_allow_non_loopback: false,
            connect_timeout_ms: 2_000,
            request_timeout_ms: 5_000,
            edge_cache_ttl_secs: 30,
            enable_lsp: true,
            enable_mcp: true,
            default_harness: HarnessKind::GenericMcp,
        }
    }
}

/// Supported LLM provider backends for sidecar synthesis and distillation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LlmProvider {
    /// Local or self-hosted Ollama inference endpoint.
    #[default]
    Ollama,
    /// Anthropic Messages API (BYOK Enterprise / user key).
    #[serde(alias = "claude")]
    Anthropic,
    /// OpenAI Responses/Chat Completions API.
    Openai,
    /// Google Gemini REST API (`GEMINI_API_KEY`).
    Gemini,
    /// Local authenticated Antigravity (`agy`) CLI subprocess (no API key required).
    #[serde(
        rename = "antigravity-cli",
        alias = "antigravity_cli",
        alias = "agy-cli",
        alias = "agy",
        alias = "gemini-cli",
        alias = "gemini_cli"
    )]
    AntigravityCli,
    /// Local authenticated `claude -p` CLI subprocess (no API key required).
    #[serde(rename = "claude-cli", alias = "claude_cli")]
    ClaudeCli,
    /// Local authenticated `codex exec` CLI subprocess (no API key required).
    #[serde(rename = "codex-cli", alias = "codex_cli")]
    CodexCli,
}

impl LlmProvider {
    /// Returns the canonical lowercase provider identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::Anthropic => "anthropic",
            Self::Openai => "openai",
            Self::Gemini => "gemini",
            Self::AntigravityCli => "antigravity-cli",
            Self::ClaudeCli => "claude-cli",
            Self::CodexCli => "codex-cli",
        }
    }
}

impl fmt::Display for LlmProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for LlmProvider {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ollama" => Ok(Self::Ollama),
            "anthropic" | "claude" => Ok(Self::Anthropic),
            "openai" => Ok(Self::Openai),
            "gemini" => Ok(Self::Gemini),
            "antigravity-cli" | "antigravity_cli" | "agy-cli" | "agy" | "gemini-cli"
            | "gemini_cli" => Ok(Self::AntigravityCli),
            "claude-cli" | "claude_cli" => Ok(Self::ClaudeCli),
            "codex-cli" | "codex_cli" => Ok(Self::CodexCli),
            other => Err(format!(
                "unsupported llm provider {other:?}; expected ollama|anthropic|openai|gemini|antigravity-cli|claude-cli|codex-cli"
            )),
        }
    }
}

/// Sidecar LLM synthesis configuration (provider selection and env key reference).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    /// Enables sidecar LLM synthesis (also subject to `disable-sidecar-llm` flag).
    pub enabled: bool,
    /// Active LLM backend provider.
    pub provider: LlmProvider,
    /// Model identifier passed to the configured provider.
    pub model: String,
    /// Optional thinking/reasoning effort level (e.g. `minimal`, `low`, `medium`, `high`, `xhigh`).
    pub thinking_level: Option<String>,
    /// Optional provider base URL override (e.g. `http://127.0.0.1:11434`, or CLI binary path for `*-cli` providers).
    pub base_url: Option<String>,
    /// Environment variable name holding the provider API key (never a literal secret).
    /// Also used as the account key when resolving secrets from the OS keychain or OpenShell gateway.
    pub api_key_env: Option<String>,
    /// Optional OpenShell gateway name or endpoint URL for provider credential lookup.
    pub openshell_gateway: Option<String>,
    /// Optional OpenShell provider name (defaults to `provider.as_str()` when omitted).
    pub openshell_provider: Option<String>,
    /// Completion timeout in milliseconds.
    pub timeout_ms: u64,
    /// Maximum output tokens per synthesis call.
    pub max_tokens: u32,
    /// Sampling temperature in `[0.0, 2.0]`.
    pub temperature: f32,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            provider: LlmProvider::Ollama,
            model: "gemma4:e4b".to_string(),
            thinking_level: None,
            base_url: Some("http://127.0.0.1:11434".to_string()),
            api_key_env: None,
            openshell_gateway: None,
            openshell_provider: None,
            timeout_ms: 15_000,
            max_tokens: 2_048,
            temperature: 0.2,
        }
    }
}

/// Authentication mode controlling local vs OIDC/JWT token validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    /// Single-user loopback/socket local mode scoped to default tenant/team.
    #[default]
    Local,
    /// Team/Enterprise OIDC + JWT validation with strict tenant isolation.
    Oidc,
}

impl AuthMode {
    /// Returns the canonical lowercase auth mode identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Oidc => "oidc",
        }
    }
}

impl fmt::Display for AuthMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AuthMode {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" => Ok(Self::Local),
            "oidc" => Ok(Self::Oidc),
            other => Err(format!(
                "unsupported auth mode {other:?}; expected local|oidc"
            )),
        }
    }
}

/// Authentication, OIDC discovery, and default tenant/team scoping settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthConfig {
    /// Active authentication mode (`local` or `oidc`).
    pub mode: AuthMode,
    /// OIDC issuer URL required when `mode = "oidc"`.
    pub issuer_url: Option<String>,
    /// OIDC client identifier required when `mode = "oidc"`.
    pub client_id: Option<String>,
    /// Expected JWT `aud` claim required when `mode = "oidc"`.
    pub audience: Option<String>,
    /// Default tenant slug resolved into a UUID at the server boundary in local mode.
    pub default_tenant_slug: String,
    /// Default team slug resolved into a UUID at the server boundary in local mode.
    pub default_team_slug: String,
    /// OIDC scopes requested during interactive or machine token acquisition.
    pub scopes: Vec<String>,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            mode: AuthMode::Local,
            issuer_url: None,
            client_id: None,
            audience: None,
            default_tenant_slug: "default".to_string(),
            default_team_slug: "default".to_string(),
            scopes: vec![
                "openid".to_string(),
                "profile".to_string(),
                "assistant:read".to_string(),
                "assistant:write".to_string(),
            ],
        }
    }
}

/// Lifecycle hook recall budget, timeout, and automated check settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HooksConfig {
    /// Maximum estimated token budget injected during prompt/session recall.
    pub recall_token_budget: u32,
    /// Synchronous hook round-trip timeout in milliseconds.
    pub sync_timeout_ms: u64,
    /// Automatically creates/updates Kanban tasks from detected plan/TODO changes.
    pub auto_kanban: bool,
    /// Emits stale-documentation warnings on Stop hooks when doc watches trigger.
    pub stop_nag_docs: bool,
    /// Emits architectural-rule warnings on Stop hooks when diagnostics remain open.
    pub stop_nag_arch: bool,
    /// Seconds to keep completed (`done`) Kanban tasks visible before aging off (`0` disables age-off).
    pub done_retention_secs: u64,
}

impl Default for HooksConfig {
    fn default() -> Self {
        Self {
            recall_token_budget: 1_500,
            sync_timeout_ms: 1_200,
            auto_kanban: true,
            stop_nag_docs: true,
            stop_nag_arch: true,
            done_retention_secs: 300,
        }
    }
}

/// MCP tool-surface exposure toggles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpConfig {
    /// Exposes only the ultra-compact Code-Mode programmatic MCP tools (`aa_discover`, `aa_exec`)
    /// in `tools/list` to minimize token overhead (direct `assistant`/`mem0` calls remain accepted).
    pub code_mode: bool,
    /// Exposes only the single universal `assistant_action` tool when `true`.
    pub universal_tool_only: bool,
    /// Exposes Mem0-compatible `add_memory`/`search_memories` aliases when `true`.
    pub compat_mem0_tools: bool,
    /// Exposes Kanban-compatible task management tool aliases when `true`.
    pub compat_kanban_tools: bool,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            code_mode: false,
            universal_tool_only: false,
            compat_mem0_tools: true,
            compat_kanban_tools: true,
        }
    }
}

/// Periodic skill and lesson distillation settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DistillConfig {
    /// Enables background/periodic distillation runs.
    pub enabled: bool,
    /// Interval in seconds between scheduled distillation sweeps.
    pub interval_secs: u64,
    /// Default lookback window in hours for signal aggregation.
    pub lookback_hours: u32,
    /// Minimum corroborating signals required to emit a distilled lesson or package.
    pub min_signal_count: u32,
    /// Allows distillation runs to emit candidate `RuleProposal` entries.
    pub auto_propose_rules: bool,
    /// Minimum confidence threshold in `[0.0, 1.0]` for emitted proposals.
    pub min_confidence: f32,
}

impl Default for DistillConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: 3_600,
            lookback_hours: 24,
            min_signal_count: 3,
            auto_propose_rules: true,
            min_confidence: 0.75,
        }
    }
}

/// Complete resolved `agentic-assistant` configuration across all layers.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AssistantConfig {
    /// Independent EA and TPM operational mode toggles.
    pub modes: ModesConfig,
    /// Sidecar gRPC/HTTP server configuration.
    pub server: ServerConfig,
    /// Client wrapper configuration (hooks, MCP, LSP, CLI).
    pub wrapper: WrapperConfig,
    /// Sidecar LLM provider and synthesis configuration.
    pub llm: LlmConfig,
    /// Authentication and tenant/team scoping configuration.
    pub auth: AuthConfig,
    /// Hook recall, timing, and stop-check settings.
    pub hooks: HooksConfig,
    /// MCP tool compatibility flags.
    pub mcp: McpConfig,
    /// Lesson and skill-package distillation settings.
    pub distill: DistillConfig,
}

impl AssistantConfig {
    /// Resolves the default user-global configuration file path (`~/.config/agentic-assistant/config.toml`).
    pub fn default_global_path() -> Option<PathBuf> {
        dirs::config_dir().map(|dir| dir.join(GLOBAL_CONFIG_REL_PATH))
    }

    /// Resolves the workspace configuration path (`<workspace>/.agentic-assistant.toml`).
    pub fn workspace_path(workspace_root: &Path) -> PathBuf {
        workspace_root.join(WORKSPACE_CONFIG_FILE)
    }

    /// Loads configuration from `~/.config/agentic-assistant/config.toml`,
    /// `<workspace>/.agentic-assistant.toml` (or an explicit config `.toml` file),
    /// and `AA_*` env vars, running full validation.
    pub fn load(workspace_or_config: Option<&Path>) -> Result<Self, ConfigError> {
        let cfg = match workspace_or_config {
            Some(path) if is_explicit_config_file(path) => {
                Self::load_unvalidated(Some(path), None)?
            }
            other => Self::load_unvalidated(None, other)?,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Loads configuration layers (`global`, optional `workspace_root`, optional `--config`
    /// override, and `AA_*` env vars) without running [`Self::validate`], allowing callers
    /// to apply CLI flag overrides before validating.
    pub fn load_unvalidated(
        config_override: Option<&Path>,
        workspace_root: Option<&Path>,
    ) -> Result<Self, ConfigError> {
        let global_path = Self::default_global_path();
        let env_map: BTreeMap<String, String> = std::env::vars()
            .filter(|(k, _)| k.starts_with("AA_"))
            .collect();

        Self::load_layers_unvalidated(
            global_path.as_deref(),
            config_override,
            workspace_root,
            &env_map,
        )
    }

    fn load_layers_unvalidated(
        global_path: Option<&Path>,
        config_override: Option<&Path>,
        workspace_root: Option<&Path>,
        env_vars: &BTreeMap<String, String>,
    ) -> Result<Self, ConfigError> {
        let mut layers: Vec<(String, String)> = Vec::new();
        if let Some(path) = global_path
            && let Some(raw) = read_optional_file(path)?
        {
            layers.push((path.display().to_string(), raw));
        }

        match config_override {
            Some(cfg_path) => {
                if !cfg_path.exists() {
                    return Err(ConfigError::Io {
                        path: cfg_path.to_path_buf(),
                        source: std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            "explicit config path does not exist",
                        ),
                    });
                }
                if cfg_path.is_dir() {
                    let ws_file = Self::workspace_path(cfg_path);
                    if let Some(raw) = read_optional_file(&ws_file)? {
                        layers.push((ws_file.display().to_string(), raw));
                    }
                } else {
                    if let Some(ws) = workspace_root {
                        let ws_file = Self::workspace_path(ws);
                        if ws_file != cfg_path
                            && let Some(raw) = read_optional_file(&ws_file)?
                        {
                            layers.push((ws_file.display().to_string(), raw));
                        }
                    }
                    let raw = fs::read_to_string(cfg_path).map_err(|source| ConfigError::Io {
                        path: cfg_path.to_path_buf(),
                        source,
                    })?;
                    layers.push((cfg_path.display().to_string(), raw));
                }
            }
            None => {
                if let Some(ws) = workspace_root {
                    let ws_file = Self::workspace_path(ws);
                    if let Some(raw) = read_optional_file(&ws_file)? {
                        layers.push((ws_file.display().to_string(), raw));
                    }
                }
            }
        }

        Self::from_layer_sources(&layers, env_vars, false)
    }

    /// Loads configuration from explicit file paths and an explicit environment map,
    /// enabling deterministic unit tests without mutating process env vars.
    pub fn load_from_paths(
        global_path: Option<&Path>,
        workspace_path: Option<&Path>,
        env_vars: &BTreeMap<String, String>,
    ) -> Result<Self, ConfigError> {
        let global_raw = match global_path {
            Some(path) => read_optional_file(path)?,
            None => None,
        };
        let workspace_raw = match workspace_path {
            Some(path) => read_optional_file(path)?,
            None => None,
        };

        Self::from_sources(
            global_raw.as_deref(),
            global_path
                .map(|p| p.display().to_string())
                .as_deref()
                .unwrap_or("global"),
            workspace_raw.as_deref(),
            workspace_path
                .map(|p| p.display().to_string())
                .as_deref()
                .unwrap_or("workspace"),
            env_vars,
        )
    }

    /// Parses and deep-merges optional global and workspace TOML strings, applies
    /// `AA_*` overrides, and validates the final [`AssistantConfig`].
    pub fn from_sources(
        global_toml: Option<&str>,
        global_origin: &str,
        workspace_toml: Option<&str>,
        workspace_origin: &str,
        env_vars: &BTreeMap<String, String>,
    ) -> Result<Self, ConfigError> {
        let mut layers: Vec<(String, String)> = Vec::new();
        if let Some(raw) = global_toml {
            layers.push((global_origin.to_string(), raw.to_string()));
        }
        if let Some(raw) = workspace_toml {
            layers.push((workspace_origin.to_string(), raw.to_string()));
        }
        Self::from_layer_sources(&layers, env_vars, true)
    }

    fn from_layer_sources(
        layers: &[(String, String)],
        env_vars: &BTreeMap<String, String>,
        validate: bool,
    ) -> Result<Self, ConfigError> {
        let mut merged =
            toml::Value::try_from(Self::default()).map_err(|err| ConfigError::Toml {
                origin: "defaults".to_string(),
                message: err.to_string(),
            })?;

        for (origin, raw) in layers {
            let parsed: toml::Value = toml::from_str(raw).map_err(|err| ConfigError::Toml {
                origin: origin.clone(),
                message: err.to_string(),
            })?;
            deep_merge_toml(&mut merged, parsed);
        }

        let mut config: Self = merged.try_into().map_err(|err| ConfigError::Toml {
            origin: "merged".to_string(),
            message: err.to_string(),
        })?;

        config.apply_env_overrides(env_vars)?;
        if validate {
            config.validate()?;
        }
        Ok(config)
    }

    /// Validates cross-field constraints and ranges after all config layers merge.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.validate_with_options(true)
    }

    /// Validates cross-field constraints and ranges, optionally skipping `wrapper.edge_bind_addr`
    /// checks when a subcommand does not launch `aia edge` (e.g. `aia serve --no-edge`).
    pub fn validate_with_options(&self, validate_edge_bind: bool) -> Result<(), ConfigError> {
        if self.server.grpc_bind_addr.trim().is_empty() {
            return Err(ConfigError::Validation(
                "server.grpc_bind_addr must not be empty".to_string(),
            ));
        }
        if self.server.metrics_port == 0 {
            return Err(ConfigError::Validation(
                "server.metrics_port must be > 0".to_string(),
            ));
        }
        if self.wrapper.server_endpoint.trim().is_empty() && self.wrapper.unix_socket_path.is_none()
        {
            return Err(ConfigError::Validation(
                "wrapper requires server_endpoint or unix_socket_path".to_string(),
            ));
        }
        if !self.wrapper.edge_endpoint.trim().starts_with("wss://") {
            return Err(ConfigError::Validation(
                "wrapper.edge_endpoint must use wss:// (plaintext ws:// or http:// is forbidden)"
                    .to_string(),
            ));
        }
        if validate_edge_bind {
            let edge_addr: std::net::SocketAddr =
                self.wrapper.edge_bind_addr.trim().parse().map_err(|err| {
                    ConfigError::Validation(format!(
                        "invalid wrapper.edge_bind_addr {:?}: {err}",
                        self.wrapper.edge_bind_addr
                    ))
                })?;
            if !edge_addr.ip().is_loopback() && !self.wrapper.edge_allow_non_loopback {
                return Err(ConfigError::Validation(format!(
                    "wrapper.edge_bind_addr {:?} must be loopback unless wrapper.edge_allow_non_loopback=true",
                    self.wrapper.edge_bind_addr
                )));
            }
        }
        if self.llm.enabled && self.llm.model.trim().is_empty() {
            return Err(ConfigError::Validation(
                "llm.model must not be empty when llm.enabled=true".to_string(),
            ));
        }
        if !(0.0..=2.0).contains(&self.llm.temperature) {
            return Err(ConfigError::Validation(
                "llm.temperature must be in [0.0, 2.0]".to_string(),
            ));
        }
        if self.auth.default_tenant_slug.trim().is_empty()
            || self.auth.default_team_slug.trim().is_empty()
        {
            return Err(ConfigError::Validation(
                "auth.default_tenant_slug and auth.default_team_slug must not be empty".to_string(),
            ));
        }
        if self.auth.mode == AuthMode::Oidc {
            let missing_issuer = self
                .auth
                .issuer_url
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty);
            let missing_client = self
                .auth
                .client_id
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty);
            let missing_aud = self
                .auth
                .audience
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty);
            if missing_issuer || missing_client || missing_aud {
                return Err(ConfigError::Validation(
                    "auth.mode=\"oidc\" requires non-empty issuer_url, client_id, and audience"
                        .to_string(),
                ));
            }
        }
        if !(0.0..=1.0).contains(&self.distill.min_confidence) {
            return Err(ConfigError::Validation(
                "distill.min_confidence must be in [0.0, 1.0]".to_string(),
            ));
        }
        Ok(())
    }

    fn apply_env_overrides(
        &mut self,
        env_vars: &BTreeMap<String, String>,
    ) -> Result<(), ConfigError> {
        // [modes]
        apply_bool(env_vars, "AA_MODES_EA", &mut self.modes.ea)?;
        apply_bool(env_vars, "AA_MODES_TPM", &mut self.modes.tpm)?;
        apply_bool(env_vars, "AA_MODES_DEV", &mut self.modes.dev)?;

        // [server]
        apply_string(
            env_vars,
            "AA_SERVER_GRPC_BIND_ADDR",
            &mut self.server.grpc_bind_addr,
        );
        apply_string(
            env_vars,
            "AA_SERVER_HTTP_BIND_ADDR",
            &mut self.server.http_bind_addr,
        );
        apply_opt_path(
            env_vars,
            "AA_SERVER_UNIX_SOCKET_PATH",
            &mut self.server.unix_socket_path,
        );
        apply_string(
            env_vars,
            "AA_SERVER_DATABASE_URL_ENV",
            &mut self.server.database_url_env,
        );
        apply_u64(
            env_vars,
            "AA_SERVER_REQUEST_TIMEOUT_MS",
            &mut self.server.request_timeout_ms,
        )?;
        apply_u16(env_vars, "AA_METRICS_PORT", &mut self.server.metrics_port)?;

        // [wrapper]
        apply_string(
            env_vars,
            "AA_WRAPPER_SERVER_ENDPOINT",
            &mut self.wrapper.server_endpoint,
        );
        apply_opt_path(
            env_vars,
            "AA_WRAPPER_UNIX_SOCKET_PATH",
            &mut self.wrapper.unix_socket_path,
        );
        apply_string(env_vars, "AA_EDGE_ADDR", &mut self.wrapper.edge_bind_addr);
        apply_string(env_vars, "AA_EDGE_URL", &mut self.wrapper.edge_endpoint);
        apply_opt_path(
            env_vars,
            "AA_EDGE_TLS_CERT",
            &mut self.wrapper.edge_tls_cert_path,
        );
        apply_opt_path(
            env_vars,
            "AA_EDGE_TLS_KEY",
            &mut self.wrapper.edge_tls_key_path,
        );
        apply_opt_path(
            env_vars,
            "AA_EDGE_TLS_CA",
            &mut self.wrapper.edge_tls_ca_path,
        );
        apply_bool(
            env_vars,
            "AA_EDGE_ALLOW_NON_LOOPBACK",
            &mut self.wrapper.edge_allow_non_loopback,
        )?;
        apply_u64(
            env_vars,
            "AA_WRAPPER_CONNECT_TIMEOUT_MS",
            &mut self.wrapper.connect_timeout_ms,
        )?;
        apply_u64(
            env_vars,
            "AA_WRAPPER_REQUEST_TIMEOUT_MS",
            &mut self.wrapper.request_timeout_ms,
        )?;
        apply_bool(
            env_vars,
            "AA_WRAPPER_ENABLE_LSP",
            &mut self.wrapper.enable_lsp,
        )?;
        apply_bool(
            env_vars,
            "AA_WRAPPER_ENABLE_MCP",
            &mut self.wrapper.enable_mcp,
        )?;
        if let Some(raw) = non_empty_value(env_vars, "AA_WRAPPER_DEFAULT_HARNESS") {
            self.wrapper.default_harness =
                HarnessKind::from_str(raw).map_err(|err| ConfigError::InvalidEnv {
                    key: "AA_WRAPPER_DEFAULT_HARNESS".to_string(),
                    value: raw.to_string(),
                    reason: err.to_string(),
                })?;
        }

        // [llm]
        apply_bool(env_vars, "AA_LLM_ENABLED", &mut self.llm.enabled)?;
        if let Some(raw) = non_empty_value(env_vars, "AA_LLM_PROVIDER") {
            self.llm.provider =
                LlmProvider::from_str(raw).map_err(|reason| ConfigError::InvalidEnv {
                    key: "AA_LLM_PROVIDER".to_string(),
                    value: raw.to_string(),
                    reason,
                })?;
        }
        apply_string(env_vars, "AA_LLM_MODEL", &mut self.llm.model);
        apply_opt_string(
            env_vars,
            "AA_LLM_THINKING_LEVEL",
            &mut self.llm.thinking_level,
        );
        apply_opt_string(env_vars, "AA_LLM_BASE_URL", &mut self.llm.base_url);
        apply_opt_string(env_vars, "AA_LLM_API_KEY_ENV", &mut self.llm.api_key_env);
        apply_opt_string(
            env_vars,
            "AA_LLM_OPENSHELL_GATEWAY",
            &mut self.llm.openshell_gateway,
        );
        apply_opt_string(
            env_vars,
            "AA_LLM_OPENSHELL_PROVIDER",
            &mut self.llm.openshell_provider,
        );
        apply_u64(env_vars, "AA_LLM_TIMEOUT_MS", &mut self.llm.timeout_ms)?;
        apply_u32(env_vars, "AA_LLM_MAX_TOKENS", &mut self.llm.max_tokens)?;

        // [auth]
        if let Some(raw) = non_empty_value(env_vars, "AA_AUTH_MODE") {
            self.auth.mode = AuthMode::from_str(raw).map_err(|reason| ConfigError::InvalidEnv {
                key: "AA_AUTH_MODE".to_string(),
                value: raw.to_string(),
                reason,
            })?;
        }
        apply_opt_string(env_vars, "AA_AUTH_ISSUER_URL", &mut self.auth.issuer_url);
        apply_opt_string(env_vars, "AA_AUTH_CLIENT_ID", &mut self.auth.client_id);
        apply_opt_string(env_vars, "AA_AUTH_AUDIENCE", &mut self.auth.audience);
        apply_string(
            env_vars,
            "AA_AUTH_DEFAULT_TENANT_SLUG",
            &mut self.auth.default_tenant_slug,
        );
        apply_string(
            env_vars,
            "AA_AUTH_DEFAULT_TEAM_SLUG",
            &mut self.auth.default_team_slug,
        );
        if let Some(raw) = non_empty_value(env_vars, "AA_AUTH_SCOPES") {
            self.auth.scopes = raw
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
        }

        // [hooks]
        apply_u32(
            env_vars,
            "AA_HOOKS_RECALL_TOKEN_BUDGET",
            &mut self.hooks.recall_token_budget,
        )?;
        apply_u64(
            env_vars,
            "AA_HOOKS_SYNC_TIMEOUT_MS",
            &mut self.hooks.sync_timeout_ms,
        )?;
        apply_bool(
            env_vars,
            "AA_HOOKS_AUTO_KANBAN",
            &mut self.hooks.auto_kanban,
        )?;
        apply_bool(
            env_vars,
            "AA_HOOKS_STOP_NAG_DOCS",
            &mut self.hooks.stop_nag_docs,
        )?;
        apply_bool(
            env_vars,
            "AA_HOOKS_STOP_NAG_ARCH",
            &mut self.hooks.stop_nag_arch,
        )?;
        apply_u64(
            env_vars,
            "AA_HOOKS_DONE_RETENTION_SECS",
            &mut self.hooks.done_retention_secs,
        )?;

        // [mcp]
        apply_bool(env_vars, "AA_MCP_CODE_MODE", &mut self.mcp.code_mode)?;
        apply_bool(
            env_vars,
            "AA_MCP_UNIVERSAL_TOOL_ONLY",
            &mut self.mcp.universal_tool_only,
        )?;
        apply_bool(
            env_vars,
            "AA_MCP_COMPAT_MEM0_TOOLS",
            &mut self.mcp.compat_mem0_tools,
        )?;
        apply_bool(
            env_vars,
            "AA_MCP_COMPAT_KANBAN_TOOLS",
            &mut self.mcp.compat_kanban_tools,
        )?;

        // [distill]
        apply_bool(env_vars, "AA_DISTILL_ENABLED", &mut self.distill.enabled)?;
        apply_u64(
            env_vars,
            "AA_DISTILL_INTERVAL_SECS",
            &mut self.distill.interval_secs,
        )?;
        apply_u32(
            env_vars,
            "AA_DISTILL_LOOKBACK_HOURS",
            &mut self.distill.lookback_hours,
        )?;
        apply_u32(
            env_vars,
            "AA_DISTILL_MIN_SIGNAL_COUNT",
            &mut self.distill.min_signal_count,
        )?;
        apply_bool(
            env_vars,
            "AA_DISTILL_AUTO_PROPOSE_RULES",
            &mut self.distill.auto_propose_rules,
        )?;

        Ok(())
    }
}

fn is_explicit_config_file(path: &Path) -> bool {
    path.is_file()
        || path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
}

fn read_optional_file(path: &Path) -> Result<Option<String>, ConfigError> {
    match fs::read_to_string(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ConfigError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn deep_merge_toml(base: &mut toml::Value, overlay: toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base_table), toml::Value::Table(overlay_table)) => {
            for (key, value) in overlay_table {
                match base_table.get_mut(&key) {
                    Some(existing) if existing.is_table() && value.is_table() => {
                        deep_merge_toml(existing, value);
                    }
                    _ => {
                        base_table.insert(key, value);
                    }
                }
            }
        }
        (slot, replacement) => {
            *slot = replacement;
        }
    }
}

fn non_empty_value<'a>(env_vars: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    env_vars
        .get(key)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn apply_string(env_vars: &BTreeMap<String, String>, key: &str, target: &mut String) {
    if let Some(value) = non_empty_value(env_vars, key) {
        *target = value.to_string();
    }
}

fn apply_opt_string(env_vars: &BTreeMap<String, String>, key: &str, target: &mut Option<String>) {
    if let Some(raw) = env_vars.get(key) {
        let trimmed = raw.trim();
        *target = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
}

fn apply_opt_path(env_vars: &BTreeMap<String, String>, key: &str, target: &mut Option<PathBuf>) {
    if let Some(raw) = env_vars.get(key) {
        let trimmed = raw.trim();
        *target = if trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(trimmed))
        };
    }
}

fn apply_bool(
    env_vars: &BTreeMap<String, String>,
    key: &str,
    target: &mut bool,
) -> Result<(), ConfigError> {
    let Some(raw) = non_empty_value(env_vars, key) else {
        return Ok(());
    };
    *target = match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => {
            return Err(ConfigError::InvalidEnv {
                key: key.to_string(),
                value: raw.to_string(),
                reason: "expected boolean (true|false|1|0|yes|no|on|off)".to_string(),
            });
        }
    };
    Ok(())
}

fn apply_u16(
    env_vars: &BTreeMap<String, String>,
    key: &str,
    target: &mut u16,
) -> Result<(), ConfigError> {
    let Some(raw) = non_empty_value(env_vars, key) else {
        return Ok(());
    };
    *target = raw.parse::<u16>().map_err(|err| ConfigError::InvalidEnv {
        key: key.to_string(),
        value: raw.to_string(),
        reason: err.to_string(),
    })?;
    Ok(())
}

fn apply_u32(
    env_vars: &BTreeMap<String, String>,
    key: &str,
    target: &mut u32,
) -> Result<(), ConfigError> {
    let Some(raw) = non_empty_value(env_vars, key) else {
        return Ok(());
    };
    *target = raw.parse::<u32>().map_err(|err| ConfigError::InvalidEnv {
        key: key.to_string(),
        value: raw.to_string(),
        reason: err.to_string(),
    })?;
    Ok(())
}

fn apply_u64(
    env_vars: &BTreeMap<String, String>,
    key: &str,
    target: &mut u64,
) -> Result<(), ConfigError> {
    let Some(raw) = non_empty_value(env_vars, key) else {
        return Ok(());
    };
    *target = raw.parse::<u64>().map_err(|err| ConfigError::InvalidEnv {
        key: key.to_string(),
        value: raw.to_string(),
        reason: err.to_string(),
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use tempfile::TempDir;

    #[test]
    fn defaults_enable_ea_and_tpm_independently() {
        let cfg = AssistantConfig::default();
        assert!(cfg.modes.ea);
        assert!(cfg.modes.tpm);
        assert_eq!(cfg.auth.mode, AuthMode::Local);
        assert_eq!(cfg.llm.provider, LlmProvider::Ollama);
        assert_eq!(cfg.hooks.recall_token_budget, 1_500);
        assert!(cfg.hooks.auto_kanban);
        assert!(cfg.hooks.stop_nag_docs);
        assert!(cfg.hooks.stop_nag_arch);
        assert_eq!(cfg.hooks.done_retention_secs, 300);
        assert!(!cfg.mcp.universal_tool_only);
        assert!(cfg.mcp.compat_mem0_tools);
        assert!(cfg.mcp.compat_kanban_tools);
    }

    #[rstest]
    #[case(true, false)]
    #[case(false, true)]
    #[case(false, false)]
    #[case(true, true)]
    fn independent_ea_and_tpm_mode_toggles_via_toml_and_env(
        #[case] ea_global: bool,
        #[case] tpm_env: bool,
    ) {
        let global_toml = format!("[modes]\nea = {ea_global}\ntpm = true\n");
        let workspace_toml = "[hooks]\nstop_nag_docs = false\n";
        let mut env = BTreeMap::new();
        env.insert("AA_MODES_TPM".to_string(), tpm_env.to_string());

        let cfg = AssistantConfig::from_sources(
            Some(&global_toml),
            "global.toml",
            Some(workspace_toml),
            "workspace.toml",
            &env,
        )
        .unwrap();

        assert_eq!(cfg.modes.ea, ea_global);
        assert_eq!(cfg.modes.tpm, tpm_env);
        assert!(!cfg.hooks.stop_nag_docs);
        assert!(cfg.hooks.stop_nag_arch);
    }

    #[test]
    fn layered_precedence_merges_global_workspace_and_env_from_disk() {
        let temp = TempDir::new().unwrap();
        let global_path = temp.path().join("global.toml");
        let workspace_path = temp.path().join(".agentic-assistant.toml");

        fs::write(
            &global_path,
            r#"
[modes]
ea = false
tpm = true

[llm]
provider = "anthropic"
model = "claude-sonnet-4-6"

[mcp]
universal_tool_only = true
compat_mem0_tools = false
"#,
        )
        .unwrap();

        fs::write(
            &workspace_path,
            r#"
[llm]
model = "claude-opus-4-6"

[hooks]
recall_token_budget = 2400
sync_timeout_ms = 900
"#,
        )
        .unwrap();

        let mut env = BTreeMap::new();
        env.insert("AA_METRICS_PORT".to_string(), "9191".to_string());
        env.insert(
            "AA_HOOKS_DONE_RETENTION_SECS".to_string(),
            "180".to_string(),
        );
        env.insert("AA_LLM_PROVIDER".to_string(), "gemini".to_string());
        env.insert("AA_LLM_THINKING_LEVEL".to_string(), "medium".to_string());
        env.insert(
            "AA_AUTH_SCOPES".to_string(),
            "openid, assistant:read, assistant:admin".to_string(),
        );

        let cfg = AssistantConfig::load_from_paths(Some(&global_path), Some(&workspace_path), &env)
            .unwrap();

        assert!(!cfg.modes.ea);
        assert!(cfg.modes.tpm);
        assert_eq!(cfg.llm.provider, LlmProvider::Gemini);
        assert_eq!(cfg.llm.model, "claude-opus-4-6");
        assert_eq!(cfg.llm.thinking_level.as_deref(), Some("medium"));
        assert_eq!(
            LlmProvider::from_str("antigravity-cli").unwrap(),
            LlmProvider::AntigravityCli
        );
        assert_eq!(
            LlmProvider::from_str("agy").unwrap(),
            LlmProvider::AntigravityCli
        );
        assert_eq!(
            LlmProvider::from_str("claude-cli").unwrap(),
            LlmProvider::ClaudeCli
        );
        assert_eq!(
            LlmProvider::from_str("codex-cli").unwrap(),
            LlmProvider::CodexCli
        );
        assert!(cfg.mcp.universal_tool_only);
        assert!(!cfg.mcp.compat_mem0_tools);
        assert!(cfg.mcp.compat_kanban_tools);
        assert_eq!(cfg.hooks.recall_token_budget, 2400);
        assert_eq!(cfg.hooks.sync_timeout_ms, 900);
        assert_eq!(cfg.hooks.done_retention_secs, 180);
        assert_eq!(cfg.server.metrics_port, 9191);
        assert_eq!(
            cfg.auth.scopes,
            vec!["openid", "assistant:read", "assistant:admin"]
        );
    }

    #[test]
    fn oidc_mode_requires_issuer_client_id_and_audience() {
        let toml = r#"
[auth]
mode = "oidc"
issuer_url = "https://auth.penguintech.io"
"#;
        let err = AssistantConfig::from_sources(
            None,
            "global",
            Some(toml),
            "workspace",
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::Validation(_)));
    }

    #[test]
    fn oidc_mode_succeeds_when_fully_specified() {
        let toml = r#"
[auth]
mode = "oidc"
issuer_url = "https://auth.penguintech.io"
client_id = "aa-cli"
audience = "assistant-api"
default_tenant_slug = "penguintech"
default_team_slug = "platform"
"#;
        let cfg = AssistantConfig::from_sources(
            None,
            "global",
            Some(toml),
            "workspace",
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(cfg.auth.mode, AuthMode::Oidc);
        assert_eq!(cfg.auth.default_tenant_slug, "penguintech");
        assert_eq!(cfg.auth.default_team_slug, "platform");
    }

    #[test]
    fn invalid_env_override_fails_loudly() {
        let mut env = BTreeMap::new();
        env.insert("AA_MODES_EA".to_string(), "maybe".to_string());
        let err =
            AssistantConfig::from_sources(None, "global", None, "workspace", &env).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidEnv { .. }));
    }

    #[test]
    fn edge_wss_defaults_and_security_validation() {
        let defaults = AssistantConfig::default();
        assert_eq!(defaults.wrapper.edge_bind_addr, "127.0.0.1:3848");
        assert_eq!(defaults.wrapper.edge_endpoint, "wss://127.0.0.1:3848/v1/ws");
        assert!(!defaults.wrapper.edge_allow_non_loopback);

        // Plaintext ws:// must be rejected loudly.
        let mut env_ws = BTreeMap::new();
        env_ws.insert(
            "AA_EDGE_URL".to_string(),
            "ws://127.0.0.1:3848/v1/ws".to_string(),
        );
        let err =
            AssistantConfig::from_sources(None, "global", None, "workspace", &env_ws).unwrap_err();
        assert!(matches!(err, ConfigError::Validation(_)));

        // Non-loopback bind must be rejected unless explicitly opted in.
        let mut env_non_loop = BTreeMap::new();
        env_non_loop.insert("AA_EDGE_ADDR".to_string(), "0.0.0.0:3848".to_string());
        let err = AssistantConfig::from_sources(None, "global", None, "workspace", &env_non_loop)
            .unwrap_err();
        assert!(matches!(err, ConfigError::Validation(_)));

        // Opting in via AA_EDGE_ALLOW_NON_LOOPBACK=true succeeds and overrides edge paths.
        env_non_loop.insert("AA_EDGE_ALLOW_NON_LOOPBACK".to_string(), "true".to_string());
        env_non_loop.insert(
            "AA_EDGE_URL".to_string(),
            "wss://host.openshell.internal:3848/v1/ws".to_string(),
        );
        env_non_loop.insert(
            "AA_EDGE_TLS_CA".to_string(),
            "/etc/agentic-assistant/edge-ca.pem".to_string(),
        );
        let cfg = AssistantConfig::from_sources(None, "global", None, "workspace", &env_non_loop)
            .unwrap();
        assert_eq!(cfg.wrapper.edge_bind_addr, "0.0.0.0:3848");
        assert_eq!(
            cfg.wrapper.edge_endpoint,
            "wss://host.openshell.internal:3848/v1/ws"
        );
        assert_eq!(
            cfg.wrapper.edge_tls_ca_path.as_deref(),
            Some(Path::new("/etc/agentic-assistant/edge-ca.pem"))
        );
        assert!(cfg.wrapper.edge_allow_non_loopback);
    }

    #[test]
    fn explicit_config_file_loads_directly_and_missing_config_fails_loudly() {
        let temp = TempDir::new().unwrap();
        let ws_dir = temp.path().join("workspace");
        fs::create_dir_all(&ws_dir).unwrap();
        fs::write(
            ws_dir.join(WORKSPACE_CONFIG_FILE),
            "[modes]\nea = false\ntpm = true\n",
        )
        .unwrap();

        let explicit_file = temp.path().join("custom-override.toml");
        fs::write(
            &explicit_file,
            "[modes]\ntpm = false\n[hooks]\nrecall_token_budget = 3200\n",
        )
        .unwrap();

        let cfg = AssistantConfig::load_layers_unvalidated(
            None,
            Some(&explicit_file),
            Some(&ws_dir),
            &BTreeMap::new(),
        )
        .unwrap();
        cfg.validate().unwrap();
        assert!(!cfg.modes.ea);
        assert!(!cfg.modes.tpm);
        assert_eq!(cfg.hooks.recall_token_budget, 3200);

        let via_explicit = AssistantConfig::load_layers_unvalidated(
            None,
            Some(&explicit_file),
            None,
            &BTreeMap::new(),
        )
        .unwrap();
        via_explicit.validate().unwrap();
        assert!(!via_explicit.modes.tpm);
        assert_eq!(via_explicit.hooks.recall_token_budget, 3200);
        assert!(is_explicit_config_file(&explicit_file));
        assert!(!is_explicit_config_file(&ws_dir));

        let missing_file = temp.path().join("missing.toml");
        assert!(is_explicit_config_file(&missing_file));
        let err = AssistantConfig::load_layers_unvalidated(
            None,
            Some(&missing_file),
            None,
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::Io { .. }));
    }

    #[test]
    fn validate_with_options_defers_edge_bind_check_when_edge_disabled() {
        let mut env_non_loop = BTreeMap::new();
        env_non_loop.insert("AA_EDGE_ADDR".to_string(), "0.0.0.0:3848".to_string());

        let mut cfg =
            AssistantConfig::load_layers_unvalidated(None, None, None, &env_non_loop).unwrap();
        assert!(matches!(cfg.validate(), Err(ConfigError::Validation(_))));
        cfg.validate_with_options(false).unwrap();

        cfg.wrapper.edge_allow_non_loopback = true;
        cfg.validate_with_options(true).unwrap();
    }
}
