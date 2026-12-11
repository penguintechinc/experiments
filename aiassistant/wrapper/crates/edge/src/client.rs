//! Shared Tonic gRPC client (TCP/TLS/UDS + bearer auth metadata) and pure-Tokio
//! HTTP/1.1-over-UDS client helpers used by `aa-edge`, `aa-mcp`, `aa-lsp`, and `aa-cli`.

use std::path::Path;
use std::sync::OnceLock;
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
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tonic::metadata::MetadataValue;
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};

use crate::error::EdgeError;

const MAX_UDS_HTTP_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// Ensures the process-wide `rustls` crypto provider uses `aws-lc-rs`.
pub fn ensure_rustls_crypto_provider() {
    static PROVIDER_READY: OnceLock<()> = OnceLock::new();
    PROVIDER_READY.get_or_init(|| {
        let _ = aa_protocol::telemetry::metrics_port_from_env();
    });
}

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

/// Issues a JSON `GET` request over HTTP/1.1 to the `aa edge` Unix Domain Socket.
pub async fn edge_uds_get_json<Resp: DeserializeOwned>(
    socket_path: &Path,
    path: &str,
    timeout: Duration,
) -> Result<Resp, EdgeError> {
    edge_uds_request_raw::<(), Resp>(socket_path, "GET", path, None, timeout).await
}

/// Issues a JSON `POST` request over HTTP/1.1 to the `aa edge` Unix Domain Socket.
pub async fn edge_uds_post_json<Req: Serialize, Resp: DeserializeOwned>(
    socket_path: &Path,
    path: &str,
    body: &Req,
    timeout: Duration,
) -> Result<Resp, EdgeError> {
    edge_uds_request_raw(socket_path, "POST", path, Some(body), timeout).await
}

async fn edge_uds_request_raw<Req: Serialize, Resp: DeserializeOwned>(
    socket_path: &Path,
    method: &str,
    path: &str,
    body: Option<&Req>,
    timeout: Duration,
) -> Result<Resp, EdgeError> {
    let payload_bytes = match body {
        Some(value) => Some(serde_json::to_vec(value)?),
        None => None,
    };

    let fut = async {
        let stream = UnixStream::connect(socket_path).await?;
        let (read_half, mut write_half) = stream.into_split();

        let mut req_head = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAccept: application/json\r\nConnection: close\r\n"
        );
        if let Some(ref bytes) = payload_bytes {
            req_head.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                bytes.len()
            ));
        }
        req_head.push_str("\r\n");

        write_half.write_all(req_head.as_bytes()).await?;
        if let Some(ref bytes) = payload_bytes {
            write_half.write_all(bytes).await?;
        }
        write_half.flush().await?;

        let mut reader = BufReader::new(read_half);
        let mut status_line = String::new();
        let read = reader.read_line(&mut status_line).await?;
        if read == 0 {
            return Err(EdgeError::HttpProtocol(
                "unexpected EOF reading HTTP status line from edge socket".to_string(),
            ));
        }

        let status_code = parse_status_code(&status_line)?;
        let mut content_length: Option<usize> = None;
        let mut is_chunked = false;

        loop {
            let mut header_line = String::new();
            let n = reader.read_line(&mut header_line).await?;
            if n == 0 || header_line == "\r\n" || header_line == "\n" {
                break;
            }
            if let Some((k, v)) = header_line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim();
                if key == "content-length" {
                    content_length = val.parse::<usize>().ok();
                } else if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked")
                {
                    is_chunked = true;
                }
            }
        }

        let resp_bytes = if is_chunked {
            read_chunked_body(&mut reader).await?
        } else if let Some(len) = content_length {
            if len > MAX_UDS_HTTP_RESPONSE_BYTES {
                return Err(EdgeError::HttpProtocol(format!(
                    "edge HTTP response length {len} exceeds maximum"
                )));
            }
            let mut buf = vec![0_u8; len];
            reader.read_exact(&mut buf).await?;
            buf
        } else {
            let mut buf = Vec::new();
            reader
                .take(u64::try_from(MAX_UDS_HTTP_RESPONSE_BYTES).unwrap_or(u64::MAX))
                .read_to_end(&mut buf)
                .await?;
            buf
        };

        if !(200..300).contains(&status_code) {
            let snippet = String::from_utf8_lossy(&resp_bytes);
            return Err(EdgeError::HttpStatus {
                status: status_code,
                body: snippet.chars().take(240).collect(),
            });
        }

        let parsed = if resp_bytes.is_empty() {
            serde_json::from_slice(b"{}")?
        } else {
            serde_json::from_slice(&resp_bytes)?
        };
        Ok(parsed)
    };

    tokio::time::timeout(timeout, fut).await.map_err(|_| {
        EdgeError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("edge UDS request {method} {path} timed out after {timeout:?}"),
        ))
    })?
}

fn parse_status_code(status_line: &str) -> Result<u16, EdgeError> {
    let mut parts = status_line.split_whitespace();
    let _proto = parts.next();
    let code_str = parts.next().ok_or_else(|| {
        EdgeError::HttpProtocol(format!("malformed HTTP status line: {status_line:?}"))
    })?;
    code_str
        .parse::<u16>()
        .map_err(|_| EdgeError::HttpProtocol(format!("invalid HTTP status code: {code_str:?}")))
}

async fn read_chunked_body<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
) -> Result<Vec<u8>, EdgeError> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader.read_line(&mut size_line).await?;
        if n == 0 {
            break;
        }
        let size_hex = size_line.trim().split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(size_hex, 16).map_err(|_| {
            EdgeError::HttpProtocol(format!("invalid chunked hex size {size_hex:?}"))
        })?;
        if chunk_size == 0 {
            break;
        }
        if out.len().saturating_add(chunk_size) > MAX_UDS_HTTP_RESPONSE_BYTES {
            return Err(EdgeError::HttpProtocol(
                "chunked edge response exceeds maximum size".to_string(),
            ));
        }
        let mut chunk = vec![0_u8; chunk_size];
        reader.read_exact(&mut chunk).await?;
        out.extend_from_slice(&chunk);

        let mut crlf = [0_u8; 2];
        reader.read_exact(&mut crlf).await?;
    }
    Ok(out)
}
