//! Command-line interface definitions for the Agentic Assistant server (`aia server` / `aia serve`).

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

/// Top-level CLI parser for server daemon operations (`aia server`).
#[derive(Debug, Parser)]
#[command(
    name = "aia server",
    version,
    about = "Agentic Assistant server daemon (gRPC, HTTP/WebUI bridge, embedded WSS edge, distiller, migrations)"
)]
pub struct Cli {
    /// Optional path to `config.toml` or workspace root overriding default discovery.
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Subcommand to execute; defaults to `serve` when omitted.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Arguments for `aia server` (defaults to `serve` when no subcommand is given).
#[derive(Debug, Default, Clone, Args)]
pub struct ServerArgs {
    /// Server subcommand to execute; defaults to `serve` when omitted.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Supported server daemon subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Run the Tonic gRPC server, Axum REST/WebSocket/WebUI server, embedded WSS edge, and worker.
    Serve(ServeArgs),
    /// Run or inspect database schema migrations explicitly (`up`, `status`, `down`).
    Migrate(MigrateArgs),
    /// Run skill and rule distillation over accumulated high-signal memories.
    Distill(DistillArgs),
    /// Synchronize all GitHub Projects-linked Kanban boards.
    SyncAll,
    /// Probe the HTTP health endpoint (`127.0.0.1:3847/api/v1/health`) and verify `status == "ok"`.
    Healthcheck(HealthcheckArgs),
}

/// Arguments for the `serve` subcommand.
#[derive(Debug, Default, Clone, Args)]
pub struct ServeArgs {
    /// Override gRPC listen address (`host:port`).
    #[arg(long)]
    pub grpc_bind: Option<String>,

    /// Override HTTP/WebUI listen address (`host:port`).
    #[arg(long)]
    pub http_bind: Option<String>,

    /// Override optional Unix domain socket bind path for local gRPC IPC.
    #[arg(long)]
    pub unix_socket: Option<PathBuf>,

    /// Optional Linux AF_VSOCK port for VM guest/host gRPC transport.
    #[arg(long)]
    pub vsock_port: Option<u32>,

    /// Disable the embedded WSS edge listener (`AA_SERVER_NO_EDGE=1` / `AA_SERVER_DISABLE_EDGE=1`).
    #[arg(long)]
    pub no_edge: bool,

    /// Override embedded WSS edge bind address (`IP:PORT`).
    #[arg(long)]
    pub edge_bind: Option<String>,

    /// Override embedded edge TLS leaf certificate PEM path.
    #[arg(long)]
    pub edge_tls_cert: Option<PathBuf>,

    /// Override embedded edge TLS leaf private key PEM path.
    #[arg(long)]
    pub edge_tls_key: Option<PathBuf>,

    /// Override embedded edge CA certificate PEM path.
    #[arg(long)]
    pub edge_tls_ca: Option<PathBuf>,

    /// Allow binding the embedded edge listener to a non-loopback address.
    #[arg(long)]
    pub edge_allow_non_loopback: bool,

    /// Override embedded edge offline spool JSONL path.
    #[arg(long)]
    pub edge_spool: Option<PathBuf>,
}

/// Action selector for `aia migrate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MigrateAction {
    /// Apply all pending database migrations.
    Up,
    /// Print applied and pending migration status.
    Status,
    /// Roll back applied database migrations.
    Down,
}

/// Arguments for the `migrate` subcommand.
#[derive(Debug, Clone, Args)]
pub struct MigrateArgs {
    /// Migration operation to perform.
    pub action: MigrateAction,

    /// Number of migrations to roll back when `action` is `down`.
    #[arg(long, default_value_t = 1)]
    pub steps: u32,
}

/// Arguments for the `distill` subcommand.
#[derive(Debug, Default, Clone, Args)]
pub struct DistillArgs {
    /// Run a single distillation pass and exit.
    #[arg(long)]
    pub once: bool,

    /// Workspace root path for generated rule context or skill exports.
    #[arg(long)]
    pub workspace: Option<PathBuf>,

    /// Synthesize and report candidates without persisting DB rows.
    #[arg(long)]
    pub dry_run: bool,

    /// Override minimum recall and session threshold for graduation candidates.
    #[arg(long)]
    pub min_signal_count: Option<u32>,
}

/// Arguments for the `healthcheck` subcommand.
#[derive(Debug, Default, Clone, Args)]
pub struct HealthcheckArgs {
    /// Explicit health probe URL overriding `AA_HEALTHCHECK_URL` and config defaults.
    #[arg(long)]
    pub url: Option<String>,
}
