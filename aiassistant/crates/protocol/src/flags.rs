//! PostHog feature flag client and license-tier evaluator with atomic disk
//! persistence (`~/.cache/agentic-assistant/flags.json`) and domain-aware
//! graceful degradation when `license.penguintech.io` is unreachable.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Default PostHog and license server base URL.
pub const DEFAULT_LICENSE_SERVER_URL: &str = "https://license.penguintech.io";

/// Default cache subdirectory under `XDG_CACHE_HOME`.
pub const CACHE_REL_PATH: &str = "agentic-assistant/flags.json";

/// Maximum offline cache age before cached entitlements expire (30 days).
pub const MAX_CACHE_AGE_SECS: i64 = 30 * 24 * 60 * 60;

/// Kill-switch flag disabling sidecar LLM synthesis (`unseen/OFF` = enabled).
pub const FLAG_DISABLE_SIDECAR_LLM: &str = "agentic-assistant.disable-sidecar-llm";

/// Kill-switch flag disabling Stop-hook doc/arch reminders (`unseen/OFF` = enabled).
pub const FLAG_DISABLE_STOP_NAG: &str = "agentic-assistant.disable-stop-nag";

/// Feature flag enabling background/manual skill package distillation (`unseen/OFF` = disabled).
pub const FLAG_SKILL_DISTILLER: &str = "agentic-assistant.skill-distiller";

/// Feature flag enabling team/enterprise OIDC auth mode (`unseen/OFF` = disabled).
pub const FLAG_TEAM_OIDC: &str = "agentic-assistant.team-oidc";

/// Hardcoded PenguinTech-controlled domain suffixes that bypass external license enforcement.
const BYPASS_DOMAINS: [&str; 3] = [".penguincloud.io", ".penguintech.cloud", ".localhost.local"];

/// Commercial license tier levels enforced cumulatively across axes.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum LicenseTier {
    /// Baseline free tier (single team, full modules, unmetered).
    #[default]
    Free,
    /// Professional tier (unlimited teams, Google OAuth2 SSO, webhooks).
    Professional,
    /// Enterprise tier (multi-tenancy, SAML/OIDC SSO, BYOK AI, external KMS).
    Enterprise,
}

impl LicenseTier {
    /// Parses a license tier label returned by `license.penguintech.io`, defaulting
    /// unrecognized values to [`LicenseTier::Free`] to fail closed on privilege.
    pub fn from_wire_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "enterprise" => Self::Enterprise,
            "professional" | "pro" => Self::Professional,
            _ => Self::Free,
        }
    }

    /// Returns the canonical lowercase tier label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Professional => "professional",
            Self::Enterprise => "enterprise",
        }
    }
}

/// Errors raised when constructing a [`FlagClient`] or parsing configuration.
#[derive(Debug, thiserror::Error)]
pub enum FlagError {
    /// Failed to build the pure-Rust HTTPS client for PostHog/license evaluation.
    #[error("failed to construct flag HTTP client: {0}")]
    HttpClientBuild(#[from] reqwest::Error),
}

/// Outcome returned by [`FlagClient::refresh`] so callers can observe whether
/// live server state, cached fallback, or unconfigured local state is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// Successfully refreshed flags (and license tier when applicable) from server.
    Live,
    /// Server request failed or was discarded due to concurrent mutation; cached state preserved.
    DegradedCached,
    /// PostHog API key is unset; using locally cached or default flag state.
    Unconfigured,
}

/// Construction options for [`FlagClient`].
#[derive(Debug, Clone)]
pub struct FlagClientOptions {
    /// PostHog project API key (`POSTHOG_KEY`); empty disables remote polling.
    pub posthog_key: String,
    /// PostHog base URL (`POSTHOG_HOST`), defaulting to [`DEFAULT_LICENSE_SERVER_URL`].
    pub posthog_host: String,
    /// Optional PenguinTech license key (`LICENSE_KEY`) for tier checks.
    pub license_key: String,
    /// License server base URL (`LICENSE_SERVER_URL`), defaulting to [`DEFAULT_LICENSE_SERVER_URL`].
    pub license_server_url: String,
    /// Product identifier sent to license validation (`agentic-assistant`).
    pub product_name: String,
    /// Optional deployment host evaluated for domain-based license bypass.
    pub domain_host: Option<String>,
    /// Override path for the on-disk flag cache (`None` disables disk persistence).
    pub cache_path: Option<PathBuf>,
    /// HTTP timeout for remote flag and license requests.
    pub timeout: Duration,
}

