//! Shared HTTP client (rustls `aws-lc-rs` + `webpki-roots`), edge UDS vs direct
//! `aa-server` gRPC dispatch helper, workspace detection, and git branch helper.

use std::path::{Path, PathBuf};
use std::time::Duration;

use aa_edge::{
    CreateHandoffHttpRequest, CreateHandoffHttpResponse, EdgeError, EdgeHealthResponse,
    HookHttpRequest, HookHttpResponse, ServerGrpcClient, UniversalActionHttpRequest,
    UniversalActionHttpResponse, edge_uds_get_json, edge_uds_post_json, resolve_edge_socket_path,
};
use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::config::{AssistantConfig, AuthMode};
use aa_protocol::enums::HarnessKind;
use aa_protocol::proto::{
    GetEdgeSnapshotRequest, ImportMemoriesRequest, ImportMemoriesResponse, RunDistillationRequest,
    RunDistillationResponse,
};

use crate::auth::load_active_bearer_token;

/// Unified wrapper backend client choosing `aa edge` UDS first with direct
/// `aa-server` gRPC fallback and OIDC bearer token injection when configured.
#[derive(Debug, Clone)]
pub struct WrapperClient {
    config: AssistantConfig,
    edge_socket: PathBuf,
    grpc: ServerGrpcClient,
    workspace_root: PathBuf,
}

