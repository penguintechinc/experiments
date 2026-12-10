use crate::config::BridgeConfig;
use serde::{Deserialize, Serialize};
use std::path::Path;
use thiserror::Error;

const DISCORD_MAX_MESSAGE_LEN: usize = 2000;

/// Errors returned by the Discord ↔ Orca bridge router.
#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("unauthorized Discord user: {0}")]
    Unauthorized(u64),
    #[error("invalid command input: {0}")]
    InvalidInput(String),
    #[error("webhook request failed: {0}")]
    WebhookFailed(String),
}

/// Request payload forwarded to a local Orca bot HTTP webhook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaWebhookRequest {
    pub bot: String,
    pub prompt: String,
    pub discord_user_id: u64,
    pub source: String,
}

/// Response payload returned by a local Orca bot HTTP webhook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaWebhookResponse {
    pub bot: String,
    pub reply: String,
}

/// Supported Discord slash commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommandKind {
    Orca { bot: String, prompt: String },
    Bots,
    Status,
}

/// Incoming Discord event handled by [`BridgeRouter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncomingEvent {
    DirectMessage {
        user_id: u64,
        content: String,
    },
    SlashCommand {
        user_id: u64,
        command: SlashCommandKind,
    },
}

/// Abstraction for forwarding prompts to local Orca bot webhooks.
#[async_trait::async_trait]
pub trait WebhookForwarder: Send + Sync {
    async fn forward(
        &self,
        request: &OrcaWebhookRequest,
    ) -> Result<OrcaWebhookResponse, BridgeError>;
}

/// Production HTTP webhook forwarder backed by `reqwest`.
pub struct HttpWebhookForwarder {
    client: reqwest::Client,
    webhook_url: String,
}

impl HttpWebhookForwarder {
    pub fn new(webhook_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            webhook_url: webhook_url.into(),
        }
    }
}

#[async_trait::async_trait]
impl WebhookForwarder for HttpWebhookForwarder {
    async fn forward(
        &self,
        request: &OrcaWebhookRequest,
    ) -> Result<OrcaWebhookResponse, BridgeError> {
        let resp = self
            .client
            .post(&self.webhook_url)
            .json(request)
            .send()
            .await
            .map_err(|e| BridgeError::WebhookFailed(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(BridgeError::WebhookFailed(format!(
                "HTTP status {}",
                resp.status()
            )));
        }

        resp.json::<OrcaWebhookResponse>()
            .await
            .map_err(|e| BridgeError::WebhookFailed(e.to_string()))
    }
}

/// Discover locally configured Orca bots by scanning `bots_dir` for subdirectories
/// containing a `bot.json` manifest (never reading secret fields).
pub fn discover_local_bots(bots_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(bots_dir) else {
        return Vec::new();
    };
    let mut bots = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && path.join("bot.json").is_file()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
        {
            bots.push(name.to_string());
        }
    }
    bots.sort();
    bots
}

/// Routes authorized Discord DMs and slash commands to local Orca bots.
pub struct BridgeRouter<F: WebhookForwarder> {
    config: BridgeConfig,
    forwarder: F,
}

impl<F: WebhookForwarder> BridgeRouter<F> {
    pub fn new(config: BridgeConfig, forwarder: F) -> Self {
        Self { config, forwarder }
    }

    /// Handle an incoming Discord event, enforcing the user allowlist first.
    pub async fn handle_event(&self, event: IncomingEvent) -> Result<String, BridgeError> {
        let user_id = match &event {
            IncomingEvent::DirectMessage { user_id, .. }
            | IncomingEvent::SlashCommand { user_id, .. } => *user_id,
        };

        if !self.config.is_user_allowed(user_id) {
            return Err(BridgeError::Unauthorized(user_id));
        }

        match event {
            IncomingEvent::DirectMessage { user_id, content } => {
                let (bot, prompt) = parse_dm_target(&content)?;
                self.forward_to_bot(user_id, bot, prompt, "dm").await
            }
            IncomingEvent::SlashCommand { user_id, command } => match command {
                SlashCommandKind::Orca { bot, prompt } => {
                    self.forward_to_bot(user_id, bot, prompt, "slash").await
                }
                SlashCommandKind::Bots => Ok(self.format_bots_list()),
                SlashCommandKind::Status => Ok(self.format_status()),
            },
        }
    }

