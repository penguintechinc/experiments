//! Shared Tonic gRPC client (TCP/TLS/UDS + bearer auth metadata) and pure-Rust
//! TLS WebSocket (`wss://`) client helpers used by `aa-edge`, `aa-mcp`, `aa-lsp`, and `aa-cli`.

use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use aa_protocol::config::WrapperConfig;
use aa_protocol::proto::assistant_service_client::AssistantServiceClient;
use aa_protocol::proto::{
    CreateHandoffRequest, CreateHandoffResponse, EvaluateDocumentRequest, EvaluateDocumentResponse,
    GetEdgeSnapshotRequest, GetEdgeSnapshotResponse, HandleHookRequest, HandleHookResponse,
    ImportMemoriesRequest, ImportMemoriesResponse, Mem0CompatRequest, Mem0CompatResponse,
    RunDistillationRequest, RunDistillationResponse, SubscribeEventsRequest,
    UniversalActionRequest, UniversalActionResponse,
};
use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::ServerName;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::TcpStream;
use tokio_tungstenite::client_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tonic::metadata::MetadataValue;
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};
use uuid::Uuid;

use crate::dto::{EdgeWsRequest, EdgeWsResponse};
use crate::error::EdgeError;
use crate::tls::build_edge_tls_connector;

pub use crate::tls::ensure_rustls_crypto_provider;

const MAX_WSS_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// Thin Tonic gRPC wrapper targeting `aa-server` over UDS or TCP/TLS with optional
/// OIDC bearer authorization metadata.
#[derive(Debug, Clone)]
pub struct ServerGrpcClient {
    config: WrapperConfig,
    bearer_token: Option<String>,
}

impl ServerGrpcClient {
    /// Creates a new [`ServerGrpcClient`] configured from [`WrapperConfig`] and an
    /// optional OIDC bearer token.
    pub fn new(config: WrapperConfig, bearer_token: Option<String>) -> Self {
        Self {
            config,
            bearer_token: bearer_token.filter(|t| !t.trim().is_empty()),
        }
    }

    /// Returns a cloned [`WrapperConfig`].
    pub fn config(&self) -> &WrapperConfig {
        &self.config
    }

    /// Updates the cached bearer token used for outbound gRPC requests.
    pub fn with_bearer_token(&self, token: Option<String>) -> Self {
        Self {
            config: self.config.clone(),
            bearer_token: token.filter(|t| !t.trim().is_empty()),
        }
    }

    /// Establishes a [`Channel`] preferring `unix_socket_path` when present on disk,
    /// falling back to `server_endpoint` with `webpki-roots` TLS for `https://`.
    pub async fn connect_channel(&self) -> Result<Channel, EdgeError> {
        let connect_timeout = Duration::from_millis(self.config.connect_timeout_ms.max(200));
        let request_timeout = Duration::from_millis(self.config.request_timeout_ms.max(500));

        if let Some(ref sock) = self.config.unix_socket_path
            && sock.exists()
        {
            let uri = format!("unix://{}", sock.display());
            let endpoint = Endpoint::from_shared(uri)
                .map_err(|err| EdgeError::InvalidRequest(format!("invalid UDS endpoint: {err}")))?
                .connect_timeout(connect_timeout)
                .timeout(request_timeout);
            return endpoint
                .connect()
                .await
                .map_err(|err| EdgeError::ServerUnavailable(err.to_string()));
        }

        let target = self.config.server_endpoint.trim();
        let mut endpoint = Endpoint::from_shared(target.to_string())
            .map_err(|err| EdgeError::InvalidRequest(format!("invalid server_endpoint: {err}")))?
            .connect_timeout(connect_timeout)
            .timeout(request_timeout);

        if target.starts_with("https://") {
            let tls = ClientTlsConfig::new().with_webpki_roots();
            endpoint = endpoint
                .tls_config(tls)
                .map_err(|err| EdgeError::ServerUnavailable(format!("TLS config error: {err}")))?;
        }

        endpoint
            .connect()
            .await
            .map_err(|err| EdgeError::ServerUnavailable(err.to_string()))
    }

    /// Builds a typed `AssistantServiceClient<Channel>` with a freshly connected channel.
    pub async fn client(&self) -> Result<AssistantServiceClient<Channel>, EdgeError> {
        let channel = self.connect_channel().await?;
        Ok(AssistantServiceClient::new(channel))
    }

