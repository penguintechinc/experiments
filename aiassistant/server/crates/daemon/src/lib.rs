//! Agentic Assistant server daemon (`aa-daemon` / `aa-server`): gRPC, HTTP/WS/WebUI,
//! background worker orchestration, distillation, migrations, and health probe CLI.

pub mod cli;
pub mod code_graph;
pub mod dto;
pub mod error;
pub mod events;
pub mod git;
pub mod grpc;
pub mod http;
pub mod migrate;
pub mod panes;
pub mod state;
pub mod tls;
pub mod todo_plan;
pub mod vsock;

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use aa_agent::build_sidecar_llm;
use aa_auth::Authenticator;
use aa_db::{DbConfig, ScopedDb, connect_pool};
use aa_distiller::{DistillOptions, run_distillation};
use aa_migration::verify_schema_ready;
use aa_protocol::config::AssistantConfig;
use aa_protocol::flags::{FlagClient, FlagClientOptions};
use aa_protocol::telemetry::{TelemetryOptions, init_telemetry};
use aa_sync::{GhCliClient, sync_all_boards};
use tracing::{error, info};

use crate::cli::{Cli, Command, DistillArgs, HealthcheckArgs, ServeArgs};
pub use crate::error::DaemonError;
use crate::grpc::spawn_grpc_servers;
use crate::http::{resolve_webui_dir, spawn_http_server};
use crate::state::AppState;

static RUSTLS_PROVIDER_INIT: OnceLock<()> = OnceLock::new();

/// Installs the pure-Rust `aws-lc-rs` crypto provider once per process.
pub fn ensure_rustls_provider() {
    RUSTLS_PROVIDER_INIT.get_or_init(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

/// Dispatches the parsed CLI subcommand using the loaded `AssistantConfig`.
pub async fn run_cli(cli: Cli) -> Result<(), DaemonError> {
    ensure_rustls_provider();
    let config = AssistantConfig::load(cli.config.as_deref())?;
    match cli
        .command
        .unwrap_or_else(|| Command::Serve(ServeArgs::default()))
    {
        Command::Serve(args) => run_serve(config, args).await,
        Command::Migrate(args) => {
            let outcome = migrate::run_migrate_command(&config, &args).await?;
            println!(
                "migrate {:?}: applied={} pending={}",
                outcome.action, outcome.applied_count, outcome.pending_count
            );
            Ok(())
        }
        Command::Distill(args) => run_distill(config, args).await,
        Command::SyncAll => run_sync_all(config).await,
        Command::Healthcheck(args) => run_healthcheck(&config, &args).await,
    }
}

/// Boots telemetry, verifies schema readiness (never auto-migrating), seeds auth, and runs servers.
pub async fn run_serve(mut config: AssistantConfig, args: ServeArgs) -> Result<(), DaemonError> {
    ensure_rustls_provider();
    apply_serve_overrides(&mut config, &args);

    if let Some(vsock_port) = args.vsock_port.or_else(|| env_u32("AA_VSOCK_PORT")) {
        vsock::bind_vsock_incoming(vsock_port)?;
    }

    let mut telemetry_opts = TelemetryOptions::server("aa-server");
    telemetry_opts.metrics_port = config.server.metrics_port;
    let _telemetry = init_telemetry(&telemetry_opts);

    let db_cfg = DbConfig::from_env(&config.server.database_url_env)?;
    let db_pool = connect_pool(&db_cfg).await?;
    verify_schema_ready(&db_pool)
        .await
        .map_err(|err| DaemonError::Migration(err.to_string()))?;

    let authenticator = Arc::new(Authenticator::new(config.auth.clone())?);
    authenticator.seed().await?;

    let flag_client = Arc::new(FlagClient::new(FlagClientOptions::from_env())?);

    let state = AppState::from_parts(
        config.clone(),
        db_pool,
        authenticator,
        flag_client,
        None,
        None,
    )
    .await?;

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    let webui_dir = resolve_webui_dir();
    let (http_addr, http_handle) = spawn_http_server(
        Arc::clone(&state),
        &config.server.http_bind_addr,
        webui_dir,
        shutdown_rx.clone(),
    )?;
    info!(%http_addr, "HTTP/WebUI listener bound");

    let (grpc_addr, grpc_handles) = spawn_grpc_servers(
        Arc::clone(&state),
        &config.server.grpc_bind_addr,
        config.server.unix_socket_path.as_deref(),
        config.server.tls_cert_path.as_deref(),
        config.server.tls_key_path.as_deref(),
        config.server.tls_ca_path.as_deref(),
        shutdown_rx,
    )?;
    info!(%grpc_addr, "gRPC listener bound");

    wait_for_shutdown_signal().await;
    info!("shutdown signal received; draining active requests");
    let _ = shutdown_tx.send(true);
    state.shutdown().await;

    match http_handle.await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return Err(err),
        Err(join_err) => return Err(DaemonError::Internal(join_err.to_string())),
    }

    for handle in grpc_handles {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return Err(err),
            Err(join_err) => return Err(DaemonError::Internal(join_err.to_string())),
        }
    }

    Ok(())
}

