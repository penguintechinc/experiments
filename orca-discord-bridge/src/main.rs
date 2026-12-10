use clap::{Parser, Subcommand};
use orca_discord_bridge::bridge::{
    BridgeRouter, HttpWebhookForwarder, IncomingEvent, SlashCommandKind, slash_command_definitions,
};
use orca_discord_bridge::config::BridgeConfig;
use orca_discord_bridge::presence::{
    DiscordIpcTransport, PresenceBuilder, PresenceState, PresenceTransport,
};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "orca-discord-bridge",
    version,
    about = "Discord Rich Presence and bot bridge for local Orca bots"
)]
struct Cli {
    #[command(subcommand)]
    command: SubCommand,
}

#[derive(Debug, Subcommand)]
enum SubCommand {
    /// Run the Discord ↔ Orca bot bridge (reads all secrets from env vars).
    Run,
    /// Publish Orca workspace Rich Presence to the local Discord desktop client.
    Presence {
        /// Active Orca workspace name.
        #[arg(long)]
        workspace: String,
        /// Active Orca agent/bot name.
        #[arg(long)]
        agent: String,
        /// Active model identifier.
        #[arg(long)]
        model: String,
        /// Optional short status note.
        #[arg(long)]
        note: Option<String>,
    },
    /// Register `/orca`, `/bots`, and `/status` slash commands with Discord.
    RegisterCommands,
}

#[tokio::main]
async fn main() {
    init_tracing();
    let cli = Cli::parse();

    if let Err(err) = dispatch(cli).await {
        error!(error = %err, "command failed");
        std::process::exit(1);
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

async fn dispatch(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let config = BridgeConfig::from_env()?;

    match cli.command {
        SubCommand::Run => {
            info!(
                app_id = config.discord_app_id,
                presence_enabled = config.presence_enabled,
                bots_dir = %config.orca_bots_dir.display(),
                "starting orca-discord-bridge"
            );
            let forwarder = HttpWebhookForwarder::new(config.orca_webhook_url.clone());
            let router = BridgeRouter::new(config.clone(), forwarder);
            if let Some(&first_user) = config.allowed_discord_user_ids.iter().next() {
                let status = router
                    .handle_event(IncomingEvent::SlashCommand {
                        user_id: first_user,
                        command: SlashCommandKind::Status,
                    })
                    .await?;
                info!(%status, "bridge router initialized");
            }
            info!("waiting for shutdown signal (Ctrl+C)");
            tokio::signal::ctrl_c().await?;
            info!("shutting down orca-discord-bridge");
        }
        SubCommand::Presence {
            workspace,
            agent,
            model,
            note,
        } => {
            if !config.presence_enabled {
                warn!("PRESENCE_ENABLED=false; skipping Discord Rich Presence update");
                return Ok(());
            }
            let mut state = PresenceState::new(workspace, agent, model);
            if let Some(n) = note {
                state = state.with_status_note(n);
            }
            let payload = PresenceBuilder::build(&state);
            let mut transport = DiscordIpcTransport::new();
            transport.connect(config.discord_app_id).await?;
            transport.set_activity(&payload).await?;
            info!(details = %payload.details, state = %payload.state, "updated Discord Rich Presence");
            tokio::signal::ctrl_c().await?;
            let _ = transport.clear_activity().await;
        }
        SubCommand::RegisterCommands => {
            let url = format!(
                "https://discord.com/api/v10/applications/{}/commands",
                config.discord_app_id
            );
            let client = reqwest::Client::new();
            let resp = client
                .put(&url)
                .header("Authorization", format!("Bot {}", config.discord_bot_token))
                .json(&slash_command_definitions())
                .send()
                .await?;
            if !resp.status().is_success() {
                return Err(format!("Discord API returned HTTP {}", resp.status()).into());
            }
            info!(
                app_id = config.discord_app_id,
                "registered Discord slash commands"
            );
        }
    }

    Ok(())
}
