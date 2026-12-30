//! Edge daemon lifecycle orchestrating the TLS/HTTPS WebSocket listener
//! (`wss://127.0.0.1:3848/v1/ws`), JWT session issuance/refresh, periodic
//! `GetEdgeSnapshot` synchronization, live `SubscribeEvents` gRPC stream, and
//! automatic offline spool flush on server reconnect.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::config::{AssistantConfig, AuthMode};
use aa_protocol::proto::{GetEdgeSnapshotRequest, RequestContext, SubscribeEventsRequest};
use tokio::sync::watch;
use tokio_stream::StreamExt;
use uuid::Uuid;

use crate::auth::{
    DEFAULT_JWT_TTL_SECS, DEFAULT_TENANT_PUBLIC_ID, EdgeJwtAuthenticator, SCOPE_ASSISTANT_READ,
    SCOPE_ASSISTANT_WRITE, SCOPE_RULES_ADMIN, clear_edge_session_jwt_if_matches,
    load_grpc_bearer_token, save_edge_session_jwt,
};
use crate::cache::EdgeCache;
use crate::digest::SessionDigestTracker;
use crate::error::EdgeError;
use crate::paths::{
    ENV_EDGE_ALLOW_NON_LOOPBACK, resolve_edge_bind_addr, resolve_edge_jwt_fallback_path,
    resolve_spool_path,
};
use crate::spool::OfflineSpool;
use crate::tls::{
    build_edge_tls_acceptor_from_material, ensure_edge_tls_material, ensure_rustls_crypto_provider,
};
use crate::ws_server::{EdgeEngine, bind_edge_listener, serve_edge_wss_on_listener};

const LOCAL_JWT_REFRESH_INTERVAL: Duration = Duration::from_secs(45 * 60);

/// Startup configuration options for [`run_edge_daemon`].
#[derive(Debug, Clone)]
pub struct EdgeDaemonOptions {
    /// Override HTTPS WebSocket bind address (`None` resolves via `AA_EDGE_ADDR` / config).
    pub bind_addr: Option<String>,
    /// Override TLS server leaf certificate PEM path.
    pub tls_cert_path: Option<PathBuf>,
    /// Override TLS server leaf private key PEM path.
    pub tls_key_path: Option<PathBuf>,
    /// Override local CA certificate PEM path.
    pub tls_ca_path: Option<PathBuf>,
    /// Explicit opt-in allowing non-loopback bind addresses (e.g. VMM bridge).
    pub allow_non_loopback: bool,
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
            bind_addr: None,
            tls_cert_path: None,
            tls_key_path: None,
            tls_ca_path: None,
            allow_non_loopback: false,
            spool_path: None,
            workspace_root: std::env::current_dir().ok(),
            bearer_token: None,
        }
    }
}

