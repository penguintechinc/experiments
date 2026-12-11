//! Backend transport trait and default `aa edge` UDS + direct `aa-server` gRPC
//! fallback client powering `aa-mcp` tool calls.

use std::path::PathBuf;
use std::time::Duration;

use aa_edge::{
    EdgeError, Mem0CompatHttpRequest, Mem0CompatHttpResponse, ServerGrpcClient,
    UniversalActionHttpRequest, UniversalActionHttpResponse, edge_uds_post_json,
    resolve_edge_socket_path,
};
use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::config::AssistantConfig;
use aa_protocol::enums::HarnessKind;
use aa_protocol::proto::RunDistillationRequest;
use async_trait::async_trait;

/// Abstract backend invoked by MCP tool handlers so tests can supply deterministic mocks.
#[async_trait]
pub trait McpBackend: Send + Sync {
    /// Executes a `UniversalAction` (or `RunDistillation` for `verb == "distill"`).
    async fn universal_action(
        &self,
        req: UniversalActionHttpRequest,
    ) -> Result<UniversalActionHttpResponse, EdgeError>;

    /// Executes a `Mem0Compat` operation (`add`, `search`, `get_all`, `update`, `delete`).
    async fn mem0_compat(
        &self,
        req: Mem0CompatHttpRequest,
    ) -> Result<Mem0CompatHttpResponse, EdgeError>;
}

/// Live [`McpBackend`] forwarding requests to `$XDG_RUNTIME_DIR/agentic-assistant-edge.sock`
/// over HTTP/1.1-over-UDS and falling back to direct `aa-server` gRPC when `aa edge` is absent.
#[derive(Debug, Clone)]
pub struct EdgeOrGrpcBackend {
    edge_socket: PathBuf,
    grpc: ServerGrpcClient,
    default_harness: HarnessKind,
    timeout: Duration,
}

impl EdgeOrGrpcBackend {
    /// Constructs a new [`EdgeOrGrpcBackend`] from resolved [`AssistantConfig`] and an
    /// optional OIDC bearer token.
    pub fn new(config: &AssistantConfig, bearer_token: Option<String>) -> Self {
        Self {
            edge_socket: resolve_edge_socket_path(),
            grpc: ServerGrpcClient::new(config.wrapper.clone(), bearer_token),
            default_harness: config.wrapper.default_harness,
            timeout: Duration::from_millis(config.wrapper.request_timeout_ms.max(1_000)),
        }
    }

    /// Overrides the edge UDS socket path (primarily for testing).
    pub fn with_edge_socket(mut self, socket_path: PathBuf) -> Self {
        self.edge_socket = socket_path;
        self
    }
}

#[async_trait]
impl McpBackend for EdgeOrGrpcBackend {
    async fn universal_action(
        &self,
        req: UniversalActionHttpRequest,
    ) -> Result<UniversalActionHttpResponse, EdgeError> {
        if self.edge_socket.exists() {
            match edge_uds_post_json::<_, UniversalActionHttpResponse>(
                &self.edge_socket,
                "/v1/action",
                &req,
                self.timeout,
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

        if req.verb.trim().eq_ignore_ascii_case("distill") {
            let distill_req = RunDistillationRequest {
                api_version: SUPPORTED_API_VERSION.to_string(),
                context: Some(
                    req.context
                        .clone()
                        .unwrap_or_default()
                        .into_proto(self.default_harness),
                ),
                domain_code: aa_edge::dto::parse_domain_code(
                    req.domain.as_deref(),
                    req.domain_code,
                ),
                scope_code: aa_edge::dto::parse_scope_code(req.scope.as_deref(), req.scope_code),
                lookback_hours: 24,
                min_signal_count: 3,
                dry_run: req.attributes.get("dry_run").is_some_and(|v| v == "true"),
                auto_propose_rules: true,
            };
            let res = self
                .grpc
                .run_distillation(distill_req, Some(self.timeout.max(Duration::from_secs(15))))
                .await?;
            let total = u32::try_from(
                res.distilled_memories.len()
                    + res.candidate_packages.len()
                    + res.rule_proposals.len(),
            )
            .unwrap_or(u32::MAX);
            return Ok(UniversalActionHttpResponse {
                ok: true,
                summary: format!(
                    "Distillation run {} examined {} events",
                    res.run_id, res.examined_events
                ),
                total_count: total,
                memories: res
                    .distilled_memories
                    .iter()
                    .map(aa_edge::MemoryJson::from)
                    .collect(),
                packages: res
                    .candidate_packages
                    .iter()
                    .map(aa_edge::SkillPackageJson::from)
                    .collect(),
                proposals: res.rule_proposals.iter().map(Into::into).collect(),
                ..Default::default()
            });
        }

        let resp = self
            .grpc
            .universal_action(req.into_proto(self.default_harness), Some(self.timeout))
            .await?;
        Ok(resp.into())
    }

    async fn mem0_compat(
        &self,
        req: Mem0CompatHttpRequest,
    ) -> Result<Mem0CompatHttpResponse, EdgeError> {
        if self.edge_socket.exists() {
            match edge_uds_post_json::<_, Mem0CompatHttpResponse>(
                &self.edge_socket,
                "/v1/mem0",
                &req,
                self.timeout,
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

        let resp = self
            .grpc
            .mem0_compat(req.into_proto(self.default_harness), Some(self.timeout))
            .await?;
        Ok(resp.into())
    }
}