    /// Calls `AssistantService::HandleHook`.
    pub async fn handle_hook(
        &self,
        req: HandleHookRequest,
        timeout_override: Option<Duration>,
    ) -> Result<HandleHookResponse, EdgeError> {
        let mut client = self.client().await?;
        let request = self.prepare_request(req, timeout_override);
        client
            .handle_hook(request)
            .await
            .map(|r| r.into_inner())
            .map_err(map_tonic_status)
    }

    /// Calls `AssistantService::UniversalAction`.
    pub async fn universal_action(
        &self,
        req: UniversalActionRequest,
        timeout_override: Option<Duration>,
    ) -> Result<UniversalActionResponse, EdgeError> {
        let mut client = self.client().await?;
        let request = self.prepare_request(req, timeout_override);
        client
            .universal_action(request)
            .await
            .map(|r| r.into_inner())
            .map_err(map_tonic_status)
    }

    /// Calls `AssistantService::Mem0Compat`.
    pub async fn mem0_compat(
        &self,
        req: Mem0CompatRequest,
        timeout_override: Option<Duration>,
    ) -> Result<Mem0CompatResponse, EdgeError> {
        let mut client = self.client().await?;
        let request = self.prepare_request(req, timeout_override);
        client
            .mem0_compat(request)
            .await
            .map(|r| r.into_inner())
            .map_err(map_tonic_status)
    }

    /// Calls `AssistantService::EvaluateDocument`.
    pub async fn evaluate_document(
        &self,
        req: EvaluateDocumentRequest,
        timeout_override: Option<Duration>,
    ) -> Result<EvaluateDocumentResponse, EdgeError> {
        let mut client = self.client().await?;
        let request = self.prepare_request(req, timeout_override);
        client
            .evaluate_document(request)
            .await
            .map(|r| r.into_inner())
            .map_err(map_tonic_status)
    }

    /// Calls `AssistantService::GetEdgeSnapshot`.
    pub async fn get_edge_snapshot(
        &self,
        req: GetEdgeSnapshotRequest,
        timeout_override: Option<Duration>,
    ) -> Result<GetEdgeSnapshotResponse, EdgeError> {
        let mut client = self.client().await?;
        let request = self.prepare_request(req, timeout_override);
        client
            .get_edge_snapshot(request)
            .await
            .map(|r| r.into_inner())
            .map_err(map_tonic_status)
    }

    /// Calls `AssistantService::CreateHandoff`.
    pub async fn create_handoff(
        &self,
        req: CreateHandoffRequest,
        timeout_override: Option<Duration>,
    ) -> Result<CreateHandoffResponse, EdgeError> {
        let mut client = self.client().await?;
        let request = self.prepare_request(req, timeout_override);
        client
            .create_handoff(request)
            .await
            .map(|r| r.into_inner())
            .map_err(map_tonic_status)
    }

    /// Calls `AssistantService::RunDistillation`.
    pub async fn run_distillation(
        &self,
        req: RunDistillationRequest,
        timeout_override: Option<Duration>,
    ) -> Result<RunDistillationResponse, EdgeError> {
        let mut client = self.client().await?;
        let request = self.prepare_request(req, timeout_override);
        client
            .run_distillation(request)
            .await
            .map(|r| r.into_inner())
            .map_err(map_tonic_status)
    }

    /// Calls `AssistantService::ImportMemories`.
    pub async fn import_memories(
        &self,
        req: ImportMemoriesRequest,
        timeout_override: Option<Duration>,
    ) -> Result<ImportMemoriesResponse, EdgeError> {
        let mut client = self.client().await?;
        let request = self.prepare_request(req, timeout_override);
        client
            .import_memories(request)
            .await
            .map(|r| r.into_inner())
            .map_err(map_tonic_status)
    }

    /// Opens a `SubscribeEvents` gRPC server-streaming subscription.
    pub async fn subscribe_events(
        &self,
        req: SubscribeEventsRequest,
    ) -> Result<tonic::Streaming<aa_protocol::proto::AssistantEvent>, EdgeError> {
        let mut client = self.client().await?;
        let request = self.prepare_request(req, None);
        client
            .subscribe_events(request)
            .await
            .map(|r| r.into_inner())
            .map_err(map_tonic_status)
    }

    fn prepare_request<T>(
        &self,
        payload: T,
        timeout_override: Option<Duration>,
    ) -> tonic::Request<T> {
        let mut request = tonic::Request::new(payload);
        let timeout = timeout_override
            .unwrap_or_else(|| Duration::from_millis(self.config.request_timeout_ms.max(500)));
        request.set_timeout(timeout);

        if let Some(ref token) = self.bearer_token
            && let Ok(val) = MetadataValue::try_from(format!("Bearer {token}"))
        {
            request.metadata_mut().insert("authorization", val);
        } else if let Ok(env_tok) = std::env::var("AA_AUTH_TOKEN") {
            let trimmed = env_tok.trim();
            if !trimmed.is_empty()
                && let Ok(val) = MetadataValue::try_from(format!("Bearer {trimmed}"))
            {
                request.metadata_mut().insert("authorization", val);
            }
        }
        request
    }
}