/// Runs the `aia edge` daemon until `shutdown_rx` receives `true`, concurrently
/// serving the authenticated `wss://` listener, refreshing local session JWTs,
/// and maintaining the L1 cache sync loop.
pub async fn run_edge_daemon(
    config: AssistantConfig,
    options: EdgeDaemonOptions,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<(), EdgeError> {
    ensure_rustls_crypto_provider();

    let bind_raw = options
        .bind_addr
        .clone()
        .unwrap_or_else(|| resolve_edge_bind_addr(Some(&config.wrapper)));
    let bind_addr: SocketAddr = bind_raw.trim().parse().map_err(|err| {
        EdgeError::InvalidRequest(format!("invalid edge bind address {bind_raw:?}: {err}"))
    })?;

    let env_allow_non_loopback = std::env::var(ENV_EDGE_ALLOW_NON_LOOPBACK)
        .ok()
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        });
    let allow_non_loopback = options.allow_non_loopback
        || config.wrapper.edge_allow_non_loopback
        || env_allow_non_loopback;

    if !bind_addr.ip().is_loopback() && !allow_non_loopback {
        return Err(EdgeError::InvalidRequest(format!(
            "refusing to bind aia edge to non-loopback address {bind_addr} without --allow-non-loopback"
        )));
    }

    // Acquire the listening socket before touching TLS material, spool files, or
    // session JWT storage so a racing duplicate daemon never clobbers the active JWT.
    let listener = bind_edge_listener(bind_addr).await?;

    let extra_san_ips: Vec<IpAddr> =
        if !bind_addr.ip().is_loopback() && !bind_addr.ip().is_unspecified() {
            vec![bind_addr.ip()]
        } else {
            Vec::new()
        };

    let cert_override = options
        .tls_cert_path
        .as_deref()
        .or(config.wrapper.edge_tls_cert_path.as_deref());
    let key_override = options
        .tls_key_path
        .as_deref()
        .or(config.wrapper.edge_tls_key_path.as_deref());
    let ca_override = options
        .tls_ca_path
        .as_deref()
        .or(config.wrapper.edge_tls_ca_path.as_deref());

    let tls_material =
        ensure_edge_tls_material(cert_override, key_override, ca_override, &extra_san_ips)?;
    let tls_acceptor = build_edge_tls_acceptor_from_material(&tls_material)?;

    let authenticator = Arc::new(EdgeJwtAuthenticator::new(config.auth.clone())?);
    authenticator.seed().await?;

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

    let jwt_fallback_path = resolve_edge_jwt_fallback_path();
    let auto_mint_disabled = std::env::var("AA_EDGE_DISABLE_AUTO_MINT")
        .ok()
        .as_deref()
        .map(str::trim)
        == Some("1");

    let mut jwt_refresh_task = None;
    let mut latest_local_jwt: Option<Arc<Mutex<String>>> = None;
    if authenticator.mode() == AuthMode::Local && !auto_mint_disabled {
        let tenant_uuid = Uuid::parse_str(DEFAULT_TENANT_PUBLIC_ID).map_err(|err| {
            EdgeError::InvalidRequest(format!("invalid default tenant UUID: {err}"))
        })?;
        let subject = format!("user:{}", crate::paths::current_local_user_id());
        let teams = vec![config.auth.default_team_slug.clone()];
        let scopes = vec![
            SCOPE_ASSISTANT_READ.to_string(),
            SCOPE_ASSISTANT_WRITE.to_string(),
            SCOPE_RULES_ADMIN.to_string(),
        ];
        let roles = vec!["admin".to_string()];

        let (token, exp) = authenticator.mint_local_token(
            &subject,
            tenant_uuid,
            teams.clone(),
            scopes.clone(),
            roles.clone(),
            DEFAULT_JWT_TTL_SECS,
        )?;
        save_edge_session_jwt(&token, exp, &jwt_fallback_path)?;
        let shared_jwt = Arc::new(Mutex::new(token));
        latest_local_jwt = Some(Arc::clone(&shared_jwt));

        let refresh_auth = Arc::clone(&authenticator);
        let refresh_fallback = jwt_fallback_path.clone();
        let refresh_latest_jwt = Arc::clone(&shared_jwt);
        let mut refresh_shutdown = shutdown_rx.clone();
        jwt_refresh_task = Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = refresh_shutdown.changed() => {
                        if changed.is_err() || *refresh_shutdown.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(LOCAL_JWT_REFRESH_INTERVAL) => {
                        match refresh_auth.mint_local_token(
                            &subject,
                            tenant_uuid,
                            teams.clone(),
                            scopes.clone(),
                            roles.clone(),
                            DEFAULT_JWT_TTL_SECS,
                        ) {
                            Ok((new_tok, new_exp)) => {
                                if let Err(err) = save_edge_session_jwt(&new_tok, new_exp, &refresh_fallback) {
                                    tracing::warn!(error = %err, "failed refreshing local edge session JWT");
                                } else {
                                    let mut guard = refresh_latest_jwt
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    *guard = new_tok;
                                }
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "failed minting refreshed local edge session JWT");
                            }
                        }
                    }
                }
            }
        }));
    }

    let sync_engine = Arc::clone(&engine);
    let sync_auth_mode = authenticator.mode();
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
            sync_auth_mode,
            workspace_root_str,
            default_harness,
            sync_interval,
            sync_shutdown,
        )
        .await;
    });

    let serve_result =
        serve_edge_wss_on_listener(listener, tls_acceptor, authenticator, engine, shutdown_rx)
            .await;
    sync_task.abort();
    let _ = sync_task.await;
    if let Some(handle) = jwt_refresh_task {
        handle.abort();
        let _ = handle.await;
    }
    if let Some(latest_jwt) = latest_local_jwt {
        let last_tok = latest_jwt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        clear_edge_session_jwt_if_matches(&jwt_fallback_path, &last_tok);
    }
    serve_result
}

async fn run_sync_loop(
    engine: Arc<EdgeEngine>,
    auth_mode: AuthMode,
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

        let grpc = if auth_mode == AuthMode::Oidc
            && let Some(tok) = load_grpc_bearer_token(AuthMode::Oidc)
        {
            engine.grpc_client().with_bearer_token(Some(tok))
        } else {
            engine.grpc_client().clone()
        };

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

        match grpc
            .get_edge_snapshot(snapshot_req, Some(Duration::from_secs(5)))
            .await
        {
            Ok(snapshot) => {
                backoff = Duration::from_secs(1);
                let new_gen = engine.cache().apply_snapshot(snapshot).await;
                tracing::debug!(generation = new_gen, "synchronized L1 edge snapshot");

                if engine.spool().pending_count() > 0 {
                    match engine.spool().flush(&grpc, default_harness).await {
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
                match grpc.subscribe_events(sub_req).await {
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
