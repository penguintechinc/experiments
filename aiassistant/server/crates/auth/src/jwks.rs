//! Generation-counted, TOCTOU-safe OIDC Discovery and JWKS key cache using
//! `reqwest` (`rustls-no-provider` + `aws-lc-rs` + `webpki-roots`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

use jsonwebtoken::jwk::{AlgorithmParameters, Jwk, JwkSet};
use jsonwebtoken::{Algorithm, DecodingKey};
use metrics::counter;
use serde::Deserialize;

use crate::error::AuthError;

/// Default HTTP timeout applied to OIDC discovery and JWKS fetches.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

/// Cached decoding key and allowed asymmetric algorithms for one JWK entry.
#[derive(Clone)]
pub struct CachedJwk {
    /// JWK key identifier (`kid`).
    pub kid: Option<String>,
    /// Decoded verification key ready for `jsonwebtoken::decode`.
    pub decoding_key: DecodingKey,
    /// Asymmetric signing algorithms permitted for this JWK.
    pub algorithms: Vec<Algorithm>,
}

impl std::fmt::Debug for CachedJwk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedJwk")
            .field("kid", &self.kid)
            .field("algorithms", &self.algorithms)
            .finish()
    }
}

#[derive(Debug, Default)]
struct JwksState {
    jwks_uri: Option<String>,
    by_kid: HashMap<String, CachedJwk>,
    fallback_keys: Vec<CachedJwk>,
    last_refresh_unix: i64,
}

#[derive(Debug, Deserialize)]
struct OidcDiscoveryDoc {
    issuer: String,
    jwks_uri: String,
}

/// Thread-safe, generation-checked OIDC JWKS cache that never holds locks across `.await`.
pub struct JwksCache {
    issuer_url: String,
    http: reqwest::Client,
    generation: AtomicU64,
    state: RwLock<JwksState>,
}

impl std::fmt::Debug for JwksCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwksCache")
            .field("issuer_url", &self.issuer_url)
            .field("generation", &self.generation.load(Ordering::Relaxed))
            .finish()
    }
}

impl JwksCache {
    /// Creates a new unseeded [`JwksCache`] configured for `issuer_url` using
    /// pure-Rust `aws-lc-rs` + `webpki-roots` TLS.
    pub fn new(issuer_url: impl Into<String>) -> Result<Self, AuthError> {
        let issuer = issuer_url.into().trim().trim_end_matches('/').to_string();
        if issuer.is_empty() {
            return Err(AuthError::Config(
                "oidc issuer_url must not be empty".to_string(),
            ));
        }
        let parsed = url::Url::parse(&issuer)
            .map_err(|err| AuthError::Config(format!("invalid oidc issuer_url: {err}")))?;
        if parsed.scheme() != "https" && parsed.scheme() != "http" {
            return Err(AuthError::Config(format!(
                "unsupported oidc issuer_url scheme {:?}",
                parsed.scheme()
            )));
        }

        let http = build_rustls_client(DISCOVERY_TIMEOUT)?;
        Ok(Self {
            issuer_url: issuer,
            http,
            generation: AtomicU64::new(0),
            state: RwLock::new(JwksState::default()),
        })
    }

    /// Returns the normalized OIDC issuer URL.
    pub fn issuer_url(&self) -> &str {
        &self.issuer_url
    }

    /// Returns the current monotonic cache generation counter.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Seeds the cache at server startup by fetching `.well-known/openid-configuration`
    /// and loading the initial JWKS key set without holding any lock across `.await`.
    #[tracing::instrument(name = "aa_auth.jwks_seed", skip(self))]
    pub async fn seed(&self) -> Result<(), AuthError> {
        self.refresh_internal(true).await
    }

    /// Refreshes the cached JWKS key set from the discovered `jwks_uri`.
    /// Discards fetched keys if a concurrent [`Self::invalidate`] bumped the generation.
    #[tracing::instrument(name = "aa_auth.jwks_refresh", skip(self))]
    pub async fn refresh(&self) -> Result<(), AuthError> {
        self.refresh_internal(false).await
    }

