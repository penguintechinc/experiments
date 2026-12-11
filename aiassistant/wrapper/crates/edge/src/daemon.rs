//! Edge daemon lifecycle orchestrating the HTTP/1.1 UDS listener, periodic
//! `GetEdgeSnapshot` synchronization, live `SubscribeEvents` gRPC stream, and
//! automatic offline spool flush on server reconnect.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::config::AssistantConfig;
use aa_protocol::proto::{GetEdgeSnapshotRequest, RequestContext, SubscribeEventsRequest};
use tokio::sync::watch;
use tokio_stream::StreamExt;
use uuid::Uuid;

use crate::cache::EdgeCache;
use crate::client::ensure_rustls_crypto_provider;
use crate::digest::SessionDigestTracker;
use crate::error::EdgeError;
use crate::http_uds::{EdgeEngine, serve_unix_http};
use crate::paths::{resolve_edge_socket_path, resolve_spool_path};
use crate::spool::OfflineSpool;

/// Startup configuration options for [`run_edge_daemon`].
#[derive(Debug, Clone)]
pub struct EdgeDaemonOptions {
    /// Override UDS socket path (`None` resolves via `AA_EDGE_SOCKET` / `XDG_RUNTIME_DIR`).
    pub socket_path: Option<PathBuf>,
    /// Override offline spool file path (`None` resolves via `AA_EDGE_SPOOL_PATH` / `XDG_STATE_HOME`).
    pub spool_path: Option<PathBuf>,
    /// Workspace root associated with this edge daemon instance.
    pub workspace_root: Option<PathBuf>,
    /// Optional OIDC bearer token passed on outbound `aa-server` gRPC calls.
    pub bearer_token: Option<String>,
}

impl Default for EdgeDaemonOptions {
    fn default() -> Self {
        Self {
            socket_path: None,
            spool_path: None,
            workspace_root: std::env::current_dir().ok(),
            bearer_token: None,
        }
    }
}

/// Runs the `aa edge` daemon until `shutdown_rx` receives `true`, concurrently
/// serving the `0600` HTTP/1.1 UDS listener and maintaining the L1 cache sync loop.
pub async fn run_edge_daemon(
    config: AssistantConfig,
    options: EdgeDaemonOptions,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<(), EdgeError> {
    ensure_rustls_crypto_provider();

    let socket_path = options
        .socket_path
        .clone()
        .unwrap_or_else(resolve_edge_socket_path);
    let spool_path = options
        .spool_path
        .clone()
        .unwrap_or_else(resolve_spool_path);

    let cache = Arc::new(EdgeCache::new(config.modes.ea, config.modes.tpm));
    let digests = Arc::new(SessionDigestTracker::new());
    let spool = Arc::new(OfflineSpool::new(spool_path)?);
    let engine = Arc::new(EdgeEngine::new(
        Arc::clone(&cache),
        Arc::clone(&digests),
        Arc::clone(&spool),
        &config.wrapper,
        options.bearer_token.clone(),
        config.hooks.sync_timeout_ms,
    ));

    let sync_engine = Arc::clone(&engine);
    let sync_shutdown = shutdown_rx.clone();
    let sync_interval = Duration::from_secs(config.wrapper.edge_cache_ttl_secs.max(5));
    let workspace_root_str = options
        .workspace_root
        .as_deref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let default_harness = config.wrapper.default_harness;

    let sync_task = tokio::spawn(async move {
        run_sync_loop(
            sync_engine,
            workspace_root_str,
            default_harness,
            sync_interval,
            sync_shutdown,
        )
        .await;
    });

    let serve_result = serve_unix_http(&socket_path, engine, shutdown_rx).await;
    sync_task.abort();
    let _ = sync_task.await;
    serve_result
}

async fn run_sync_loop(
    engine: Arc<EdgeEngine>,
    workspace_root: String,
    default_harness: aa_protocol::enums::HarnessKind,
    refresh_interval: Duration,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut backoff = Duration::from_secs(1);
    let max_backoff = Duration::from_secs(30);

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let ctx = RequestContext {
            tenant_id: String::new(),
            team_id: String::new(),
            workspace_id: String::new(),
            user_id: String::new(),
            session_id: "aa-edge-daemon".to_string(),
            pane_id: "aa-edge".to_string(),
            harness_kind: default_harness.as_i32(),
            workspace_root: workspace_root.clone(),
            request_id: Uuid::new_v4().to_string(),
        };

        let snapshot_req = GetEdgeSnapshotRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(ctx.clone()),
            activity_limit: 32,
            memory_limit: 64,
            diagnostic_limit: 64,
            include_packages: true,
            include_handoffs: true,
        };

        match engine
            .grpc_client()
            .get_edge_snapshot(snapshot_req, Some(Duration::from_secs(5)))
            .await
        {
            Ok(snapshot) => {
                backoff = Duration::from_secs(1);
                let new_gen = engine.cache().apply_snapshot(snapshot).await;
                tracing::debug!(generation = new_gen, "synchronized L1 edge snapshot");

                if engine.spool().pending_count() > 0 {
                    match engine
                        .spool()
                        .flush(engine.grpc_client(), default_harness)
                        .await
                    {
                        Ok(report) if report.flushed > 0 => {
                            tracing::info!(
                                flushed = report.flushed,
                                remaining = report.remaining,
                                "flushed write-behind offline spool to aa-server"
                            );
                        }
                        Ok(_) => {}
                        Err(err) => {
                            tracing::warn!(error = %err, "failed to flush offline spool");
                        }
                    }
                }

                let sub_req = SubscribeEventsRequest {
                    api_version: SUPPORTED_API_VERSION.to_string(),
                    context: Some(ctx),
                    event_kinds: Vec::new(),
                    since_unix_ms: 0,
                    include_all_panes: true,
                };
                match engine.grpc_client().subscribe_events(sub_req).await {
                    Ok(mut stream) => {
                        let refresh_sleep = tokio::time::sleep(refresh_interval);
                        tokio::pin!(refresh_sleep);
                        loop {
                            tokio::select! {
                                changed = shutdown_rx.changed() => {
                                    if changed.is_err() || *shutdown_rx.borrow() {
                                        return;
                                    }
                                }
                                _ = &mut refresh_sleep => {
                                    break;
                                }
                                item = stream.next() => {
                                    match item {
                                        Some(Ok(event)) => {
                                            engine.cache().apply_event(event).await;
                                        }
                                        Some(Err(status)) => {
                                            tracing::debug!(error = %status, "SubscribeEvents stream closed with status");
                                            engine.cache().set_server_connected(false);
                                            break;
                                        }
                                        None => {
                                            tracing::debug!("SubscribeEvents stream ended; refreshing snapshot");
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "SubscribeEvents unavailable; polling snapshot");
                        tokio::select! {
                            _ = shutdown_rx.changed() => return,
                            _ = tokio::time::sleep(refresh_interval) => {}
                        }
                    }
                }
            }
            Err(err) => {
                engine.cache().set_server_connected(false);
                tracing::debug!(error = %err, backoff_secs = backoff.as_secs(), "aa-server unreachable; running edge cache offline");
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            return;
                        }
                    }
                    _ = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(max_backoff);
            }
        }
    }
}