    async fn forward_to_bot(
        &self,
        user_id: u64,
        bot: String,
        prompt: String,
        source: &str,
    ) -> Result<String, BridgeError> {
        let bot = bot.trim().to_string();
        let prompt = prompt.trim().to_string();
        if bot.is_empty() {
            return Err(BridgeError::InvalidInput(
                "bot name cannot be empty".to_string(),
            ));
        }
        if prompt.is_empty() {
            return Err(BridgeError::InvalidInput(
                "prompt cannot be empty".to_string(),
            ));
        }

        let req = OrcaWebhookRequest {
            bot,
            prompt,
            discord_user_id: user_id,
            source: source.to_string(),
        };
        let resp = self.forwarder.forward(&req).await?;
        Ok(format_discord_reply(&resp.bot, &resp.reply))
    }

    fn format_bots_list(&self) -> String {
        let bots = discover_local_bots(&self.config.orca_bots_dir);
        if bots.is_empty() {
            "No local Orca bots found.".to_string()
        } else {
            format!("Available Orca bots: {}", bots.join(", "))
        }
    }

    fn format_status(&self) -> String {
        let bots = discover_local_bots(&self.config.orca_bots_dir);
        format!(
            "Orca Discord Bridge is online | presence={} | bots={} | allowlisted_users={}",
            if self.config.presence_enabled {
                "enabled"
            } else {
                "disabled"
            },
            bots.len(),
            self.config.allowed_discord_user_ids.len()
        )
    }
}

/// Parse a DM body into `(bot, prompt)`.
///
/// Supported formats:
/// - `/orca <bot> <prompt>`
/// - `<bot>: <prompt>`
pub fn parse_dm_target(content: &str) -> Result<(String, String), BridgeError> {
    let trimmed = content.trim();
    if let Some(rest) = trimmed.strip_prefix("/orca ") {
        let mut parts = rest.trim().splitn(2, char::is_whitespace);
        let bot = parts.next().unwrap_or("").trim();
        let prompt = parts.next().unwrap_or("").trim();
        if !bot.is_empty() && !prompt.is_empty() {
            return Ok((bot.to_string(), prompt.to_string()));
        }
    }

    if let Some((bot, prompt)) = trimmed.split_once(':') {
        let bot = bot.trim();
        let prompt = prompt.trim();
        if !bot.is_empty() && !prompt.is_empty() && !bot.contains(char::is_whitespace) {
            return Ok((bot.to_string(), prompt.to_string()));
        }
    }

    Err(BridgeError::InvalidInput(
        "DM must be formatted as '<bot>: <prompt>' or '/orca <bot> <prompt>'".to_string(),
    ))
}

/// Format an Orca bot reply to fit within Discord's 2000-character message limit.
pub fn format_discord_reply(bot: &str, reply: &str) -> String {
    let formatted = format!("**[{bot}]** {reply}");
    if formatted.chars().count() <= DISCORD_MAX_MESSAGE_LEN {
        return formatted;
    }
    let mut out: String = formatted
        .chars()
        .take(DISCORD_MAX_MESSAGE_LEN - 1)
        .collect();
    out.push('…');
    out
}

