//! Canonical coding-agent profiles for startup scoping and mount isolation.
//!
//! Defines the supported agent set (`claude`, `codex`, `agy`, `opencode`),
//! their dot-directories, keychain secret subsets, staged `/opt/gshell-agent`
//! binary paths, legacy deny masks, and policy/credential scoping predicates.

use serde::{Deserialize, Serialize};

/// Guest mount destination receiving only the active agent's staged directory (`ro`).
pub const GUEST_AGENT_MOUNT_DIR: &str = "/opt/gshell-agent";
/// Guest binary directory prepended to `PATH` when an agent directory is mounted.
pub const GUEST_AGENT_BIN_DIR: &str = "/opt/gshell-agent/bin";

/// Supported coding-agent identities selectable via `gshell run --agent <name>`.
///
/// Each variant maps deterministically to one dot-directory, one minimal set of
/// keychain secret keys, one staged tool directory, and scoped egress/vault rules.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    /// Anthropic Claude Code (`claude`).
    Claude,
    /// OpenAI Codex CLI (`codex`).
    Codex,
    /// Google Antigravity CLI (`agy`, also accepts `"antigravity"`).
    Agy,
    /// OpenCode multi-provider CLI (`opencode`).
    Opencode,
}

impl AgentKind {
    /// All supported agent kinds in canonical display order.
    pub const ALL: [AgentKind; 4] = [
        AgentKind::Claude,
        AgentKind::Codex,
        AgentKind::Agy,
        AgentKind::Opencode,
    ];