/// Executes skill and rule distillation explicitly via CLI (`aa-server distill`).
pub async fn run_distill(config: AssistantConfig, args: DistillArgs) -> Result<(), DaemonError> {
    ensure_rustls_provider();
    let db_cfg = DbConfig::from_env(&config.server.database_url_env)?;
    let db_pool = connect_pool(&db_cfg).await?;
    verify_schema_ready(&db_pool)
        .await
        .map_err(|err| DaemonError::Migration(err.to_string()))?;

    let auth = Authenticator::new(config.auth.clone())?;
    let identity = auth.local_identity();
    let scope = auth
        .resolve_scope_context(&db_pool, &identity, None)
        .await?;
    let scoped_db = ScopedDb::new(db_pool, scope);

    let llm = if config.llm.enabled {
        Some(build_sidecar_llm(&config.llm)?)
    } else {
        None
    };

    let opts = DistillOptions {
        workspace_path: args
            .workspace
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        min_signal_count: args
            .min_signal_count
            .unwrap_or(config.distill.min_signal_count),
        min_recall: args.min_signal_count,
        min_sessions: args.min_signal_count,
        lookback_hours: config.distill.lookback_hours,
        dry_run: args.dry_run,
        auto_propose_rules: config.distill.auto_propose_rules,
        min_confidence: config.distill.min_confidence,
        ..Default::default()
    };

    let report = run_distillation(&scoped_db, &opts, llm.as_deref()).await?;
    println!(
        "distill run_id={} once={} dry_run={} examined={} packages={} proposals={}",
        report.run_id,
        args.once,
        args.dry_run,
        report.examined_events,
        report.candidate_packages.len(),
        report.rule_proposals.len()
    );
    Ok(())
}

/// Synchronizes all GitHub Projects v2 linked Kanban boards via CLI (`aa-server sync-all`).
pub async fn run_sync_all(config: AssistantConfig) -> Result<(), DaemonError> {
    ensure_rustls_provider();
    let db_cfg = DbConfig::from_env(&config.server.database_url_env)?;
    let db_pool = connect_pool(&db_cfg).await?;
    verify_schema_ready(&db_pool)
        .await
        .map_err(|err| DaemonError::Migration(err.to_string()))?;

    let auth = Authenticator::new(config.auth.clone())?;
    let identity = auth.local_identity();
    let scope = auth
        .resolve_scope_context(&db_pool, &identity, None)
        .await?;
    let scoped_db = ScopedDb::new(db_pool, scope);

    let gh = GhCliClient::default();
    let report = sync_all_boards(&scoped_db, &gh)
        .await
        .map_err(|err| DaemonError::Internal(format!("board sync failed: {err}")))?;
    let mut total_pulled = 0usize;
    let mut total_pushed = 0usize;
    let mut total_updated = 0usize;
    for item in &report.synced {
        total_pulled += item.report.pulled;
        total_pushed += item.report.pushed;
        total_updated += item.report.updated;
    }
    println!(
        "sync-all boards_synced={} boards_skipped={} failed={} pulled={} pushed={} updated={}",
        report.synced.len(),
        report.skipped,
        report.failed.len(),
        total_pulled,
        total_pushed,
        total_updated
    );
    Ok(())
}

