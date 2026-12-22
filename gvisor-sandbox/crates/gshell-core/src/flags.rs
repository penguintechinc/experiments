//! PostHog opt-out kill-switch flags with local cache and safe defaults.
//!
//! All security mechanisms default to enabled when flags are unseen or the
//! PostHog endpoint is unreachable, keeping air-gapped deployments fail-closed.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// PostHog kill-switch flag key disabling TLS ClientHello SNI verification.
pub const FLAG_DISABLE_SNI_CHECK: &str = "gshell.disable-sni-check";
/// PostHog kill-switch flag key disabling binary identity allowlists.
pub const FLAG_DISABLE_BINARY_CHECK: &str = "gshell.disable-binary-check";
/// PostHog kill-switch flag key disabling macOS Seatbelt wrapping.
pub const FLAG_DISABLE_SEATBELT: &str = "gshell.disable-seatbelt";

/// Cached snapshot of `gshell` opt-out kill-switch feature flags.
///
/// Unseen or missing keys resolve to `false`, meaning the corresponding
/// security control remains active.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeatureFlags {
    /// Map of PostHog flag key to boolean toggle value.
    #[serde(default)]
    pub flags: BTreeMap<String, bool>,
}

impl FeatureFlags {
    /// Returns the default cache file path under `$XDG_CACHE_HOME/gshell/flags.json`.
    pub fn default_cache_path() -> PathBuf {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        base.join("gshell").join("flags.json")
    }

    /// Loads cached feature flags from disk, falling back to empty (all checks ON).
    ///
    /// Logs a warning on corrupt cache contents instead of failing startup.
    pub fn load() -> Self {
        Self::load_from(&Self::default_cache_path())
    }

    /// Loads cached feature flags from an explicit file path.
    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str::<FeatureFlags>(&raw) {
                Ok(parsed) => parsed,
                Err(err) => {
                    tracing::warn!(path = %path.display(), error = %err, "ignoring corrupt feature flag cache");
                    Self::default()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "failed to read feature flag cache");
                Self::default()
            }
        }
    }

    /// Returns whether a kill-switch flag is explicitly enabled.
    ///
    /// Missing flags return `false` so opt-out controls stay fail-closed.
    pub fn is_disabled(&self, key: &str) -> bool {
        self.flags.get(key).copied().unwrap_or(false)
    }

    /// Returns whether TLS SNI verification is active.
    pub fn sni_check_enabled(&self) -> bool {
        !self.is_disabled(FLAG_DISABLE_SNI_CHECK)
    }

    /// Returns whether proxy binary identity verification is active.
    pub fn binary_check_enabled(&self) -> bool {
        !self.is_disabled(FLAG_DISABLE_BINARY_CHECK)
    }

    /// Returns whether macOS Seatbelt network confinement is active.
    pub fn seatbelt_enabled(&self) -> bool {
        !self.is_disabled(FLAG_DISABLE_SEATBELT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_missing_and_corrupt_cache_default_on() {
        let missing = std::env::temp_dir().join("gshell-nonexistent-flags.json");
        let flags = FeatureFlags::load_from(&missing);
        assert!(flags.sni_check_enabled());
        assert!(flags.binary_check_enabled());
        assert!(flags.seatbelt_enabled());

        let corrupt = std::env::temp_dir().join("gshell-corrupt-flags.json");
        fs::write(&corrupt, "{bad json").expect("write");
        let flags2 = FeatureFlags::load_from(&corrupt);
        let _ = fs::remove_file(&corrupt);
        assert!(flags2.sni_check_enabled());
    }

    #[test]
    fn test_explicit_kill_switch_disables_only_named_control() {
        let path = std::env::temp_dir().join("gshell-valid-flags.json");
        fs::write(&path, r#"{"flags":{"gshell.disable-sni-check":true}}"#).expect("write");
        let flags = FeatureFlags::load_from(&path);
        let _ = fs::remove_file(&path);
        assert!(!flags.sni_check_enabled());
        assert!(flags.binary_check_enabled());
        assert!(flags.seatbelt_enabled());
    }
}
