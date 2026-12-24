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

use std::path::PathBuf;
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
    run_cli_with_workspace(cli, None).await
}

/// Dispatches the parsed CLI subcommand with an optional explicit workspace root
/// layered beneath `--config` overrides, deferring edge bind validation until
/// CLI flags like `--no-edge` and `--edge-allow-non-loopback` are applied.
pub async fn run_cli_with_workspace(
    cli: Cli,
    workspace_root: Option<PathBuf>,
) -> Result<(), DaemonError> {
    ensure_rustls_provider();
    let config =
        AssistantConfig::load_unvalidated(cli.config.as_deref(), workspace_root.as_deref())?;
    match cli
        .command
        .unwrap_or_else(|| Command::Serve(ServeArgs::default()))
    {
        Command::Serve(args) => run_serve_with_workspace(config, args, workspace_root).await,
        Command::Migrate(args) => {
            config.validate_with_options(false)?;
            let outcome = migrate::run_migrate_command(&config, &args).await?;
            println!(
                "migrate {:?}: applied={} pending={}",
                outcome.action, outcome.applied_count, outcome.pending_count
            );
            Ok(())
        }
        Command::Distill(args) => {
            config.validate_with_options(false)?;
            run_distill(config, args).await
        }
        Command::SyncAll => {
            config.validate_with_options(false)?;
            run_sync_all(config).await
        }
        Command::Healthcheck(args) => {
            config.validate_with_options(false)?;
            run_healthcheck(&config, &args).await
        }
    }
}

/// Boots telemetry, verifies schema readiness (never auto-migrating), seeds auth, and runs servers.
pub async fn run_serve(config: AssistantConfig, args: ServeArgs) -> Result<(), DaemonError> {
    run_serve_with_workspace(config, args, None).await
}

/// Boots telemetry, verifies schema readiness (never auto-migrating), seeds auth, and runs
/// the server plus optional embedded `aia edge` listener with an explicit workspace root.
pub async fn run_serve_with_workspace(
    mut config: AssistantConfig,
    args: ServeArgs,
    workspace_root: Option<PathBuf>,
) -> Result<(), DaemonError> {
    ensure_rustls_provider();
    apply_serve_overrides(&mut config, &args);

    let edge_enabled =
        !args.no_edge && !env_bool("AA_SERVER_NO_EDGE") && !env_bool("AA_SERVER_DISABLE_EDGE");
    config.validate_with_options(edge_enabled)?;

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
        shutdown_rx.clone(),
    )?;
    info!(%grpc_addr, "gRPC listener bound");

    let mut edge_handle: Option<tokio::task::JoinHandle<Result<(), aa_edge::EdgeError>>> =
        if edge_enabled {
            let mut edge_config = config.clone();
            let loopback_grpc = if grpc_addr.ip().is_unspecified() {
                if grpc_addr.is_ipv4() {
                    std::net::SocketAddr::new(
                        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                        grpc_addr.port(),
                    )
                } else {
                    std::net::SocketAddr::new(
                        std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
                        grpc_addr.port(),
                    )
                }
            } else {
                grpc_addr
            };
            let grpc_tls_enabled =
                config.server.tls_cert_path.is_some() && config.server.tls_key_path.is_some();
            if grpc_tls_enabled {
                if !edge_config
                    .wrapper
                    .server_endpoint
                    .trim()
                    .starts_with("https://")
                {
                    edge_config.wrapper.server_endpoint = format!("https://{loopback_grpc}");
                }
            } else {
                edge_config.wrapper.server_endpoint = format!("http://{loopback_grpc}");
            }
            if config.server.unix_socket_path.is_some() {
                edge_config.wrapper.unix_socket_path = config.server.unix_socket_path.clone();
            }
            let edge_workspace_root = workspace_root
                .or_else(|| {
                    std::env::var("AA_WORKSPACE_ROOT")
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                })
                .or_else(|| std::env::current_dir().ok());
            let edge_opts = aa_edge::EdgeDaemonOptions {
                bind_addr: args.edge_bind.clone(),
                tls_cert_path: args.edge_tls_cert.clone(),
                tls_key_path: args.edge_tls_key.clone(),
                tls_ca_path: args.edge_tls_ca.clone(),
                allow_non_loopback: args.edge_allow_non_loopback,
                spool_path: args.edge_spool.clone(),
                workspace_root: edge_workspace_root,
                bearer_token: aa_edge::load_grpc_bearer_token(config.auth.mode),
            };
            let edge_shutdown_rx = shutdown_rx.clone();
            Some(tokio::spawn(async move {
                aa_edge::run_edge_daemon(edge_config, edge_opts, edge_shutdown_rx).await
            }))
        } else {
            None
        };

    let mut early_edge_err: Option<DaemonError> = None;
    if let Some(ref mut handle) = edge_handle {
        tokio::select! {
            () = wait_for_shutdown_signal() => {}
            res = handle => {
                edge_handle = None;
                match res {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        early_edge_err = Some(DaemonError::Internal(format!("embedded edge failed: {err}")));
                    }
                    Err(join_err) => {
                        early_edge_err = Some(DaemonError::Internal(format!("embedded edge task failed: {join_err}")));
                    }
                }
            }
        }
    } else {
        wait_for_shutdown_signal().await;
    }

    info!("shutdown signal received; draining active requests");
    let _ = shutdown_tx.send(true);
    if let Some(handle) = edge_handle {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if early_edge_err.is_none() {
                    early_edge_err = Some(DaemonError::Internal(format!(
                        "embedded edge failed: {err}"
                    )));
                }
            }
            Err(join_err) => {
                if early_edge_err.is_none() {
                    early_edge_err = Some(DaemonError::Internal(format!(
                        "embedded edge task failed: {join_err}"
                    )));
                }
            }
        }
    }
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

    if let Some(err) = early_edge_err {
        return Err(err);
    }

    Ok(())
}

