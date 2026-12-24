//! Backend transport trait and default `aia edge` authenticated `wss://` WebSocket +
//! direct `aa-server` gRPC fallback client powering `aa-mcp` tool calls.

use std::path::PathBuf;
use std::time::Duration;

use aa_edge::{
    EdgeError, Mem0CompatHttpRequest, Mem0CompatHttpResponse, ServerGrpcClient,
    UniversalActionHttpRequest, UniversalActionHttpResponse, edge_ws_call_with_reload,
    load_edge_bearer_token, load_grpc_bearer_token, resolve_edge_ca_path, resolve_edge_endpoint,
};
use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::config::{AssistantConfig, AuthMode};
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

/// Live [`McpBackend`] forwarding requests to `wss://127.0.0.1:3848/v1/ws` with JWT auth
/// and falling back to direct `aa-server` gRPC only when `aia edge` is unreachable.
#[derive(Debug, Clone)]
pub struct EdgeOrGrpcBackend {
    edge_endpoint: String,
    edge_ca_path: PathBuf,
    auth_mode: AuthMode,
    explicit_edge_token: Option<Option<String>>,
    grpc: ServerGrpcClient,
    default_harness: HarnessKind,
    timeout: Duration,
}

impl EdgeOrGrpcBackend {
    /// Constructs a new [`EdgeOrGrpcBackend`] from resolved [`AssistantConfig`] and an
    /// optional gRPC bearer token. Edge WSS JWTs reload dynamically per call unless
    /// explicitly pinned via [`Self::with_edge_token`].
    pub fn new(config: &AssistantConfig, bearer_token: Option<String>) -> Self {
        Self {
            edge_endpoint: resolve_edge_endpoint(Some(&config.wrapper)),
            edge_ca_path: resolve_edge_ca_path(Some(&config.wrapper)),
            auth_mode: config.auth.mode,
            explicit_edge_token: None,
            grpc: ServerGrpcClient::new(config.wrapper.clone(), bearer_token),
            default_harness: config.wrapper.default_harness,
            timeout: Duration::from_millis(config.wrapper.request_timeout_ms.max(1_000)),
        }
    }

    /// Overrides the edge `wss://` endpoint URL (primarily for testing).
    pub fn with_edge_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.edge_endpoint = endpoint.into();
        self
    }

    /// Overrides the trusted edge CA certificate PEM path (primarily for testing).
    pub fn with_edge_ca_path(mut self, ca_path: PathBuf) -> Self {
        self.edge_ca_path = ca_path;
        self
    }

    /// Overrides the edge bearer JWT (primarily for testing).
    pub fn with_edge_token(mut self, token: Option<String>) -> Self {
        self.explicit_edge_token = Some(token.filter(|t| !t.trim().is_empty()));
        self
    }

    fn active_edge_token(&self) -> Option<String> {
        match &self.explicit_edge_token {
            Some(explicit) => explicit.clone(),
            None => load_edge_bearer_token(self.auth_mode),
        }
    }

    fn grpc_client(&self) -> ServerGrpcClient {
        if self.auth_mode == AuthMode::Oidc
            && let Some(tok) = load_grpc_bearer_token(AuthMode::Oidc)
        {
            return self.grpc.with_bearer_token(Some(tok));
        }
        self.grpc.clone()
    }
}

#[async_trait]
impl McpBackend for EdgeOrGrpcBackend {
    async fn universal_action(
        &self,
        req: UniversalActionHttpRequest,
    ) -> Result<UniversalActionHttpResponse, EdgeError> {
        match edge_ws_call_with_reload::<_, UniversalActionHttpResponse, _>(
            &self.edge_endpoint,
            Some(&self.edge_ca_path),
            || self.active_edge_token(),
            self.explicit_edge_token.is_none(),
            "action",
            &req,
            self.timeout,
        )
        .await
        {
            Ok(resp) => return Ok(resp),
            Err(err) if err.is_unavailable() => {
                tracing::debug!(error = %err, "aia edge WSS unavailable; falling back to direct gRPC");
            }
            Err(err) => return Err(err),
        }

        let grpc = self.grpc_client();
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
            let res = grpc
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

        let resp = grpc
            .universal_action(req.into_proto(self.default_harness), Some(self.timeout))
            .await?;
        Ok(resp.into())
    }

    async fn mem0_compat(
        &self,
        req: Mem0CompatHttpRequest,
    ) -> Result<Mem0CompatHttpResponse, EdgeError> {
        match edge_ws_call_with_reload::<_, Mem0CompatHttpResponse, _>(
            &self.edge_endpoint,
            Some(&self.edge_ca_path),
            || self.active_edge_token(),
            self.explicit_edge_token.is_none(),
            "mem0",
            &req,
            self.timeout,
        )
        .await
        {
            Ok(resp) => return Ok(resp),
            Err(err) if err.is_unavailable() => {
                tracing::debug!(error = %err, "aia edge WSS unavailable; falling back to direct gRPC");
            }
            Err(err) => return Err(err),
        }

        let resp = self
            .grpc_client()
            .mem0_compat(req.into_proto(self.default_harness), Some(self.timeout))
            .await?;
        Ok(resp.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_does_not_pin_grpc_bearer_token_as_explicit_edge_token() {
        let cfg = AssistantConfig::default();
        let backend = EdgeOrGrpcBackend::new(&cfg, Some("grpc-startup-token".to_string()));
        assert!(backend.explicit_edge_token.is_none());

        let pinned = backend.with_edge_token(Some("pinned-edge-jwt".to_string()));
        assert_eq!(
            pinned.active_edge_token().as_deref(),
            Some("pinned-edge-jwt")
        );

        let cleared = EdgeOrGrpcBackend::new(&cfg, None).with_edge_token(None);
        assert_eq!(cleared.active_edge_token(), None);
    }
}