fn map_tonic_status(status: tonic::Status) -> EdgeError {
    match status.code() {
        tonic::Code::Unavailable | tonic::Code::DeadlineExceeded | tonic::Code::Cancelled => {
            EdgeError::ServerUnavailable(status.message().to_string())
        }
        other => EdgeError::Grpc {
            code: format!("{other:?}"),
            message: status.message().to_string(),
        },
    }
}

/// Issues an authenticated JSON RPC request over `wss://` to `aia edge`, strictly
/// verifying TLS certificates via `webpki-roots` + optional local CA `ca_path` and
/// failing loudly on `401` / `403` / TLS errors.
pub async fn edge_ws_call<Req: Serialize, Resp: DeserializeOwned>(
    endpoint: &str,
    ca_path: Option<&Path>,
    bearer_token: Option<&str>,
    route: &str,
    payload: &Req,
    timeout: Duration,
) -> Result<Resp, EdgeError> {
    let parsed = url::Url::parse(endpoint.trim()).map_err(|err| {
        EdgeError::InvalidRequest(format!("invalid edge WSS URL {endpoint:?}: {err}"))
    })?;
    if parsed.scheme() != "wss" {
        return Err(EdgeError::InvalidRequest(format!(
            "edge endpoint must use wss:// (got {:?})",
            parsed.scheme()
        )));
    }
    let raw_host = parsed
        .host_str()
        .ok_or_else(|| EdgeError::InvalidRequest(format!("edge URL missing host: {endpoint:?}")))?;
    let host_unbracketed = raw_host.trim_start_matches('[').trim_end_matches(']');
    let port = parsed.port().unwrap_or(443);

    let server_name: ServerName<'static> = if let Ok(ip) = host_unbracketed.parse::<IpAddr>() {
        ServerName::IpAddress(ip.into())
    } else {
        ServerName::try_from(host_unbracketed.to_string()).map_err(|err| {
            EdgeError::InvalidRequest(format!(
                "invalid TLS server name {host_unbracketed:?}: {err}"
            ))
        })?
    };

    let host_header = if parsed.port().is_some() {
        format!("{raw_host}:{port}")
    } else {
        raw_host.to_string()
    };
    let request_uri = if parsed.path().is_empty() {
        format!("wss://{host_header}/v1/ws")
    } else {
        parsed.as_str().to_string()
    };

    let payload_val = serde_json::to_value(payload)?;
    let connector = build_edge_tls_connector(ca_path)?;
    let req_id = Uuid::new_v4().to_string();

    let fut = async {
        let tcp_stream = TcpStream::connect((host_unbracketed, port)).await?;
        let tls_stream = connector
            .connect(server_name, tcp_stream)
            .await
            .map_err(|err| EdgeError::Tls(format!("TLS connect to {host_header} failed: {err}")))?;

        let mut builder = http::Request::builder()
            .method("GET")
            .uri(&request_uri)
            .header("Host", &host_header)
            .header("Upgrade", "websocket")
            .header("Connection", "Upgrade")
            .header("Sec-WebSocket-Key", generate_key())
            .header("Sec-WebSocket-Version", "13");

        if let Some(tok) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
            builder = builder.header("Authorization", format!("Bearer {tok}"));
        }

        let http_req = builder.body(()).map_err(|err| {
            EdgeError::WebSocket(format!(
                "failed constructing WebSocket upgrade request: {err}"
            ))
        })?;

        let ws_cfg = WebSocketConfig::default()
            .max_message_size(Some(MAX_WSS_RESPONSE_BYTES))
            .max_frame_size(Some(MAX_WSS_RESPONSE_BYTES));

        let (mut ws_stream, _resp) = client_async_with_config(http_req, tls_stream, Some(ws_cfg))
            .await
            .map_err(map_tungstenite_upgrade_error)?;

        let ws_req = EdgeWsRequest {
            id: req_id.clone(),
            route: route.to_string(),
            payload: payload_val,
        };
        let req_text = serde_json::to_string(&ws_req)?;
        ws_stream
            .send(Message::text(req_text))
            .await
            .map_err(|err| EdgeError::WebSocket(format!("failed sending WS request: {err}")))?;

        let mut parsed_resp: Option<EdgeWsResponse> = None;
        while let Some(frame) = ws_stream.next().await {
            let msg = frame
                .map_err(|err| EdgeError::WebSocket(format!("failed reading WS frame: {err}")))?;
            match msg {
                Message::Ping(p) => {
                    let _ = ws_stream.send(Message::Pong(p)).await;
                }
                Message::Pong(_) => {}
                Message::Close(close_frame) => {
                    if let Some(cf) = close_frame
                        && u16::from(cf.code) == 4401
                    {
                        return Err(EdgeError::Unauthorized(cf.reason.to_string()));
                    }
                    break;
                }
                Message::Text(txt) => {
                    let candidate: EdgeWsResponse = serde_json::from_str(txt.as_str())?;
                    if candidate.id == req_id || candidate.id.is_empty() {
                        parsed_resp = Some(candidate);
                        break;
                    }
                }
                Message::Binary(_) | Message::Frame(_) => {
                    return Err(EdgeError::WebSocket(
                        "unexpected binary frame from aia edge WSS".to_string(),
                    ));
                }
            }
        }

        let _ = ws_stream.send(Message::Close(None)).await;

        let resp = parsed_resp.ok_or_else(|| {
            EdgeError::WebSocket(format!("edge WSS closed before answering route `{route}`"))
        })?;

        if (200..300).contains(&resp.status) {
            let data = resp.data.unwrap_or_else(|| serde_json::json!({}));
            return Ok(serde_json::from_value::<Resp>(data)?);
        }

        let err_msg = resp
            .error
            .unwrap_or_else(|| format!("edge WSS route `{route}` returned status {}", resp.status));
        match resp.status {
            401 => Err(EdgeError::Unauthorized(err_msg)),
            403 => Err(EdgeError::Forbidden(err_msg)),
            status => Err(EdgeError::HttpStatus {
                status,
                body: err_msg,
            }),
        }
    };

    tokio::time::timeout(timeout, fut).await.map_err(|_| {
        EdgeError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("edge WSS request `{route}` timed out after {timeout:?}"),
        ))
    })?
}

