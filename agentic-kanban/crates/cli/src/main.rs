//! CLI entrypoint for `agentic-kanban`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;

use agentic_kanban_db::{
    CreateBoard, CreateNote, CreateTask, Database, NoteKind, TaskFilter, TaskStatus,
};
use agentic_kanban_sync::{GhCliClient, sync_all_boards, sync_board};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "agentic-kanban",
    version,
    about = "Local-first multi-agent kanban board with MCP server and GitHub Projects v2 sync"
)]
struct Cli {
    /// Path to the SQLite database file (defaults to $AGENTIC_KANBAN_DB or ~/.local/share/agentic-kanban/board.db).
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the HTTP + WebSocket API server (and optional static web UI).
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 3847)]
        port: u16,
        #[arg(long)]
        webui_dir: Option<PathBuf>,
        /// Background batch-sync interval in seconds for GitHub-linked boards (0 to disable).
        #[arg(long, default_value_t = 300)]
        sync_interval_secs: u64,
    },
    /// Run the JSON-RPC 2.0 MCP server over stdio.
    Mcp,
    /// Run bidirectional GitHub Projects v2 sync for a single board.
    Sync { board_id: String },
    /// Batch-sync all GitHub-linked boards (ideal for cron / systemd timers).
    SyncAll,
    /// Manage kanban boards.
    Board {
        #[command(subcommand)]
        action: BoardCommands,
    },
    /// Manage kanban tasks.
    Task {
        #[command(subcommand)]
        action: TaskCommands,
    },
    /// Manage task notes.
    Note {
        #[command(subcommand)]
        action: NoteCommands,
    },
}

#[derive(Debug, Subcommand)]
enum BoardCommands {
    /// List all boards.
    List,
    /// Create a new board.
    Create {
        name: String,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        gh_org: Option<String>,
        #[arg(long)]
        gh_project: Option<i64>,
    },
}

#[derive(Debug, Subcommand)]
enum TaskCommands {
    /// List tasks with optional filters.
    List {
        #[arg(long)]
        board: Option<String>,
        #[arg(long)]
        status: Option<String>,
    },
    /// Create a new task on a board.
    Create {
        board_id: String,
        title: String,
        #[arg(long)]
        plan: Option<String>,
        #[arg(long)]
        assigned_to: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum NoteCommands {
    /// Add a note to a task.
    Add {
        task_id: String,
        content: String,
        #[arg(long, default_value = "human")]
        author: String,
        #[arg(long, default_value = "handoff")]
        kind: String,
    },
}

fn resolve_db_path(cli_db: Option<PathBuf>) -> PathBuf {
    if let Some(path) = cli_db {
        return path;
    }
    if let Ok(env_path) = std::env::var("AGENTIC_KANBAN_DB")
        && !env_path.trim().is_empty()
    {
        return PathBuf::from(env_path);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("agentic-kanban")
        .join("board.db")
}

fn open_db(cli_db: Option<PathBuf>) -> Result<Database> {
    let path = resolve_db_path(cli_db);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create DB directory {}", parent.display()))?;
    }
    Database::open(&path).with_context(|| format!("failed to open SQLite DB {}", path.display()))
}

#[tokio::main]
async fn main() -> Result<()> {
    // Always log to stderr so `mcp` keeps stdout clean for JSON-RPC.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let db = open_db(cli.db)?;

    match cli.command {
        Commands::Serve {
            host,
            port,
            webui_dir,
            sync_interval_secs,
        } => {
            let addr: SocketAddr = format!("{host}:{port}")
                .parse()
                .with_context(|| format!("invalid bind address {host}:{port}"))?;
            if sync_interval_secs > 0 {
                let sync_db = db.clone();
                tokio::spawn(async move {
                    let mut ticker =
                        tokio::time::interval(std::time::Duration::from_secs(sync_interval_secs));
                    // Skip the immediate first tick so startup stays instant.
                    ticker.tick().await;
                    loop {
                        ticker.tick().await;
                        let db_clone = sync_db.clone();
                        match tokio::task::spawn_blocking(move || {
                            sync_all_boards(&db_clone, &GhCliClient)
                        })
                        .await
                        {
                            Ok(Ok(batch)) => {
                                tracing::info!(
                                    synced = batch.synced.len(),
                                    skipped = batch.skipped,
                                    failed = batch.failed.len(),
                                    "periodic GitHub batch sync finished"
                                );
                            }
                            Ok(Err(err)) => {
                                tracing::warn!(error = %err, "periodic GitHub batch sync error");
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "periodic GitHub batch sync task panicked");
                            }
                        }
                    }
                });
            }
            agentic_kanban_server::serve(addr, db, webui_dir).await?;
        }
        Commands::Mcp => {
            agentic_kanban_mcp::run_stdio(db)?;
        }
        Commands::Sync { board_id } => {
            let report = sync_board(&db, &board_id, &GhCliClient)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Commands::SyncAll => {
            let batch = sync_all_boards(&db, &GhCliClient)?;
            println!("{}", serde_json::to_string_pretty(&batch)?);
        }
        Commands::Board { action } => match action {
            BoardCommands::List => {
                let boards = db.list_boards()?;
                println!("{}", serde_json::to_string_pretty(&boards)?);
            }
            BoardCommands::Create {
                name,
                repo,
                gh_org,
                gh_project,
            } => {
                let board = db.create_board(CreateBoard {
                    name,
                    repo,
                    gh_project_number: gh_project,
                    gh_org,
                })?;
                println!("{}", serde_json::to_string_pretty(&board)?);
            }
        },
        Commands::Task { action } => match action {
            TaskCommands::List { board, status } => {
                let status = status.map(|s| TaskStatus::from_str(&s)).transpose()?;
                let tasks = db.list_tasks(TaskFilter {
                    board_id: board,
                    status,
                    assigned_to: None,
                })?;
                println!("{}", serde_json::to_string_pretty(&tasks)?);
            }
            TaskCommands::Create {
                board_id,
                title,
                plan,
                assigned_to,
            } => {
                let task = db.create_task(CreateTask {
                    board_id,
                    title,
                    plan,
                    assigned_to,
                    ..Default::default()
                })?;
                println!("{}", serde_json::to_string_pretty(&task)?);
            }
        },
        Commands::Note { action } => match action {
            NoteCommands::Add {
                task_id,
                content,
                author,
                kind,
            } => {
                let kind = NoteKind::from_str(&kind)?;
                let note = db.create_note(CreateNote {
                    task_id,
                    author,
                    kind: Some(kind),
                    content,
                })?;
                println!("{}", serde_json::to_string_pretty(&note)?);
            }
        },
    }

    Ok(())
}