impl Default for FlagClientOptions {
    fn default() -> Self {
        Self {
            posthog_key: String::new(),
            posthog_host: DEFAULT_LICENSE_SERVER_URL.to_string(),
            license_key: String::new(),
            license_server_url: DEFAULT_LICENSE_SERVER_URL.to_string(),
            product_name: "agentic-assistant".to_string(),
            domain_host: None,
            cache_path: default_cache_path(),
            timeout: Duration::from_secs(5),
        }
    }
}

impl FlagClientOptions {
    /// Populates [`FlagClientOptions`] from standard `POSTHOG_*` and `LICENSE_*`
    /// environment variables while preserving default disk cache location.
    pub fn from_env() -> Self {
        let mut opts = Self::default();
        if let Some(v) = non_empty_env("POSTHOG_KEY") {
            opts.posthog_key = v;
        }
        if let Some(v) = non_empty_env("POSTHOG_HOST") {
            opts.posthog_host = v;
        }
        if let Some(v) = non_empty_env("LICENSE_KEY") {
            opts.license_key = v;
        }
        if let Some(v) = non_empty_env("LICENSE_SERVER_URL") {
            opts.license_server_url = v;
        }
        if let Some(v) = non_empty_env("PRODUCT_NAME") {
            opts.product_name = v;
        }
        if let Some(v) = non_empty_env("AA_DEPLOYMENT_HOST") {
            opts.domain_host = Some(v);
        }
        opts
    }
}

/// Returns the default on-disk cache path (`~/.cache/agentic-assistant/flags.json`).
pub fn default_cache_path() -> Option<PathBuf> {
    dirs::cache_dir().map(|dir| dir.join(CACHE_REL_PATH))
}

/// Returns `true` when `host` belongs to a PenguinTech-controlled bypass domain
/// (`*.penguincloud.io`, `*.penguintech.cloud`, or `*.localhost.local`).
pub fn is_bypass_domain(host: &str) -> bool {
    let bare = host
        .trim()
        .split(':')
        .next()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if bare.is_empty() {
        return false;
    }
    BYPASS_DOMAINS.iter().any(|suffix| {
        let exact = suffix.trim_start_matches('.');
        bare == exact || bare.ends_with(suffix)
    })
}

/// Returns `true` when requests for `host` require live or cached license validation.
pub fn requires_license(host: &str) -> bool {
    !is_bypass_domain(host)
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct CachedFlagsFile {
    #[serde(default)]
    flags: HashMap<String, bool>,
    #[serde(default)]
    tier: LicenseTier,
    #[serde(default)]
    fetched_at_unix: i64,
    #[serde(default)]
    scope_hash: String,
}

#[derive(Debug, Default, Clone)]
struct FlagState {
    flags: HashMap<String, bool>,
    tier: LicenseTier,
    fetched_at_unix: i64,
}

/// Thread-safe PostHog feature flag and license client with atomic disk cache
/// persistence and generation-checked asynchronous refresh.
pub struct FlagClient {
    options: FlagClientOptions,
    scope_hash: String,
    http: reqwest::Client,
    generation: AtomicU64,
    state: Mutex<FlagState>,
}

impl std::fmt::Debug for FlagClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlagClient")
            .field("posthog_host", &self.options.posthog_host)
            .field("license_server_url", &self.options.license_server_url)
            .field("domain_host", &self.options.domain_host)
            .field("cache_path", &self.options.cache_path)
            .field("generation", &self.generation.load(Ordering::Relaxed))
            .finish()
    }
}