/// Probes the local HTTP health endpoint and verifies JSON `status == "ok"`.
pub async fn run_healthcheck(
    config: &AssistantConfig,
    args: &HealthcheckArgs,
) -> Result<(), DaemonError> {
    ensure_rustls_provider();
    let url = resolve_healthcheck_url(config, args);

    let root_store = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let tls_cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|err| DaemonError::Tls(format!("TLS client config failed: {err}")))?
    .with_root_certificates(root_store)
    .with_no_client_auth();

    let client = reqwest::Client::builder()
        .use_preconfigured_tls(tls_cfg)
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|err| DaemonError::HealthcheckFailed(format!("client build failed: {err}")))?;

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|err| DaemonError::HealthcheckFailed(format!("probe {url} failed: {err}")))?;

    if !resp.status().is_success() {
        return Err(DaemonError::HealthcheckFailed(format!(
            "probe {url} returned HTTP {}",
            resp.status()
        )));
    }

    let json_body: serde_json::Value = resp.json().await.map_err(|err| {
        DaemonError::HealthcheckFailed(format!("probe {url} returned invalid JSON: {err}"))
    })?;

    let status_ok = json_body.get("status").and_then(|v| v.as_str()) == Some("ok");
    if !status_ok {
        return Err(DaemonError::HealthcheckFailed(format!(
            "probe {url} returned unexpected status JSON: {json_body}"
        )));
    }

    Ok(())
}

/// Resolves healthcheck URL from CLI flag, `AA_HEALTHCHECK_URL`, or configured HTTP bind addr.
pub fn resolve_healthcheck_url(config: &AssistantConfig, args: &HealthcheckArgs) -> String {
    if let Some(ref explicit) = args.url
        && !explicit.trim().is_empty()
    {
        return explicit.trim().to_string();
    }
    if let Ok(env_url) = std::env::var("AA_HEALTHCHECK_URL")
        && !env_url.trim().is_empty()
    {
        return env_url.trim().to_string();
    }
    let addr = std::env::var("AA_HTTP_ADDR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| config.server.http_bind_addr.clone());
    let loopback = addr.replacen("0.0.0.0:", "127.0.0.1:", 1);
    format!("http://{loopback}/api/v1/health")
}

fn apply_serve_overrides(config: &mut AssistantConfig, args: &ServeArgs) {
    if let Some(ref grpc) = args.grpc_bind {
        config.server.grpc_bind_addr = grpc.clone();
    } else if let Ok(env_grpc) = std::env::var("AA_GRPC_ADDR")
        && !env_grpc.trim().is_empty()
    {
        config.server.grpc_bind_addr = env_grpc.trim().to_string();
    }

    if let Some(ref http) = args.http_bind {
        config.server.http_bind_addr = http.clone();
    } else if let Ok(env_http) = std::env::var("AA_HTTP_ADDR")
        && !env_http.trim().is_empty()
    {
        config.server.http_bind_addr = env_http.trim().to_string();
    }

    if let Some(ref unix_sock) = args.unix_socket {
        config.server.unix_socket_path = Some(unix_sock.clone());
    }
}

fn env_u32(name: &str) -> Option<u32> {
    std::env::var(name).ok()?.trim().parse::<u32>().ok()
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut term_sig) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term_sig.recv() => {}
                }
            }
            Err(err) => {
                error!(error = %err, "failed registering SIGTERM handler; waiting on Ctrl-C");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
