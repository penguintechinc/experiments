//! Command-line interface definitions for `aa-server`.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

/// Top-level CLI entrypoint for the `aa-server` daemon.
#[derive(Debug, Parser)]
#[command(
    name = "aa-server",
    version,
    about = "Agentic Assistant server daemon (gRPC, HTTP/WebUI bridge, distiller, migrations)"
)]
pub struct Cli {
    /// Optional path to `config.toml` overriding default discovery.
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Subcommand to execute; defaults to `serve` when omitted.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Supported `aa-server` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the Tonic gRPC server, Axum REST/WebSocket/WebUI server, and sidecar worker.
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
}

/// Action selector for `aa-server migrate`.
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