impl FlagClient {
    /// Creates a [`FlagClient`], builds a pure-Rust `aws-lc-rs` + `webpki-roots`
    /// HTTP client, and loads any valid non-expired cache from disk.
    pub fn new(options: FlagClientOptions) -> Result<Self, FlagError> {
        let scope_hash = compute_scope_hash(
            &options.posthog_host,
            &options.posthog_key,
            &options.license_key,
        );
        let http = build_http_client(options.timeout)?;
        let mut initial = FlagState::default();

        if let Some(path) = options.cache_path.as_deref()
            && let Some(cached) = load_cache(path, &scope_hash)
        {
            initial.flags = cached.flags;
            initial.tier = cached.tier;
            initial.fetched_at_unix = cached.fetched_at_unix;
        }

        Ok(Self {
            options,
            scope_hash,
            http,
            generation: AtomicU64::new(0),
            state: Mutex::new(initial),
        })
    }

    /// Evaluates a standard PostHog feature flag from in-memory/cached state.
    /// Unseen flags always default to `false` (OFF).
    pub fn is_raw_flag_enabled(&self, flag_key: &str) -> bool {
        let guard = self.lock_state();
        guard.flags.get(flag_key).copied().unwrap_or(false)
    }

    /// Evaluates an opt-out kill-switch flag (`{product}.disable-{mechanism}`):
    /// unseen or `false` keeps the core mechanism enabled (`true`).
    pub fn is_mechanism_enabled(&self, disable_flag_key: &str) -> bool {
        !self.is_raw_flag_enabled(disable_flag_key)
    }

    /// Returns `true` when sidecar LLM synthesis is enabled (not killed by
    /// `agentic-assistant.disable-sidecar-llm`).
    pub fn sidecar_llm_enabled(&self) -> bool {
        self.is_mechanism_enabled(FLAG_DISABLE_SIDECAR_LLM)
    }

    /// Returns `true` when Stop-hook reminders are enabled (not killed by
    /// `agentic-assistant.disable-stop-nag`).
    pub fn stop_nag_enabled(&self) -> bool {
        self.is_mechanism_enabled(FLAG_DISABLE_STOP_NAG)
    }

    /// Returns `true` when `agentic-assistant.skill-distiller` is enabled.
    pub fn skill_distiller_enabled(&self) -> bool {
        self.is_raw_flag_enabled(FLAG_SKILL_DISTILLER)
    }

    /// Returns `true` when `agentic-assistant.team-oidc` is enabled.
    pub fn team_oidc_enabled(&self) -> bool {
        self.is_raw_flag_enabled(FLAG_TEAM_OIDC)
    }

    /// Resolves the effective license tier, honoring domain-based bypass for
    /// PenguinTech-controlled hosts and falling back to cached or `Free` tier.
    pub fn effective_tier(&self) -> LicenseTier {
        if let Some(host) = self.options.domain_host.as_deref()
            && is_bypass_domain(host)
        {
            return LicenseTier::Enterprise;
        }
        let guard = self.lock_state();
        guard.tier
    }

    /// Replaces in-memory flag state explicitly and bumps the cache generation
    /// so any concurrent in-flight network refresh does not clobber local overrides.
    pub fn override_state(&self, flags: HashMap<String, bool>, tier: LicenseTier) {
        let now = now_unix_seconds();
        let mut guard = self.lock_state();
        self.generation.fetch_add(1, Ordering::AcqRel);
        guard.flags = flags;
        guard.tier = tier;
        guard.fetched_at_unix = now;
        let snapshot = CachedFlagsFile {
            flags: guard.flags.clone(),
            tier: guard.tier,
            fetched_at_unix: guard.fetched_at_unix,
            scope_hash: self.scope_hash.clone(),
        };
        drop(guard);

        if let Some(path) = self.options.cache_path.as_deref()
            && let Err(err) = persist_cache(path, &snapshot)
        {
            tracing::warn!(error = %err, path = %path.display(), "failed to persist overridden flags cache");
        }
    }