impl WrapperClient {
    /// Creates a [`WrapperClient`] for `config` and `workspace_root`, automatically
    /// loading cached OIDC bearer tokens when `auth.mode == Oidc`.
    pub fn new(config: AssistantConfig, workspace_root: Option<PathBuf>) -> Self {
        aa_edge::ensure_rustls_crypto_provider();
        let token = if config.auth.mode == AuthMode::Oidc {
            load_active_bearer_token(&config)
        } else {
            std::env::var("AA_AUTH_TOKEN")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let root = workspace_root
            .or_else(|| {
                std::env::var("AA_WORKSPACE_ROOT")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        Self {
            edge_socket: resolve_edge_socket_path(),
            grpc: ServerGrpcClient::new(config.wrapper.clone(), token),
            config,
            workspace_root: root,
        }
    }

    /// Overrides the edge UDS socket path (used in tests).
    pub fn with_edge_socket(mut self, socket_path: PathBuf) -> Self {
        self.edge_socket = socket_path;
        self
    }

    /// Returns resolved [`AssistantConfig`].
    pub fn config(&self) -> &AssistantConfig {
        &self.config
    }

    /// Returns the resolved workspace root path.
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// Returns the configured [`ServerGrpcClient`].
    pub fn grpc(&self) -> &ServerGrpcClient {
        &self.grpc
    }

    /// Queries `GET /v1/health` on the local `aa edge` Unix Domain Socket.
    pub async fn edge_health(&self, timeout: Duration) -> Result<EdgeHealthResponse, EdgeError> {
        edge_uds_get_json(&self.edge_socket, "/v1/health", timeout).await
    }

    /// Checks `aa-server` gRPC availability using `GetEdgeSnapshot`.
    pub async fn server_health(&self, timeout: Duration) -> Result<u64, EdgeError> {
        let req = GetEdgeSnapshotRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(self.default_request_context(HarnessKind::GenericMcp)),
            activity_limit: 1,
            memory_limit: 1,
            diagnostic_limit: 1,
            include_packages: false,
            include_handoffs: false,
        };
        let resp = self.grpc.get_edge_snapshot(req, Some(timeout)).await?;
        Ok(resp.generation)
    }

    /// Dispatches a hook event via `aa edge` UDS `/v1/hook` with direct `aa-server`
    /// gRPC fallback bounded by `timeout`.
    pub async fn dispatch_hook(
        &self,
        req: HookHttpRequest,
        timeout: Duration,
    ) -> Result<HookHttpResponse, EdgeError> {
        if self.edge_socket.exists() {
            match edge_uds_post_json::<_, HookHttpResponse>(
                &self.edge_socket,
                "/v1/hook",
                &req,
                timeout,
            )
            .await
            {
                Ok(resp) => return Ok(resp),
                Err(err) if err.is_unavailable() => {
                    tracing::debug!(error = %err, "aa edge socket unavailable; falling back to direct gRPC");
                }
                Err(err) => return Err(err),
            }
        }

        let proto_req = req.into_proto(self.config.wrapper.default_harness);
        let resp = self.grpc.handle_hook(proto_req, Some(timeout)).await?;
        Ok(HookHttpResponse::from_proto(resp, false))
    }

    /// Dispatches a universal action via `aa edge` UDS `/v1/action` with direct
    /// `aa-server` gRPC fallback.
    pub async fn dispatch_action(
        &self,
        mut req: UniversalActionHttpRequest,
    ) -> Result<UniversalActionHttpResponse, EdgeError> {
        if req.context.is_none() {
            req.context = Some(aa_edge::RequestContextJson {
                workspace_root: self.workspace_root.display().to_string(),
                pane_id: resolve_default_pane_id("cli"),
                session_id: resolve_default_session_id(),
                harness_kind: Some(self.config.wrapper.default_harness.as_i32()),
                request_id: uuid::Uuid::new_v4().to_string(),
                ..Default::default()
            });
        }
        let timeout = Duration::from_millis(self.config.wrapper.request_timeout_ms.max(1_500));

        if self.edge_socket.exists() {
            match edge_uds_post_json::<_, UniversalActionHttpResponse>(
                &self.edge_socket,
                "/v1/action",
                &req,
                timeout,
            )
            .await
            {
                Ok(resp) => return Ok(resp),
                Err(err) if err.is_unavailable() => {
                    tracing::debug!(error = %err, "aa edge socket unavailable; falling back to direct gRPC");
                }
                Err(err) => return Err(err),
            }
        }

        let proto_req = req.into_proto(self.config.wrapper.default_harness);
        let resp = self.grpc.universal_action(proto_req, Some(timeout)).await?;
        Ok(resp.into())
    }

    /// Creates a handoff via `aa edge` UDS `/v1/handoffs` with direct `aa-server`
    /// gRPC fallback.
    pub async fn create_handoff(
        &self,
        mut req: CreateHandoffHttpRequest,
    ) -> Result<CreateHandoffHttpResponse, EdgeError> {
        if req.context.is_none() {
            req.context = Some(aa_edge::RequestContextJson {
                workspace_root: self.workspace_root.display().to_string(),
                pane_id: resolve_default_pane_id("cli"),
                session_id: resolve_default_session_id(),
                harness_kind: Some(self.config.wrapper.default_harness.as_i32()),
                request_id: uuid::Uuid::new_v4().to_string(),
                ..Default::default()
            });
        }
        let timeout = Duration::from_millis(self.config.wrapper.request_timeout_ms.max(1_500));

        if self.edge_socket.exists() {
            match edge_uds_post_json::<_, CreateHandoffHttpResponse>(
                &self.edge_socket,
                "/v1/handoffs",
                &req,
                timeout,
            )
            .await
            {
                Ok(resp) => return Ok(resp),
                Err(err) if err.is_unavailable() => {
                    tracing::debug!(error = %err, "aa edge socket unavailable; falling back to direct gRPC");
                }
                Err(err) => return Err(err),
            }
        }

        let proto_req = req.into_proto(self.config.wrapper.default_harness);
        let resp = self.grpc.create_handoff(proto_req, Some(timeout)).await?;
        let handoff = resp.handoff.ok_or_else(|| {
            EdgeError::InvalidRequest("server returned empty CreateHandoffResponse".to_string())
        })?;
        Ok(CreateHandoffHttpResponse {
            ok: true,
            handoff: aa_edge::HandoffJson::from(&handoff),
            queued_offline: false,
        })
    }

    /// Runs `RunDistillation` directly against `aa-server`.
    pub async fn run_distillation(
        &self,
        req: RunDistillationRequest,
    ) -> Result<RunDistillationResponse, EdgeError> {
        let timeout = Duration::from_millis(self.config.wrapper.request_timeout_ms.max(15_000));
        self.grpc.run_distillation(req, Some(timeout)).await
    }

    /// Streams an `ImportMemoriesRequest` batch directly to `aa-server`.
    pub async fn import_memories(
        &self,
        req: ImportMemoriesRequest,
    ) -> Result<ImportMemoriesResponse, EdgeError> {
        let timeout = Duration::from_millis(self.config.wrapper.request_timeout_ms.max(30_000));
        self.grpc.import_memories(req, Some(timeout)).await
    }

    /// Builds a default [`aa_protocol::proto::RequestContext`] for direct gRPC calls.
    pub fn default_request_context(
        &self,
        harness: HarnessKind,
    ) -> aa_protocol::proto::RequestContext {
        aa_protocol::proto::RequestContext {
            tenant_id: String::new(),
            team_id: String::new(),
            workspace_id: String::new(),
            user_id: String::new(),
            session_id: resolve_default_session_id(),
            pane_id: resolve_default_pane_id(harness.as_str()),
            harness_kind: harness.as_i32(),
            workspace_root: self.workspace_root.display().to_string(),
            request_id: uuid::Uuid::new_v4().to_string(),
        }
    }
}

/// Builds a pure-Rust `reqwest::Client` using `rustls` (`aws-lc-rs` + `webpki-roots`).
pub fn build_rustls_http_client(timeout: Duration) -> anyhow::Result<reqwest::Client> {
    aa_edge::ensure_rustls_crypto_provider();
    let root_store = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let tls_config = rustls::ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();
    Ok(reqwest::Client::builder()
        .use_preconfigured_tls(tls_config)
        .timeout(timeout)
        .build()?)
}

/// Resolves the active pane identifier from `ORCA_PANE_KEY`, `AA_PANE_ID`, or a prefix fallback.
pub fn resolve_default_pane_id(prefix: &str) -> String {
    std::env::var("ORCA_PANE_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("AA_PANE_ID")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| format!("{prefix}:local"))
}

/// Resolves the active session identifier from `AA_SESSION_ID` or defaults to `"cli"`.
pub fn resolve_default_session_id() -> String {
    std::env::var("AA_SESSION_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "cli".to_string())
}

/// Reads the current git branch quickly from `.git/HEAD` without spawning a subprocess.
pub fn read_git_branch(workspace_root: &Path) -> String {
    let mut cur = Some(workspace_root);
    while let Some(dir) = cur {
        let head = dir.join(".git/HEAD");
        if let Ok(content) = std::fs::read_to_string(&head) {
            let trimmed = content.trim();
            if let Some(ref_name) = trimmed.strip_prefix("ref: refs/heads/") {
                return ref_name.to_string();
            }
            if let Some(short) = trimmed.get(..8) {
                return short.to_string();
            }
            return trimmed.to_string();
        }
        cur = dir.parent();
    }
    String::new()
}