/// Executes skill and rule distillation explicitly via CLI (`aia server distill`).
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

/// Synchronizes all GitHub Projects v2 linked Kanban boards via CLI (`aia server sync-all`).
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
    format_healthcheck_url_for_bind_addr(&addr)
}

fn format_healthcheck_url_for_bind_addr(addr: &str) -> String {
    let trimmed = addr.trim();
    let loopback = trimmed
        .replacen("0.0.0.0:", "127.0.0.1:", 1)
        .replacen("[::]:", "[::1]:", 1);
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

    if let Some(ref edge_bind) = args.edge_bind {
        config.wrapper.edge_bind_addr = edge_bind.clone();
    }
    if args.edge_allow_non_loopback {
        config.wrapper.edge_allow_non_loopback = true;
    }
}

fn env_u32(name: &str) -> Option<u32> {
    std::env::var(name).ok()?.trim().parse::<u32>().ok()
}

fn env_bool(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_healthcheck_url_rewrites_ipv4_and_ipv6_unspecified_binds() {
        assert_eq!(
            format_healthcheck_url_for_bind_addr("0.0.0.0:3847"),
            "http://127.0.0.1:3847/api/v1/health"
        );
        assert_eq!(
            format_healthcheck_url_for_bind_addr("[::]:3847"),
            "http://[::1]:3847/api/v1/health"
        );
        assert_eq!(
            format_healthcheck_url_for_bind_addr("127.0.0.1:4847"),
            "http://127.0.0.1:4847/api/v1/health"
        );
    }

    #[test]
    fn serve_overrides_and_deferred_validation_support_no_edge_and_non_loopback() {
        let mut cfg = AssistantConfig::default();
        cfg.wrapper.edge_bind_addr = "0.0.0.0:3848".to_string();

        // When edge is disabled (`--no-edge`), non-loopback edge_bind_addr does not block serve.
        let no_edge_args = ServeArgs {
            no_edge: true,
            ..Default::default()
        };
        apply_serve_overrides(&mut cfg, &no_edge_args);
        cfg.validate_with_options(false).unwrap();

        // Enabling `--edge-allow-non-loopback` allows validation when edge is enabled.
        let allow_args = ServeArgs {
            edge_allow_non_loopback: true,
            ..Default::default()
        };
        apply_serve_overrides(&mut cfg, &allow_args);
        cfg.validate_with_options(true).unwrap();
    }
}