    /// Fetches feature flags from PostHog `/decide?v=3` (and license tier when
    /// a license key is configured on a non-bypass domain) without holding any
    /// lock across `.await`. Gracefully degrades to cached state on failure.
    pub async fn refresh(&self, distinct_id: &str) -> RefreshOutcome {
        if self.options.posthog_key.trim().is_empty() && self.options.license_key.trim().is_empty()
        {
            return RefreshOutcome::Unconfigured;
        }

        let start_gen = self.generation.load(Ordering::Acquire);
        let mut fetched_flags: Option<HashMap<String, bool>> = None;
        let mut fetched_tier: Option<LicenseTier> = None;
        let mut had_network_attempt = false;
        let mut any_live_success = false;

        if !self.options.posthog_key.trim().is_empty() {
            had_network_attempt = true;
            match self.fetch_posthog_flags(distinct_id).await {
                Ok(flags) => {
                    fetched_flags = Some(flags);
                    any_live_success = true;
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        host = %self.options.posthog_host,
                        "PostHog flag refresh failed; preserving cached flags"
                    );
                }
            }
        }

        let bypass = self
            .options
            .domain_host
            .as_deref()
            .is_some_and(is_bypass_domain);
        if bypass {
            fetched_tier = Some(LicenseTier::Enterprise);
        } else if !self.options.license_key.trim().is_empty() {
            had_network_attempt = true;
            match self.fetch_license_tier().await {
                Ok(tier) => {
                    fetched_tier = Some(tier);
                    any_live_success = true;
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        host = %self.options.license_server_url,
                        "license server tier check failed; preserving cached tier"
                    );
                }
            }
        }

        if !any_live_success {
            return if had_network_attempt {
                RefreshOutcome::DegradedCached
            } else {
                RefreshOutcome::Unconfigured
            };
        }

        let now = now_unix_seconds();
        let snapshot = {
            let mut guard = self.lock_state();
            if self.generation.load(Ordering::Acquire) != start_gen {
                tracing::debug!("discarding stale flag refresh after concurrent mutation");
                return RefreshOutcome::DegradedCached;
            }
            if let Some(flags) = fetched_flags {
                guard.flags = flags;
            }
            if let Some(tier) = fetched_tier {
                guard.tier = tier;
            }
            guard.fetched_at_unix = now;
            self.generation.fetch_add(1, Ordering::AcqRel);
            CachedFlagsFile {
                flags: guard.flags.clone(),
                tier: guard.tier,
                fetched_at_unix: guard.fetched_at_unix,
                scope_hash: self.scope_hash.clone(),
            }
        };

        if let Some(path) = self.options.cache_path.as_deref()
            && let Err(err) = persist_cache(path, &snapshot)
        {
            tracing::warn!(error = %err, path = %path.display(), "failed to persist flags cache");
        }

        RefreshOutcome::Live
    }

    async fn fetch_posthog_flags(
        &self,
        distinct_id: &str,
    ) -> Result<HashMap<String, bool>, String> {
        let base = self.options.posthog_host.trim_end_matches('/');
        let url = format!("{base}/decide?v=3");
        let payload = PosthogDecideRequest {
            api_key: &self.options.posthog_key,
            distinct_id,
        };

        let response = self
            .http
            .post(url)
            .json(&payload)
            .send()
            .await
            .map_err(|err| format!("posthog request error: {err}"))?;

        if !response.status().is_success() {
            return Err(format!("posthog returned HTTP {}", response.status()));
        }

        let body: PosthogDecideResponse = response
            .json()
            .await
            .map_err(|err| format!("posthog decode error: {err}"))?;

        Ok(body
            .feature_flags
            .into_iter()
            .map(|(k, v)| (k, v.as_bool()))
            .collect())
    }

    async fn fetch_license_tier(&self) -> Result<LicenseTier, String> {
        let base = self.options.license_server_url.trim_end_matches('/');
        let url = format!("{base}/api/v2/validate");
        let payload = LicenseValidateRequest {
            product: &self.options.product_name,
        };

        let response = self
            .http
            .post(url)
            .bearer_auth(&self.options.license_key)
            .json(&payload)
            .send()
            .await
            .map_err(|err| format!("license request error: {err}"))?;

        if !response.status().is_success() {
            return Err(format!(
                "license server returned HTTP {}",
                response.status()
            ));
        }

        let body: LicenseValidateResponse = response
            .json()
            .await
            .map_err(|err| format!("license decode error: {err}"))?;

        Ok(LicenseTier::from_wire_str(&body.tier))
    }

    fn lock_state(&self) -> MutexGuard<'_, FlagState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[derive(Serialize)]