    /// Clears cached keys and bumps the generation counter so any in-flight
    /// HTTP refresh cannot re-populate revoked or stale signing keys.
    pub fn invalidate(&self) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.generation.fetch_add(1, Ordering::AcqRel);
        guard.by_kid.clear();
        guard.fallback_keys.clear();
        guard.jwks_uri = None;
        counter!("aa_auth_jwks_invalidations_total").increment(1);
    }

    /// Synchronously looks up a cached JWK by `kid` (or returns the first fallback key
    /// when `kid` is absent in the token header).
    pub fn lookup_sync(&self, kid: Option<&str>) -> Option<CachedJwk> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match kid {
            Some(k) => guard.by_kid.get(k).cloned(),
            None => guard
                .fallback_keys
                .first()
                .or_else(|| guard.by_kid.values().next())
                .cloned(),
        }
    }

    /// Resolves a JWK by `kid`, performing an asynchronous JWKS reload on cache
    /// miss without holding locks across `.await` and failing loudly if still absent.
    #[tracing::instrument(name = "aa_auth.get_or_reload_key", skip(self))]
    pub async fn get_or_reload_key(&self, kid: Option<&str>) -> Result<CachedJwk, AuthError> {
        if let Some(found) = self.lookup_sync(kid) {
            return Ok(found);
        }

        counter!("aa_auth_jwks_cache_miss_total").increment(1);
        self.refresh().await?;

        self.lookup_sync(kid)
            .ok_or_else(|| AuthError::UnknownKeyId(kid.unwrap_or("<none>").to_string()))
    }

    async fn refresh_internal(&self, force_discovery: bool) -> Result<(), AuthError> {
        let start_gen = self.generation.load(Ordering::Acquire);
        let cached_uri = {
            let guard = self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.jwks_uri.clone()
        };

        let jwks_uri = match cached_uri {
            Some(uri) if !force_discovery => uri,
            _ => self.fetch_discovery_jwks_uri().await?,
        };

        let jwk_set = self.fetch_jwk_set(&jwks_uri).await?;
        let (by_kid, fallback_keys) = parse_jwk_set(&jwk_set);
        if by_kid.is_empty() && fallback_keys.is_empty() {
            return Err(AuthError::Discovery(
                "JWKS endpoint returned zero usable asymmetric signing keys".to_string(),
            ));
        }

        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.generation.load(Ordering::Acquire) != start_gen {
            tracing::debug!("discarding stale JWKS refresh after concurrent invalidation");
            return Ok(());
        }
        guard.jwks_uri = Some(jwks_uri);
        guard.by_kid = by_kid;
        guard.fallback_keys = fallback_keys;
        guard.last_refresh_unix = now;
        self.generation.fetch_add(1, Ordering::AcqRel);
        counter!("aa_auth_jwks_refresh_total").increment(1);
        Ok(())
    }

    async fn fetch_discovery_jwks_uri(&self) -> Result<String, AuthError> {
        let discovery_url = format!("{}/.well-known/openid-configuration", self.issuer_url);
        let resp =
            self.http.get(&discovery_url).send().await.map_err(|err| {
                AuthError::Discovery(format!("GET {discovery_url} failed: {err}"))
            })?;

        if !resp.status().is_success() {
            return Err(AuthError::Discovery(format!(
                "OIDC discovery {discovery_url} returned HTTP {}",
                resp.status()
            )));
        }

        let doc: OidcDiscoveryDoc = resp
            .json()
            .await
            .map_err(|err| AuthError::Discovery(format!("invalid OIDC discovery JSON: {err}")))?;

        let doc_issuer = doc.issuer.trim().trim_end_matches('/');
        if doc_issuer != self.issuer_url {
            return Err(AuthError::Discovery(format!(
                "OIDC discovery issuer mismatch: expected {:?}, got {:?}",
                self.issuer_url, doc.issuer
            )));
        }

        let jwks_uri = doc.jwks_uri.trim().to_string();
        if jwks_uri.is_empty() {
            return Err(AuthError::Discovery(
                "OIDC discovery document missing jwks_uri".to_string(),
            ));
        }
        Ok(jwks_uri)
    }

    async fn fetch_jwk_set(&self, jwks_uri: &str) -> Result<JwkSet, AuthError> {
        let resp = self
            .http
            .get(jwks_uri)
            .send()
            .await
            .map_err(|err| AuthError::Discovery(format!("GET {jwks_uri} failed: {err}")))?;

        if !resp.status().is_success() {
            return Err(AuthError::Discovery(format!(
                "JWKS endpoint {jwks_uri} returned HTTP {}",
                resp.status()
            )));
        }

        resp.json::<JwkSet>()
            .await
            .map_err(|err| AuthError::Discovery(format!("invalid JWKS JSON: {err}")))
    }
}