/// Discord application slash-command definitions for `/orca`, `/bots`, and `/status`.
pub fn slash_command_definitions() -> serde_json::Value {
    serde_json::json!([
        {
            "name": "orca",
            "description": "Send a prompt to a local Orca bot",
            "options": [
                {
                    "name": "bot",
                    "description": "Name of the local Orca bot",
                    "type": 3,
                    "required": true
                },
                {
                    "name": "prompt",
                    "description": "Prompt to send to the bot",
                    "type": 3,
                    "required": true
                }
            ]
        },
        {
            "name": "bots",
            "description": "List locally configured Orca bots"
        },
        {
            "name": "status",
            "description": "Show Orca Discord Bridge status"
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    struct MockForwarder {
        captured: Arc<Mutex<Vec<OrcaWebhookRequest>>>,
        reply_text: String,
    }

    impl MockForwarder {
        fn new(reply_text: impl Into<String>) -> Self {
            Self {
                captured: Arc::new(Mutex::new(Vec::new())),
                reply_text: reply_text.into(),
            }
        }
    }

    #[async_trait::async_trait]
    impl WebhookForwarder for MockForwarder {
        async fn forward(
            &self,
            request: &OrcaWebhookRequest,
        ) -> Result<OrcaWebhookResponse, BridgeError> {
            self.captured.lock().unwrap().push(request.clone());
            Ok(OrcaWebhookResponse {
                bot: request.bot.clone(),
                reply: self.reply_text.clone(),
            })
        }
    }

    fn test_config(bots_dir: PathBuf) -> BridgeConfig {
        BridgeConfig {
            discord_bot_token: "test-token".to_string(),
            discord_app_id: 123_456,
            orca_webhook_url: "http://127.0.0.1:8787/webhook".to_string(),
            allowed_discord_user_ids: HashSet::from([42]),
            presence_enabled: true,
            orca_bots_dir: bots_dir,
        }
    }

    #[tokio::test]
    async fn rejects_unauthorized_user_on_dm_and_slash_command() {
        let forwarder = MockForwarder::new("ok");
        let router = BridgeRouter::new(test_config(PathBuf::from("/nonexistent")), forwarder);

        let err = router
            .handle_event(IncomingEvent::SlashCommand {
                user_id: 999,
                command: SlashCommandKind::Status,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, BridgeError::Unauthorized(999)));

        let err = router
            .handle_event(IncomingEvent::DirectMessage {
                user_id: 999,
                content: "penguin-green: hello".to_string(),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, BridgeError::Unauthorized(999)));
    }

    #[tokio::test]
    async fn forwards_orca_slash_command_via_mock_webhook() {
        let forwarder = MockForwarder::new("All systems nominal.");
        let captured = Arc::clone(&forwarder.captured);
        let router = BridgeRouter::new(test_config(PathBuf::from("/nonexistent")), forwarder);

        let reply = router
            .handle_event(IncomingEvent::SlashCommand {
                user_id: 42,
                command: SlashCommandKind::Orca {
                    bot: "penguin-green".to_string(),
                    prompt: "check cluster health".to_string(),
                },
            })
            .await
            .unwrap();

        assert_eq!(reply, "**[penguin-green]** All systems nominal.");
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].bot, "penguin-green");
        assert_eq!(reqs[0].prompt, "check cluster health");
        assert_eq!(reqs[0].discord_user_id, 42);
        assert_eq!(reqs[0].source, "slash");
    }

    #[tokio::test]
    async fn routes_dm_colon_syntax_and_orca_prefix() {
        let forwarder = MockForwarder::new("Done.");
        let captured = Arc::clone(&forwarder.captured);
        let router = BridgeRouter::new(test_config(PathBuf::from("/nonexistent")), forwarder);

        let reply = router
            .handle_event(IncomingEvent::DirectMessage {
                user_id: 42,
                content: "penguin-red: run diagnostics".to_string(),
            })
            .await
            .unwrap();
        assert_eq!(reply, "**[penguin-red]** Done.");

        let reply2 = router
            .handle_event(IncomingEvent::DirectMessage {
                user_id: 42,
                content: "/orca penguin-green summarize PRs".to_string(),
            })
            .await
            .unwrap();
        assert_eq!(reply2, "**[penguin-green]** Done.");
        assert_eq!(captured.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn lists_bots_and_reports_status() {
        let tmp_dir =
            std::env::temp_dir().join(format!("orca-discord-bridge-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(tmp_dir.join("penguin-green")).unwrap();
        std::fs::write(tmp_dir.join("penguin-green/bot.json"), "{}").unwrap();
        std::fs::create_dir_all(tmp_dir.join("penguin-red")).unwrap();
        std::fs::write(tmp_dir.join("penguin-red/bot.json"), "{}").unwrap();

        let forwarder = MockForwarder::new("unused");
        let router = BridgeRouter::new(test_config(tmp_dir.clone()), forwarder);

        let bots_reply = router
            .handle_event(IncomingEvent::SlashCommand {
                user_id: 42,
                command: SlashCommandKind::Bots,
            })
            .await
            .unwrap();
        assert_eq!(
            bots_reply,
            "Available Orca bots: penguin-green, penguin-red"
        );

        let status_reply = router
            .handle_event(IncomingEvent::SlashCommand {
                user_id: 42,
                command: SlashCommandKind::Status,
            })
            .await
            .unwrap();
        assert!(status_reply.contains("presence=enabled"));
        assert!(status_reply.contains("bots=2"));
        assert!(status_reply.contains("allowlisted_users=1"));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn truncates_overlong_discord_reply() {
        let long_reply = "a".repeat(2500);
        let formatted = format_discord_reply("penguin-green", &long_reply);
        assert_eq!(formatted.chars().count(), DISCORD_MAX_MESSAGE_LEN);
        assert!(formatted.ends_with('…'));
    }

    #[test]
    fn slash_command_definitions_include_all_three_commands() {
        let defs = slash_command_definitions();
        let arr = defs.as_array().unwrap();
        let names: Vec<&str> = arr
            .iter()
            .filter_map(|v| v.get("name").and_then(|n| n.as_str()))
            .collect();
        assert_eq!(names, vec!["orca", "bots", "status"]);
    }
}