struct PosthogDecideRequest<'a> {
    api_key: &'a str,
    distinct_id: &'a str,
}

#[derive(Deserialize)]
struct PosthogDecideResponse {
    #[serde(default, rename = "featureFlags")]
    feature_flags: HashMap<String, FlagWireValue>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FlagWireValue {
    Bool(bool),
    Variant(String),
}

impl FlagWireValue {
    fn as_bool(&self) -> bool {
        match self {
            Self::Bool(enabled) => *enabled,
            Self::Variant(label) => !label.trim().is_empty() && label != "false",
        }
    }
}

#[derive(Serialize)]
struct LicenseValidateRequest<'a> {
    product: &'a str,
}

#[derive(Deserialize)]
struct LicenseValidateResponse {
    #[serde(default)]
    tier: String,
}

fn build_http_client(timeout: Duration) -> Result<reqwest::Client, reqwest::Error> {
    static CRYPTO_PROVIDER: OnceLock<()> = OnceLock::new();
    CRYPTO_PROVIDER.get_or_init(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });

    let root_store = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let tls_config = rustls::ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();

    reqwest::Client::builder()
        .use_preconfigured_tls(tls_config)
        .timeout(timeout)
        .build()
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn now_unix_seconds() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

fn compute_scope_hash(posthog_host: &str, posthog_key: &str, license_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(posthog_host.as_bytes());
    hasher.update(b":");
    hasher.update(posthog_key.as_bytes());
    hasher.update(b":");
    hasher.update(license_key.as_bytes());
    hex::encode(hasher.finalize())
}

fn load_cache(path: &Path, expected_scope_hash: &str) -> Option<CachedFlagsFile> {
    let raw = fs::read(path).ok()?;
    let cached: CachedFlagsFile = serde_json::from_slice(&raw).ok()?;
    if cached.scope_hash != expected_scope_hash {
        return None;
    }
    let age = now_unix_seconds().saturating_sub(cached.fetched_at_unix);
    if !(0..=MAX_CACHE_AGE_SECS).contains(&age) {
        return None;
    }
    Some(cached)
}

fn persist_cache(path: &Path, data: &CachedFlagsFile) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let raw = serde_json::to_vec_pretty(data)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;

    let tmp_path = unique_tmp_path(path);
    let mut tmp = File::create(&tmp_path)?;
    if let Err(err) = lock_down_permissions(&tmp) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = tmp.write_all(&raw) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = tmp.sync_all() {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    drop(tmp);

    fs::rename(&tmp_path, path)
}

#[cfg(unix)]
fn lock_down_permissions(file: &File) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn lock_down_permissions(_file: &File) -> std::io::Result<()> {
    Ok(())
}