fn parse_jwk_set(jwk_set: &JwkSet) -> (HashMap<String, CachedJwk>, Vec<CachedJwk>) {
    let mut by_kid = HashMap::new();
    let mut fallback = Vec::new();

    for jwk in &jwk_set.keys {
        if let Some(cached) = convert_jwk(jwk) {
            if let Some(ref kid) = cached.kid {
                by_kid.insert(kid.clone(), cached);
            } else {
                fallback.push(cached);
            }
        }
    }

    (by_kid, fallback)
}

fn convert_jwk(jwk: &Jwk) -> Option<CachedJwk> {
    if let Some(ref key_use) = jwk.common.public_key_use
        && matches!(key_use, jsonwebtoken::jwk::PublicKeyUse::Encryption)
    {
        return None;
    }

    let algorithms = allowed_algorithms_for_jwk(jwk);
    if algorithms.is_empty() {
        return None;
    }

    let decoding_key = match DecodingKey::from_jwk(jwk) {
        Ok(k) => k,
        Err(err) => {
            tracing::warn!(
                kid = ?jwk.common.key_id,
                error = %err,
                "skipping invalid JWK entry"
            );
            return None;
        }
    };

    Some(CachedJwk {
        kid: jwk.common.key_id.clone(),
        decoding_key,
        algorithms,
    })
}

fn allowed_algorithms_for_jwk(jwk: &Jwk) -> Vec<Algorithm> {
    if let Some(key_alg) = jwk.common.key_algorithm {
        let mapped = match key_alg {
            jsonwebtoken::jwk::KeyAlgorithm::ES256 => Some(Algorithm::ES256),
            jsonwebtoken::jwk::KeyAlgorithm::ES384 => Some(Algorithm::ES384),
            jsonwebtoken::jwk::KeyAlgorithm::RS256 => Some(Algorithm::RS256),
            jsonwebtoken::jwk::KeyAlgorithm::RS384 => Some(Algorithm::RS384),
            jsonwebtoken::jwk::KeyAlgorithm::RS512 => Some(Algorithm::RS512),
            jsonwebtoken::jwk::KeyAlgorithm::PS256 => Some(Algorithm::PS256),
            jsonwebtoken::jwk::KeyAlgorithm::PS384 => Some(Algorithm::PS384),
            jsonwebtoken::jwk::KeyAlgorithm::PS512 => Some(Algorithm::PS512),
            jsonwebtoken::jwk::KeyAlgorithm::EdDSA => Some(Algorithm::EdDSA),
            _ => None,
        };
        if let Some(alg) = mapped {
            return vec![alg];
        }
    }

    match &jwk.algorithm {
        AlgorithmParameters::EllipticCurve(_) => vec![Algorithm::ES256, Algorithm::ES384],
        AlgorithmParameters::RSA(_) => vec![
            Algorithm::RS256,
            Algorithm::RS384,
            Algorithm::RS512,
            Algorithm::PS256,
            Algorithm::PS384,
            Algorithm::PS512,
        ],
        AlgorithmParameters::OctetKeyPair(_) => vec![Algorithm::EdDSA],
        // Disallow symmetric `oct` HMAC keys and unknown key families for OIDC JWKS.
        AlgorithmParameters::OctetKey(_) | AlgorithmParameters::Other(_) | _ => Vec::new(),
    }
}

fn build_rustls_client(timeout: Duration) -> Result<reqwest::Client, AuthError> {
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
        .map_err(|err| AuthError::Discovery(format!("failed to build OIDC HTTP client: {err}")))
}
