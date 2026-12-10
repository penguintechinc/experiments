use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;
use thiserror::Error;

/// Errors returned while loading or validating [`BridgeConfig`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("missing required environment variable: {0}")]
    MissingVar(&'static str),
    #[error("invalid value for {var}: {reason}")]
    InvalidVar { var: &'static str, reason: String },
}

/// Runtime configuration for `orca-discord-bridge`.
///
/// All secrets are read exclusively from environment variables; CLI flags
/// must never accept tokens or credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct BridgeConfig {
    pub discord_bot_token: String,
    pub discord_app_id: u64,
    pub orca_webhook_url: String,
    pub allowed_discord_user_ids: HashSet<u64>,
    pub presence_enabled: bool,
    pub orca_bots_dir: PathBuf,
}

impl fmt::Debug for BridgeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BridgeConfig")
            .field("discord_bot_token", &"[REDACTED]")
            .field("discord_app_id", &self.discord_app_id)
            .field("orca_webhook_url", &self.orca_webhook_url)
            .field("allowed_discord_user_ids", &self.allowed_discord_user_ids)
            .field("presence_enabled", &self.presence_enabled)
            .field("orca_bots_dir", &self.orca_bots_dir)
            .finish()
    }
}

impl BridgeConfig {
    /// Load configuration from the current process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Load configuration using a custom lookup function (used in unit tests).
    pub fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let discord_bot_token = require_non_empty(&lookup, "DISCORD_BOT_TOKEN")?;

        let app_id_raw = require_non_empty(&lookup, "DISCORD_APP_ID")?;
        let discord_app_id = app_id_raw
            .parse::<u64>()
            .map_err(|_| ConfigError::InvalidVar {
                var: "DISCORD_APP_ID",
                reason: "must be an unsigned 64-bit integer".to_string(),
            })?;

        let orca_webhook_url = require_non_empty(&lookup, "ORCA_WEBHOOK_URL")?;
        if !orca_webhook_url.starts_with("http://") && !orca_webhook_url.starts_with("https://") {
            return Err(ConfigError::InvalidVar {
                var: "ORCA_WEBHOOK_URL",
                reason: "must start with http:// or https://".to_string(),
            });
        }

        let allowed_raw = require_non_empty(&lookup, "ALLOWED_DISCORD_USER_IDS")?;
        let allowed_discord_user_ids = parse_user_id_list(&allowed_raw)?;

        let presence_enabled = match lookup("PRESENCE_ENABLED") {
            Some(val) if !val.trim().is_empty() => parse_bool(&val)?,
            _ => true,
        };

        let orca_bots_dir = match lookup("ORCA_BOTS_DIR") {
            Some(dir) if !dir.trim().is_empty() => PathBuf::from(dir.trim()),
            _ => default_bots_dir(&lookup),
        };

        Ok(Self {
            discord_bot_token,
            discord_app_id,
            orca_webhook_url,
            allowed_discord_user_ids,
            presence_enabled,
            orca_bots_dir,
        })
    }

    /// Returns `true` if the given Discord user ID is explicitly allowlisted.
    pub fn is_user_allowed(&self, user_id: u64) -> bool {
        self.allowed_discord_user_ids.contains(&user_id)
    }
}

fn require_non_empty<F>(lookup: &F, var: &'static str) -> Result<String, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    match lookup(var) {
        Some(v) if !v.trim().is_empty() => Ok(v.trim().to_string()),
        _ => Err(ConfigError::MissingVar(var)),
    }
}

fn parse_user_id_list(raw: &str) -> Result<HashSet<u64>, ConfigError> {
    let mut ids = HashSet::new();
    for entry in raw.split(',') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let id = trimmed
            .parse::<u64>()
            .map_err(|_| ConfigError::InvalidVar {
                var: "ALLOWED_DISCORD_USER_IDS",
                reason: format!("invalid Discord user ID '{trimmed}'"),
            })?;
        ids.insert(id);
    }

    if ids.is_empty() {
        return Err(ConfigError::InvalidVar {
            var: "ALLOWED_DISCORD_USER_IDS",
            reason: "must contain at least one Discord user ID".to_string(),
        });
    }
    Ok(ids)
}