/// Issues an authenticated JSON RPC request over `wss://` to `aia edge`, reloading the
/// bearer JWT and retrying once on `401 Unauthorized` when `allow_reload` is `true`
/// and reloading produces a distinct token.
pub async fn edge_ws_call_with_reload<Req, Resp, F>(
    endpoint: &str,
    ca_path: Option<&Path>,
    mut load_token: F,
    allow_reload: bool,
    route: &str,
    payload: &Req,
    timeout: Duration,
) -> Result<Resp, EdgeError>
where
    Req: Serialize,
    Resp: DeserializeOwned,
    F: FnMut() -> Option<String>,
{
    let first_token = load_token();
    match edge_ws_call(
        endpoint,
        ca_path,
        first_token.as_deref(),
        route,
        payload,
        timeout,
    )
    .await
    {
        Ok(resp) => Ok(resp),
        Err(EdgeError::Unauthorized(msg)) if allow_reload => {
            let refreshed = load_token();
            if refreshed.is_some() && refreshed != first_token {
                tracing::debug!(
                    route = %route,
                    "aia edge rejected cached JWT with 401; retrying once with reloaded token"
                );
                edge_ws_call(
                    endpoint,
                    ca_path,
                    refreshed.as_deref(),
                    route,
                    payload,
                    timeout,
                )
                .await
            } else {
                Err(EdgeError::Unauthorized(msg))
            }
        }
        Err(err) => Err(err),
    }
}

fn map_tungstenite_upgrade_error(err: tokio_tungstenite::tungstenite::Error) -> EdgeError {
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            let status = resp.status().as_u16();
            let body = resp
                .body()
                .as_deref()
                .map(|b| {
                    String::from_utf8_lossy(b)
                        .chars()
                        .take(240)
                        .collect::<String>()
                })
                .unwrap_or_default();
            match status {
                401 => EdgeError::Unauthorized(if body.is_empty() {
                    "HTTP 401 Unauthorized".to_string()
                } else {
                    body
                }),
                403 => EdgeError::Forbidden(if body.is_empty() {
                    "HTTP 403 Forbidden".to_string()
                } else {
                    body
                }),
                _ => EdgeError::HttpStatus { status, body },
            }
        }
        tokio_tungstenite::tungstenite::Error::Io(io_err) => EdgeError::Io(io_err),
        other => EdgeError::WebSocket(other.to_string()),
    }
}