    /// Parses a single agent name case-insensitively, accepting `"antigravity"` for [`Self::Agy`].
    ///
    /// Fails loudly with the list of valid names on unrecognized input.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "agy" | "antigravity" => Ok(Self::Agy),
            "opencode" => Ok(Self::Opencode),
            other => Err(format!(
                "unknown agent '{other}' (expected one of: claude, codex, agy, antigravity, opencode)"
            )),
        }
    }

    /// Parses a comma-separated list of agent names, deduplicating while preserving order.
    ///
    /// Rejects empty strings, empty items, or unknown agent identifiers.
    pub fn parse_csv(raw: &str) -> Result<Vec<Self>, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(
                "empty agent list (expected comma-separated: claude,codex,agy,opencode)"
                    .to_string(),
            );
        }
        let mut out = Vec::new();
        for part in trimmed.split(',') {
            let p = part.trim();
            if p.is_empty() {
                return Err(format!("empty entry in agent list '{raw}'"));
            }
            let kind = Self::parse(p)?;
            if !out.contains(&kind) {
                out.push(kind);
            }
        }
        Ok(out)
    }

    /// Returns the canonical lowercase identifier for this agent.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Opencode => "opencode",
        }
    }

    /// Returns the primary executable filename invoked inside the sandbox.
    pub fn binary_name(self) -> &'static str {
        self.as_str()
    }

    /// Returns the default host-home-relative dot-directory for this agent.
    pub fn default_dot_rel(self) -> &'static str {
        match self {
            Self::Claude => ".claude",
            Self::Codex => ".codex",
            Self::Agy => ".gemini",
            Self::Opencode => ".config/opencode",
        }
    }

    /// Returns the minimal host keychain secret names required by this agent.
    pub fn keychain_keys(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["ANTHROPIC_API_KEY", "GITHUB_TOKEN"],
            Self::Codex => &["OPENAI_API_KEY", "GITHUB_TOKEN"],
            Self::Agy => &["GEMINI_API_KEY", "GITHUB_TOKEN"],
            Self::Opencode => &[
                "ANTHROPIC_API_KEY",
                "OPENAI_API_KEY",
                "GEMINI_API_KEY",
                "GITHUB_TOKEN",
            ],
        }
    }

    /// Returns `true` when `agents_dir/<agent>/bin/<agent>` exists on disk (file or symlink).
    ///
    /// Uses `symlink_metadata()` so regular binaries as well as relative or
    /// guest-absolute symlinks count as staged, while empty directories do not.
    pub fn is_staged_in(self, agents_dir: &std::path::Path) -> bool {
        let stage_dir = agents_dir.join(self.as_str());
        stage_dir.is_dir()
            && stage_dir
                .join("bin")
                .join(self.binary_name())
                .symlink_metadata()
                .is_ok()
    }

    /// Returns `true` when `rootfs/usr/local/bin/<agent>` exists on disk (file or symlink).
    ///
    /// Uses `symlink_metadata()` so guest-absolute npm symlinks count as bundled.
    pub fn is_bundled_in(self, rootfs: &std::path::Path) -> bool {
        rootfs
            .join("usr/local/bin")
            .join(self.binary_name())
            .symlink_metadata()
            .is_ok()
    }

    /// Returns guest binary paths inside the read-only `/opt/gshell-agent` mount.
    pub fn staged_binary_paths(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &[
                "/opt/gshell-agent/bin/claude",
                "/opt/gshell-agent/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe",
            ],
            Self::Codex => &[
                "/opt/gshell-agent/bin/codex",
                "/opt/gshell-agent/lib/node_modules/@openai/codex/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex",
                "/opt/gshell-agent/lib/node_modules/@openai/codex/node_modules/@openai/codex-linux-arm64/vendor/aarch64-unknown-linux-musl/bin/codex",
                "/opt/gshell-agent/lib/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex",
                "/opt/gshell-agent/lib/node_modules/@openai/codex-linux-arm64/vendor/aarch64-unknown-linux-musl/bin/codex",
            ],
            Self::Agy => &["/opt/gshell-agent/bin/agy"],
            Self::Opencode => &["/opt/gshell-agent/bin/opencode"],
        }
    }

    /// Returns legacy `/usr/local/...` installation paths used before per-agent staging.
    pub fn legacy_binary_paths(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &[
                "/usr/local/bin/claude",
                "/usr/local/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe",
            ],
            Self::Codex => &[
                "/usr/local/bin/codex",
                "/usr/local/lib/node_modules/@openai/codex/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex",
                "/usr/local/lib/node_modules/@openai/codex/node_modules/@openai/codex-linux-arm64/vendor/aarch64-unknown-linux-musl/bin/codex",
                "/usr/local/lib/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex",
                "/usr/local/lib/node_modules/@openai/codex-linux-arm64/vendor/aarch64-unknown-linux-musl/bin/codex",
            ],
            Self::Agy => &["/usr/local/bin/agy"],
            Self::Opencode => &["/usr/local/bin/opencode"],
        }
    }

    /// Returns deduplicated, sorted legacy binary and package dirs for all other agents.
    ///
    /// Masked inside the guest when running a single selected agent so legacy
    /// shared rootfs images cannot expose unselected agent binaries.
    pub fn other_agents_legacy_deny_paths(self) -> Vec<String> {
        let mut paths = Vec::new();
        for other in Self::ALL {
            if other == self {
                continue;
            }
            for p in other.legacy_binary_paths() {
                paths.push((*p).to_string());
            }
            match other {
                Self::Claude => {
                    paths.push("/usr/local/lib/node_modules/@anthropic-ai/claude-code".to_string());
                }
                Self::Codex => {
                    paths.push("/usr/local/lib/node_modules/@openai/codex".to_string());
                }
                Self::Agy | Self::Opencode => {}
            }
        }
        paths.sort();
        paths.dedup();
        paths
    }

    /// Identifies which [`AgentKind`] owns a staged, legacy, or `/bin/<agent>` path.
    ///
    /// Returns `None` for shared utilities such as `/usr/bin/curl` or `/usr/local/bin/aia`.
    pub fn owner_of_binary_path(path: &str) -> Option<AgentKind> {
        for agent in Self::ALL {
            if agent.staged_binary_paths().contains(&path)
                || agent.legacy_binary_paths().contains(&path)
            {
                return Some(agent);
            }
            let usr_merge = format!("/bin/{}", agent.binary_name());
            let usr_bin = format!("/usr/bin/{}", agent.binary_name());
            if path == usr_merge || path == usr_bin {
                return Some(agent);
            }
        }
        None
    }

    /// Returns `true` when this agent may access the named credential vault provider.
    pub fn allows_credential_provider(self, provider: &str) -> bool {
        match provider.to_ascii_lowercase().as_str() {
            "anthropic" => matches!(self, Self::Claude | Self::Opencode),
            "openai" => matches!(self, Self::Codex | Self::Opencode),
            "gemini" => matches!(self, Self::Agy | Self::Opencode),
            _ => true,
        }
    }

    /// Returns `true` when the named `network_policies` rule key applies to this agent.
    pub fn allows_network_rule_key(self, rule_key: &str) -> bool {
        match rule_key {
            "claude_auth" => self == Self::Claude,
            "codex_openai" => self == Self::Codex,
            "gemini_google" => self == Self::Agy,
            "opencode_upstream" | "opencode_local_llm" => self == Self::Opencode,
            _ => true,
        }
    }

    /// Returns `true` when a `model_providers` endpoint host is permitted for this agent.
    ///
    /// Unclassified custom hosts stay allowed; known Anthropic, OpenAI,
    /// Google/Gemini, and OpenCode hosts are restricted to their owning agent (and `opencode`).
    pub fn allows_model_provider_host(self, host: &str) -> bool {
        if self == Self::Opencode {
            return true;
        }
        let norm = host.trim().trim_end_matches('.').to_ascii_lowercase();
        let is_anthropic = norm == "anthropic.com"
            || norm.ends_with(".anthropic.com")
            || norm == "claude.ai"
            || norm.ends_with(".claude.ai")
            || norm == "claude.com"
            || norm.ends_with(".claude.com");
        let is_openai = norm == "openai.com"
            || norm.ends_with(".openai.com")
            || norm == "chatgpt.com"
            || norm.ends_with(".chatgpt.com");
        let is_google = norm == "googleapis.com"
            || norm.ends_with(".googleapis.com")
            || norm == "accounts.google.com"
            || norm == "ai.google.dev"
            || norm.ends_with(".ai.google.dev")
            || norm == "antigravity.google"
            || norm.ends_with(".antigravity.google")
            || norm == "codeassist.google.com";
        let is_opencode =
            norm == "opencode.ai" || norm.ends_with(".opencode.ai") || norm == "models.dev";

        match self {
            Self::Claude => !is_openai && !is_google && !is_opencode,
            Self::Codex => !is_anthropic && !is_google && !is_opencode,
            Self::Agy => !is_anthropic && !is_openai && !is_opencode,
            Self::Opencode => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_and_parse_csv() {
        assert_eq!(
            AgentKind::parse("claude").expect("claude"),
            AgentKind::Claude
        );
        assert_eq!(AgentKind::parse("CODEX").expect("codex"), AgentKind::Codex);
        assert_eq!(AgentKind::parse("agy").expect("agy"), AgentKind::Agy);
        assert_eq!(
            AgentKind::parse("antigravity").expect("alias"),
            AgentKind::Agy
        );
        assert_eq!(
            AgentKind::parse("opencode").expect("opencode"),
            AgentKind::Opencode
        );
        assert!(AgentKind::parse("unknown").is_err());

        let parsed = AgentKind::parse_csv("claude, antigravity, claude, opencode").expect("csv");
        assert_eq!(
            parsed,
            vec![AgentKind::Claude, AgentKind::Agy, AgentKind::Opencode]
        );
        assert!(AgentKind::parse_csv("").is_err());
        assert!(AgentKind::parse_csv("claude,,codex").is_err());
        assert!(AgentKind::parse_csv("claude,nope").is_err());
    }

    #[test]
    fn test_owner_and_scoping_predicates() {
        assert_eq!(
            AgentKind::owner_of_binary_path("/opt/gshell-agent/bin/claude"),
            Some(AgentKind::Claude)
        );
        assert_eq!(
            AgentKind::owner_of_binary_path(
                "/usr/local/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe"
            ),
            Some(AgentKind::Claude)
        );
        assert_eq!(
            AgentKind::owner_of_binary_path("/usr/local/bin/codex"),
            Some(AgentKind::Codex)
        );
        assert_eq!(
            AgentKind::owner_of_binary_path(
                "/usr/local/lib/node_modules/@openai/codex/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex"
            ),
            Some(AgentKind::Codex)
        );
        assert_eq!(
            AgentKind::owner_of_binary_path(
                "/opt/gshell-agent/lib/node_modules/@openai/codex-linux-arm64/vendor/aarch64-unknown-linux-musl/bin/codex"
            ),
            Some(AgentKind::Codex)
        );
        assert_eq!(
            AgentKind::owner_of_binary_path("/bin/agy"),
            Some(AgentKind::Agy)
        );
        assert_eq!(
            AgentKind::owner_of_binary_path("/opt/gshell-agent/bin/opencode"),
            Some(AgentKind::Opencode)
        );
        assert_eq!(AgentKind::owner_of_binary_path("/usr/bin/curl"), None);
        assert_eq!(AgentKind::owner_of_binary_path("/usr/local/bin/aia"), None);

        assert!(AgentKind::Claude.allows_credential_provider("anthropic"));
        assert!(AgentKind::Claude.allows_credential_provider("github"));
        assert!(!AgentKind::Claude.allows_credential_provider("openai"));
        assert!(!AgentKind::Claude.allows_credential_provider("gemini"));
        assert!(AgentKind::Opencode.allows_credential_provider("anthropic"));
        assert!(AgentKind::Opencode.allows_credential_provider("openai"));
        assert!(AgentKind::Opencode.allows_credential_provider("gemini"));

        assert!(AgentKind::Claude.allows_network_rule_key("claude_auth"));
        assert!(!AgentKind::Claude.allows_network_rule_key("codex_openai"));
        assert!(!AgentKind::Claude.allows_network_rule_key("gemini_google"));
        assert!(!AgentKind::Claude.allows_network_rule_key("opencode_upstream"));
        assert!(!AgentKind::Claude.allows_network_rule_key("opencode_local_llm"));
        assert!(AgentKind::Codex.allows_network_rule_key("codex_openai"));
        assert!(!AgentKind::Codex.allows_network_rule_key("opencode_upstream"));
        assert!(!AgentKind::Codex.allows_network_rule_key("opencode_local_llm"));
        assert!(AgentKind::Agy.allows_network_rule_key("gemini_google"));
        assert!(!AgentKind::Agy.allows_network_rule_key("opencode_upstream"));
        assert!(!AgentKind::Agy.allows_network_rule_key("opencode_local_llm"));
        assert!(!AgentKind::Opencode.allows_network_rule_key("claude_auth"));
        assert!(AgentKind::Opencode.allows_network_rule_key("opencode_upstream"));
        assert!(AgentKind::Opencode.allows_network_rule_key("opencode_local_llm"));
        assert!(AgentKind::Opencode.allows_network_rule_key("model_providers"));

        assert!(AgentKind::Claude.allows_model_provider_host("api.anthropic.com"));
        assert!(AgentKind::Claude.allows_model_provider_host("*.anthropic.com"));
        assert!(AgentKind::Claude.allows_model_provider_host("*.claude.ai"));
        assert!(AgentKind::Claude.allows_model_provider_host("*.claude.com"));
        assert!(AgentKind::Claude.allows_model_provider_host("llm.internal.example"));
        assert!(!AgentKind::Claude.allows_model_provider_host("api.openai.com"));
        assert!(!AgentKind::Claude.allows_model_provider_host("*.chatgpt.com"));
        assert!(!AgentKind::Claude.allows_model_provider_host("generativelanguage.googleapis.com"));
        assert!(!AgentKind::Claude.allows_model_provider_host("antigravity.google"));
        assert!(!AgentKind::Claude.allows_model_provider_host("opencode.ai"));
        assert!(!AgentKind::Claude.allows_model_provider_host("models.dev"));
        assert!(AgentKind::Codex.allows_model_provider_host("api.openai.com"));
        assert!(AgentKind::Codex.allows_model_provider_host("*.chatgpt.com"));
        assert!(!AgentKind::Codex.allows_model_provider_host("claude.ai"));
        assert!(!AgentKind::Codex.allows_model_provider_host("auth.claude.ai"));
        assert!(!AgentKind::Codex.allows_model_provider_host("codeassist.google.com"));
        assert!(!AgentKind::Codex.allows_model_provider_host("opencode.ai"));
        assert!(AgentKind::Agy.allows_model_provider_host("ai.google.dev"));
        assert!(AgentKind::Agy.allows_model_provider_host("antigravity.google"));
        assert!(AgentKind::Agy.allows_model_provider_host("*.antigravity.google"));
        assert!(AgentKind::Agy.allows_model_provider_host("codeassist.google.com"));
        assert!(!AgentKind::Agy.allows_model_provider_host("chatgpt.com"));
        assert!(!AgentKind::Agy.allows_model_provider_host("platform.claude.com"));
        assert!(!AgentKind::Agy.allows_model_provider_host("opencode.ai"));
        assert!(AgentKind::Opencode.allows_model_provider_host("api.openai.com"));
        assert!(AgentKind::Opencode.allows_model_provider_host("api.anthropic.com"));
        assert!(AgentKind::Opencode.allows_model_provider_host("generativelanguage.googleapis.com"));
        assert!(AgentKind::Opencode.allows_model_provider_host("opencode.ai"));
        assert!(AgentKind::Opencode.allows_model_provider_host("models.dev"));

        let deny = AgentKind::Claude.other_agents_legacy_deny_paths();
        assert!(deny.contains(&"/usr/local/bin/codex".to_string()));
        assert!(deny.contains(&"/usr/local/lib/node_modules/@openai/codex".to_string()));
        assert!(deny.contains(
            &"/usr/local/lib/node_modules/@openai/codex/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex".to_string()
        ));
        assert!(deny.contains(
            &"/usr/local/lib/node_modules/@openai/codex-linux-arm64/vendor/aarch64-unknown-linux-musl/bin/codex".to_string()
        ));
        assert!(!deny.contains(&"/usr/local/bin/claude".to_string()));
    }

    #[test]
    fn test_is_staged_in() {
        use crate::crypto::generate_capability_token;
        use std::fs;
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!(
            "gshell-agent-staged-{}",
            generate_capability_token().expect("rand")
        ));
        let _ = fs::remove_dir_all(&base);

        // Missing directory -> false.
        assert!(!AgentKind::Claude.is_staged_in(&base));

        // Empty agent directory -> false.
        let empty_claude = base.join("claude");
        fs::create_dir_all(&empty_claude).expect("mkdir empty");
        assert!(!AgentKind::Claude.is_staged_in(&base));

        // Regular binary at bin/<agent> -> true.
        let bin_dir = empty_claude.join("bin");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");
        fs::write(bin_dir.join("claude"), b"elf").expect("write bin");
        assert!(AgentKind::Claude.is_staged_in(&base));

        // Symlink (even guest-absolute/dangling on host) at bin/<agent> -> true.
        let codex_bin_dir = base.join("codex/bin");
        fs::create_dir_all(&codex_bin_dir).expect("mkdir codex bin");
        symlink(
            "/opt/gshell-agent/lib/node_modules/@openai/codex/bin/codex.js",
            codex_bin_dir.join("codex"),
        )
        .expect("create symlink");
        assert!(AgentKind::Codex.is_staged_in(&base));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_is_bundled_in() {
        use crate::crypto::generate_capability_token;
        use std::fs;
        use std::os::unix::fs::symlink;

        let rootfs = std::env::temp_dir().join(format!(
            "gshell-agent-bundled-{}",
            generate_capability_token().expect("rand")
        ));
        let _ = fs::remove_dir_all(&rootfs);

        // Missing rootfs/bin -> false.
        assert!(!AgentKind::Claude.is_bundled_in(&rootfs));

        let bin_dir = rootfs.join("usr/local/bin");
        fs::create_dir_all(&bin_dir).expect("mkdir usr/local/bin");
        assert!(!AgentKind::Agy.is_bundled_in(&rootfs));

        // Regular binary -> true.
        fs::write(bin_dir.join("agy"), b"elf").expect("write agy");
        assert!(AgentKind::Agy.is_bundled_in(&rootfs));

        // Guest-absolute symlink (dangling on host) -> true.
        symlink(
            "/usr/local/lib/node_modules/@openai/codex/bin/codex.js",
            bin_dir.join("codex"),
        )
        .expect("create codex symlink");
        assert!(AgentKind::Codex.is_bundled_in(&rootfs));
        assert!(!AgentKind::Opencode.is_bundled_in(&rootfs));

        let _ = fs::remove_dir_all(&rootfs);
    }
}