fn unique_tmp_path(target: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!(".flags-cache-{pid}-{seq}.tmp"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[rstest]
    #[case("app.penguincloud.io", true)]
    #[case("beta.penguintech.cloud:8443", true)]
    #[case("dev.localhost.local", true)]
    #[case("penguincloud.io", true)]
    #[case("customer.example.com", false)]
    #[case("notpenguincloud.io", false)]
    #[case("", false)]
    fn domain_bypass_classification_is_exact(#[case] host: &str, #[case] expected_bypass: bool) {
        assert_eq!(is_bypass_domain(host), expected_bypass);
        assert_eq!(requires_license(host), !expected_bypass);
    }

    #[test]
    fn unseen_flags_default_kill_switches_on_and_features_off() {
        let client = FlagClient::new(FlagClientOptions {
            cache_path: None,
            ..Default::default()
        })
        .unwrap();

        assert!(client.sidecar_llm_enabled());
        assert!(client.stop_nag_enabled());
        assert!(!client.skill_distiller_enabled());
        assert!(!client.team_oidc_enabled());
        assert_eq!(client.effective_tier(), LicenseTier::Free);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refresh_persists_flags_and_degrades_to_disk_cache_when_server_unreachable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = MockServer::builder().listener(listener).start().await;
        Mock::given(method("POST"))
            .and(path("/decide"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "featureFlags": {
                    "agentic-assistant.disable-sidecar-llm": true,
                    "agentic-assistant.disable-stop-nag": false,
                    "agentic-assistant.skill-distiller": true,
                    "agentic-assistant.team-oidc": true
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2/validate"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "tier": "enterprise"
            })))
            .mount(&server)
            .await;

        let temp = TempDir::new().unwrap();
        let cache_path = temp.path().join("flags.json");
        let opts = FlagClientOptions {
            posthog_key: "phc_test_key".to_string(),
            posthog_host: server.uri(),
            license_key: "PENG-TEST-TEST-TEST-TEST-ABCD".to_string(),
            license_server_url: server.uri(),
            cache_path: Some(cache_path.clone()),
            ..Default::default()
        };

        let live_client = FlagClient::new(opts.clone()).unwrap();
        assert_eq!(
            live_client.refresh("user-uuid-1").await,
            RefreshOutcome::Live
        );
        assert!(!live_client.sidecar_llm_enabled());
        assert!(live_client.stop_nag_enabled());
        assert!(live_client.skill_distiller_enabled());
        assert!(live_client.team_oidc_enabled());
        assert_eq!(live_client.effective_tier(), LicenseTier::Enterprise);
        assert!(cache_path.exists());

        // Shut down the dedicated BareMockServer listener cleanly, then verify a
        // cold client reloads flags from disk and degrades gracefully.
        drop(server);
        for _ in 0..40 {
            if std::net::TcpStream::connect(addr).is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let cold_client = FlagClient::new(opts).unwrap();
        assert_eq!(
            cold_client.refresh("user-uuid-1").await,
            RefreshOutcome::DegradedCached
        );
        assert!(!cold_client.sidecar_llm_enabled());
        assert!(cold_client.skill_distiller_enabled());
        assert!(cold_client.team_oidc_enabled());
        assert_eq!(cold_client.effective_tier(), LicenseTier::Enterprise);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bypass_domain_grants_enterprise_tier_even_when_license_server_unreachable() {
        let temp = TempDir::new().unwrap();
        let client = FlagClient::new(FlagClientOptions {
            posthog_key: "phc_test_key".to_string(),
            posthog_host: "http://127.0.0.1:9".to_string(),
            license_key: "PENG-TEST-TEST-TEST-TEST-ABCD".to_string(),
            license_server_url: "http://127.0.0.1:9".to_string(),
            domain_host: Some("aa.penguincloud.io".to_string()),
            cache_path: Some(temp.path().join("flags.json")),
            timeout: Duration::from_millis(250),
            ..Default::default()
        })
        .unwrap();

        assert_eq!(
            client.refresh("user-uuid-2").await,
            RefreshOutcome::DegradedCached
        );
        assert_eq!(client.effective_tier(), LicenseTier::Enterprise);
    }

    #[test]
    fn expired_cache_file_is_ignored_safely() {
        let temp = TempDir::new().unwrap();
        let cache_path = temp.path().join("flags.json");
        let opts = FlagClientOptions {
            posthog_key: "phc_test".to_string(),
            posthog_host: "https://license.penguintech.io".to_string(),
            cache_path: Some(cache_path.clone()),
            ..Default::default()
        };
        let scope_hash = compute_scope_hash(&opts.posthog_host, &opts.posthog_key, "");
        let expired = CachedFlagsFile {
            flags: HashMap::from([(FLAG_SKILL_DISTILLER.to_string(), true)]),
            tier: LicenseTier::Enterprise,
            fetched_at_unix: now_unix_seconds() - MAX_CACHE_AGE_SECS - 120,
            scope_hash,
        };
        persist_cache(&cache_path, &expired).unwrap();

        let client = FlagClient::new(opts).unwrap();
        assert!(!client.skill_distiller_enabled());
        assert_eq!(client.effective_tier(), LicenseTier::Free);
    }
}