fn parse_bool(raw: &str) -> Result<bool, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(ConfigError::InvalidVar {
            var: "PRESENCE_ENABLED",
            reason: format!("invalid boolean '{other}'"),
        }),
    }
}

fn default_bots_dir<F>(lookup: &F) -> PathBuf
where
    F: Fn(&str) -> Option<String>,
{
    match lookup("HOME") {
        Some(home) if !home.trim().is_empty() => PathBuf::from(home.trim()).join(".orca/bots"),
        _ => PathBuf::from(".orca/bots"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn base_env() -> HashMap<&'static str, &'static str> {
        HashMap::from([
            ("DISCORD_BOT_TOKEN", "test-secret-token-value"),
            ("DISCORD_APP_ID", "123456789012345678"),
            ("ORCA_WEBHOOK_URL", "http://127.0.0.1:8787/webhook"),
            ("ALLOWED_DISCORD_USER_IDS", "111111, 222222"),
            ("PRESENCE_ENABLED", "true"),
            ("HOME", "/home/penguin"),
        ])
    }

    #[test]
    fn parses_valid_config() {
        let env = base_env();
        let cfg = BridgeConfig::from_lookup(|k| env.get(k).map(|v| (*v).to_string()))
            .expect("valid config should parse");

        assert_eq!(cfg.discord_app_id, 123_456_789_012_345_678);
        assert_eq!(cfg.orca_webhook_url, "http://127.0.0.1:8787/webhook");
        assert!(cfg.is_user_allowed(111_111));
        assert!(cfg.is_user_allowed(222_222));
        assert!(!cfg.is_user_allowed(999_999));
        assert!(cfg.presence_enabled);
        assert_eq!(cfg.orca_bots_dir, PathBuf::from("/home/penguin/.orca/bots"));
    }

    #[test]
    fn redacts_bot_token_in_debug_output() {
        let env = base_env();
        let cfg = BridgeConfig::from_lookup(|k| env.get(k).map(|v| (*v).to_string())).unwrap();
        let debug_str = format!("{cfg:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains("test-secret-token-value"));
    }

    #[test]
    fn rejects_missing_required_vars() {
        let mut env = base_env();
        env.remove("DISCORD_BOT_TOKEN");
        let err = BridgeConfig::from_lookup(|k| env.get(k).map(|v| (*v).to_string())).unwrap_err();
        assert_eq!(err, ConfigError::MissingVar("DISCORD_BOT_TOKEN"));
    }

    #[test]
    fn rejects_invalid_webhook_scheme() {
        let mut env = base_env();
        env.insert("ORCA_WEBHOOK_URL", "ftp://127.0.0.1/webhook");
        let err = BridgeConfig::from_lookup(|k| env.get(k).map(|v| (*v).to_string())).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidVar {
                var: "ORCA_WEBHOOK_URL",
                ..
            }
        ));
    }

    #[test]
    fn rejects_invalid_user_id_in_allowlist() {
        let mut env = base_env();
        env.insert("ALLOWED_DISCORD_USER_IDS", "111111,not-a-number");
        let err = BridgeConfig::from_lookup(|k| env.get(k).map(|v| (*v).to_string())).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidVar {
                var: "ALLOWED_DISCORD_USER_IDS",
                ..
            }
        ));
    }

    #[test]
    fn defaults_presence_enabled_to_true_and_parses_false() {
        let mut env = base_env();
        env.remove("PRESENCE_ENABLED");
        let cfg = BridgeConfig::from_lookup(|k| env.get(k).map(|v| (*v).to_string())).unwrap();
        assert!(cfg.presence_enabled);

        env.insert("PRESENCE_ENABLED", "false");
        let cfg = BridgeConfig::from_lookup(|k| env.get(k).map(|v| (*v).to_string())).unwrap();
        assert!(!cfg.presence_enabled);
    }
}
