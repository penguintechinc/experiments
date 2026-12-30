//! JWT authentication, OIDC JWKS verification, scope/tenant enforcement,
//! attenuated token minting, and OS-specific session-token persistence (`keyring`
//! on Linux/Windows; `XChaCha20-Poly1305` `0600` files on macOS) for `aia edge`.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use aa_protocol::config::{AuthConfig, AuthMode};
pub use aa_protocol::secrets::{KEYRING_EDGE_JWT_USER, KEYRING_OIDC_USER, KEYRING_SERVICE};
use aa_protocol::secrets::{
    KeychainStore, OsKeychainStore, SecretBackendPolicy, SecretStoreError,
    default_keyring_chunk_limit, delete_chunked_secret, ensure_no_keyring_policy_conflict,
    load_chunked_secret, load_encrypted_blob as load_protocol_encrypted_blob,
    remove_file_if_exists, resolve_secret_backend_policy,
    save_encrypted_blob as save_protocol_encrypted_blob, store_chunked_secret,
};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::jwk::{AlgorithmParameters, Jwk, JwkSet, PublicKeyUse};
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, decode_header, encode,
};
use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::dto::{MintEdgeTokenRequest, MintEdgeTokenResponse};
use crate::error::EdgeError;
use crate::paths::{
    ENV_EDGE_JWT, resolve_edge_jwt_fallback_path, resolve_oidc_token_fallback_path,
};
use crate::tls::ensure_rustls_crypto_provider;

/// Default local tenant public UUID matching `aa-db::DEFAULT_TENANT_PUBLIC_ID`.
pub const DEFAULT_TENANT_PUBLIC_ID: &str = "00000000-0000-4000-8000-000000000001";

/// Issuer claim for `aia edge` local-mode ES256 session JWTs.
pub const LOCAL_JWT_ISSUER: &str = "aa-edge-local";

/// Audience claim for `aia edge` local-mode ES256 session JWTs.
pub const LOCAL_JWT_AUDIENCE: &str = "aa-edge";

/// Default local-mode JWT lifetime in seconds (1 hour).
pub const DEFAULT_JWT_TTL_SECS: i64 = 3_600;

/// Maximum local-mode JWT lifetime in seconds (24 hours).
pub const MAX_JWT_TTL_SECS: i64 = 86_400;

/// Minimum local-mode JWT lifetime in seconds (1 minute).
pub const MIN_JWT_TTL_SECS: i64 = 60;

/// OIDC scope granting read access to assistant resources.
pub const SCOPE_ASSISTANT_READ: &str = "assistant:read";

/// OIDC scope granting write access to assistant resources.
pub const SCOPE_ASSISTANT_WRITE: &str = "assistant:write";

/// OIDC scope granting administrative write access to rules and attenuated token minting.
pub const SCOPE_RULES_ADMIN: &str = "rules:admin";

const OIDC_ENC_FILE_MAGIC: &[u8; 8] = b"AATOKv1\0";
const EDGE_ENC_FILE_MAGIC: &[u8; 8] = b"AAEDGv1\0";
const DEFAULT_CLOCK_SKEW_LEEWAY_SECS: u64 = 30;
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum StringOrVec {
    One(String),
    Many(Vec<String>),
}

impl StringOrVec {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(s) => vec![s],
            Self::Many(v) => v,
        }
    }
}

/// Canonical JWT claims validated on every `aia edge` connection and minted in local mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeJwtClaims {
    /// Subject (`sub`) claim identifying the user or sandbox workload.
    pub sub: String,
    /// Issuer (`iss`) claim.
    pub iss: String,
    /// Audience (`aud`) claim.
    aud: StringOrVec,
    /// Issued-at (`iat`) Unix timestamp in seconds.
    pub iat: i64,
    /// Expiration (`exp`) Unix timestamp in seconds.
    pub exp: i64,
    /// Optional not-before (`nbf`) Unix timestamp in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nbf: Option<i64>,
    /// Optional token ID (`jti`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
    /// Mandatory tenant public UUID (`tenant` claim).
    pub tenant: Option<String>,
    /// Team identifiers (`teams` claim).
    #[serde(skip_serializing_if = "Option::is_none")]
    teams: Option<StringOrVec>,
    /// Space-delimited or list OIDC `scope` claim.
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<StringOrVec>,
    /// Optional Azure/Okta `scp` claim.
    #[serde(skip_serializing_if = "Option::is_none")]
    scp: Option<StringOrVec>,
    /// Display/audit-only roles claim (never used for authorization decisions).
    #[serde(skip_serializing_if = "Option::is_none")]
    roles: Option<Vec<String>>,
}

/// Verified caller identity attached to every authenticated `aia edge` request/WebSocket session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeIdentity {
    /// Active authentication mode (`Local` or `Oidc`).
    pub auth_mode: AuthMode,
    /// Mandatory tenant UUID enforced on every request context.
    pub tenant_public_id: Uuid,
    /// Verified JWT `sub` claim (never trusted from caller payload).
    pub subject: String,
    /// Team identifiers asserted by the token.
    pub teams: Vec<String>,
    /// Normalized OIDC scopes (`resource:action`) governing all authorization checks.
    pub scopes: BTreeSet<String>,
    /// Display/audit-only roles (never used for authz).
    pub audit_roles: Vec<String>,
    /// Token expiration Unix timestamp (seconds).
    pub exp: i64,
}

impl EdgeIdentity {
    /// Returns `true` when `scopes` permits `required` (`resource:action`),
    /// supporting `*:admin`, `*:action`, and `{resource}:admin` wildcards.
    pub fn has_scope(&self, required: &str) -> bool {
        if self.scopes.contains(required) || self.scopes.contains("*:admin") {
            return true;
        }
        if let Some((resource, action)) = required.split_once(':') {
            let wildcard_action = format!("*:{action}");
            let resource_admin = format!("{resource}:admin");
            return self.scopes.contains(&wildcard_action) || self.scopes.contains(&resource_admin);
        }
        false
    }

    /// Fails loudly with [`EdgeError::Forbidden`] if `required` scope is missing.
    pub fn require_scope(&self, required: &str) -> Result<(), EdgeError> {
        if self.has_scope(required) {
            Ok(())
        } else {
            Err(EdgeError::Forbidden(format!(
                "missing required scope `{required}`"
            )))
        }
    }

    /// Verifies that an optional request-supplied `tenant_id` matches this token's `tenant` claim.
    pub fn verify_tenant_match(&self, requested_tenant: Option<&str>) -> Result<(), EdgeError> {
        let Some(raw) = requested_tenant.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        let parsed = Uuid::parse_str(raw).map_err(|_| {
            EdgeError::Forbidden(format!("request tenant_id {raw:?} is not a valid UUID"))
        })?;
        if parsed != self.tenant_public_id {
            return Err(EdgeError::Forbidden(format!(
                "request tenant {parsed} does not match token tenant {}",
                self.tenant_public_id
            )));
        }
        Ok(())
    }

    /// Returns `true` if the token has expired at `now_unix` seconds.
    pub fn is_expired(&self, now_unix: i64) -> bool {
        self.exp <= now_unix
    }
}

#[derive(Clone)]
struct LocalSigner {
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
    kid: String,
}

impl std::fmt::Debug for LocalSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalSigner")
            .field("kid", &self.kid)
            .finish()
    }
}

#[derive(Clone)]
enum AuthBackend {
    Local(LocalSigner),
    Oidc(Arc<EdgeJwksCache>),
}

impl std::fmt::Debug for AuthBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(signer) => f.debug_tuple("Local").field(signer).finish(),
            Self::Oidc(jwks) => f.debug_tuple("Oidc").field(jwks).finish(),
        }
    }
}

/// Pure-Rust JWT authenticator supporting ephemeral in-memory ES256 session keys in
/// [`AuthMode::Local`] and OIDC JWKS verification in [`AuthMode::Oidc`].
#[derive(Clone, Debug)]
pub struct EdgeJwtAuthenticator {
    config: AuthConfig,
    backend: AuthBackend,
}

impl EdgeJwtAuthenticator {
    /// Constructs an [`EdgeJwtAuthenticator`] from [`AuthConfig`].
    pub fn new(config: AuthConfig) -> Result<Self, EdgeError> {
        ensure_rustls_crypto_provider();
        let backend = match config.mode {
            AuthMode::Local => AuthBackend::Local(generate_ephemeral_es256_signer()?),
            AuthMode::Oidc => {
                let issuer = config
                    .issuer_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        EdgeError::Unauthorized(
                            "auth.mode=\"oidc\" requires non-empty issuer_url".to_string(),
                        )
                    })?;
                let aud = config
                    .audience
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        EdgeError::Unauthorized(
                            "auth.mode=\"oidc\" requires non-empty audience".to_string(),
                        )
                    })?;
                let cid = config
                    .client_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        EdgeError::Unauthorized(
                            "auth.mode=\"oidc\" requires non-empty client_id".to_string(),
                        )
                    })?;
                let _ = (aud, cid);
                AuthBackend::Oidc(Arc::new(EdgeJwksCache::new(issuer)?))
            }
        };
        Ok(Self { config, backend })
    }

    /// Seeds the OIDC JWKS cache when running in [`AuthMode::Oidc`].
    pub async fn seed(&self) -> Result<(), EdgeError> {
        if let AuthBackend::Oidc(ref jwks) = self.backend {
            jwks.seed().await?;
        }
        Ok(())
    }

    /// Returns the active [`AuthMode`].
    pub const fn mode(&self) -> AuthMode {
        self.config.mode
    }

    /// Authenticates an incoming bearer JWT string, returning [`EdgeIdentity`] or failing loudly.
    pub async fn authenticate_token(&self, token: &str) -> Result<EdgeIdentity, EdgeError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(EdgeError::Unauthorized(
                "missing bearer JWT token".to_string(),
            ));
        }

        let header = decode_header(trimmed)
            .map_err(|err| EdgeError::Unauthorized(format!("malformed JWT header: {err}")))?;

        match &self.backend {
            AuthBackend::Local(signer) => {
                if header.alg != Algorithm::ES256 {
                    return Err(EdgeError::Unauthorized(format!(
                        "unsupported JWT algorithm {:?}; expected ES256",
                        header.alg
                    )));
                }
                let mut validation = Validation::new(Algorithm::ES256);
                validation.set_issuer(&[LOCAL_JWT_ISSUER]);
                validation.set_audience(&[LOCAL_JWT_AUDIENCE]);
                validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
                validation.validate_exp = true;
                validation.validate_nbf = true;
                validation.leeway = DEFAULT_CLOCK_SKEW_LEEWAY_SECS;

                let token_data =
                    decode::<EdgeJwtClaims>(trimmed, &signer.decoding_key, &validation).map_err(
                        |err| EdgeError::Unauthorized(format!("JWT validation failed: {err}")),
                    )?;
                claims_to_identity(AuthMode::Local, token_data.claims)
            }
            AuthBackend::Oidc(jwks) => {
                let issuer = self
                    .config
                    .issuer_url
                    .as_deref()
                    .map(|s| s.trim().trim_end_matches('/'))
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| EdgeError::Unauthorized("missing issuer_url".to_string()))?;
                let audience = self
                    .config
                    .audience
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| EdgeError::Unauthorized("missing audience".to_string()))?;

                let jwk = jwks.get_or_reload_key(header.kid.as_deref()).await?;
                if !jwk.algorithms.contains(&header.alg) {
                    return Err(EdgeError::Unauthorized(format!(
                        "JWT algorithm {:?} not permitted by JWK",
                        header.alg
                    )));
                }

                let mut validation = Validation::new(jwk.algorithms[0]);
                validation.algorithms = jwk.algorithms.clone();
                validation.set_issuer(&[issuer, &format!("{issuer}/")]);
                validation.set_audience(&[audience]);
                validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
                validation.validate_exp = true;
                validation.validate_nbf = true;
                validation.leeway = DEFAULT_CLOCK_SKEW_LEEWAY_SECS;

                let token_data = decode::<EdgeJwtClaims>(trimmed, &jwk.decoding_key, &validation)
                    .map_err(|err| {
                    EdgeError::Unauthorized(format!("JWT validation failed: {err}"))
                })?;
                claims_to_identity(AuthMode::Oidc, token_data.claims)
            }
        }
    }

    /// Mints a signed ES256 local-mode JWT. Fails with [`EdgeError::Forbidden`] in OIDC mode.
    pub fn mint_local_token(
        &self,
        subject: &str,
        tenant: Uuid,
        teams: Vec<String>,
        scopes: Vec<String>,
        roles: Vec<String>,
        ttl_secs: i64,
    ) -> Result<(String, i64), EdgeError> {
        let AuthBackend::Local(ref signer) = self.backend else {
            return Err(EdgeError::Forbidden(
                "local edge token minting is disabled in auth.mode=\"oidc\"".to_string(),
            ));
        };

        let clean_sub = subject.trim();
        if clean_sub.is_empty() {
            return Err(EdgeError::InvalidRequest(
                "JWT subject must not be empty".to_string(),
            ));
        }
        if !(MIN_JWT_TTL_SECS..=MAX_JWT_TTL_SECS).contains(&ttl_secs) {
            return Err(EdgeError::InvalidRequest(format!(
                "ttl_secs must be between {MIN_JWT_TTL_SECS} and {MAX_JWT_TTL_SECS}"
            )));
        }

        let clean_scopes: Vec<String> = scopes
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if clean_scopes.is_empty() {
            return Err(EdgeError::InvalidRequest(
                "scopes must not be empty".to_string(),
            ));
        }

        let now = OffsetDateTime::now_utc().unix_timestamp();
        let exp = now.saturating_add(ttl_secs);
        let claims = EdgeJwtClaims {
            sub: clean_sub.to_string(),
            iss: LOCAL_JWT_ISSUER.to_string(),
            aud: StringOrVec::One(LOCAL_JWT_AUDIENCE.to_string()),
            iat: now,
            exp,
            nbf: Some(now),
            jti: Some(Uuid::new_v4().to_string()),
            tenant: Some(tenant.to_string()),
            teams: if teams.is_empty() {
                None
            } else {
                Some(StringOrVec::Many(teams))
            },
            scope: Some(StringOrVec::One(clean_scopes.join(" "))),
            scp: None,
            roles: if roles.is_empty() { None } else { Some(roles) },
        };

        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(signer.kid.clone());
        let token = encode(&header, &claims, &signer.encoding_key)
            .map_err(|err| EdgeError::Tls(format!("failed signing edge session JWT: {err}")))?;
        Ok((token, exp))
    }

    /// Mints an attenuated local-mode JWT for a sub-agent or sandbox workload.
    ///
    /// Enforces `rules:admin` on `caller`, prevents any scope or team expansion beyond
    /// what `caller` holds, and binds `tenant` strictly to `caller.tenant_public_id`.
    pub fn mint_attenuated_token(
        &self,
        caller: &EdgeIdentity,
        req: &MintEdgeTokenRequest,
    ) -> Result<MintEdgeTokenResponse, EdgeError> {
        caller.require_scope(SCOPE_RULES_ADMIN)?;

        if req.scopes.is_empty() {
            return Err(EdgeError::InvalidRequest(
                "scopes must not be empty when minting an attenuated token".to_string(),
            ));
        }

        let mut granted_scopes = Vec::with_capacity(req.scopes.len());
        for raw_scope in &req.scopes {
            let scope = raw_scope.trim();
            if scope.is_empty() {
                continue;
            }
            if !caller.has_scope(scope) {
                return Err(EdgeError::Forbidden(format!(
                    "cannot mint attenuated token with unheld scope `{scope}`"
                )));
            }
            if !granted_scopes.iter().any(|existing| existing == scope) {
                granted_scopes.push(scope.to_string());
            }
        }
        if granted_scopes.is_empty() {
            return Err(EdgeError::InvalidRequest(
                "scopes must contain at least one valid scope".to_string(),
            ));
        }

        let teams = if req.teams.is_empty() {
            caller.teams.clone()
        } else {
            let mut validated_teams = Vec::with_capacity(req.teams.len());
            for raw_team in &req.teams {
                let team = raw_team.trim();
                if team.is_empty() {
                    continue;
                }
                if !caller.teams.iter().any(|held| held == team) {
                    return Err(EdgeError::Forbidden(format!(
                        "cannot mint attenuated token for unheld team `{team}`"
                    )));
                }
                validated_teams.push(team.to_string());
            }
            validated_teams
        };

        let subject = req
            .subject
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&caller.subject)
            .to_string();

        let ttl_secs = req.ttl_secs.unwrap_or(DEFAULT_JWT_TTL_SECS);
        let (token, exp) = self.mint_local_token(
            &subject,
            caller.tenant_public_id,
            teams,
            granted_scopes.clone(),
            Vec::new(),
            ttl_secs,
        )?;

        Ok(MintEdgeTokenResponse {
            ok: true,
            token,
            subject,
            tenant_id: caller.tenant_public_id.to_string(),
            scopes: granted_scopes,
            expires_at_unix: exp,
        })
    }
}

fn generate_ephemeral_es256_signer() -> Result<LocalSigner, EdgeError> {
    let kp = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|err| EdgeError::Tls(format!("failed generating ephemeral ES256 key: {err}")))?;
    let der = Zeroizing::new(kp.serialize_der());
    let encoding_key = EncodingKey::from_ec_der(&der);

    let raw_pub = kp.public_key_raw();
    if raw_pub.len() != 65 || raw_pub[0] != 0x04 {
        return Err(EdgeError::Tls(
            "unexpected uncompressed EC P-256 public key layout".to_string(),
        ));
    }
    let x = URL_SAFE_NO_PAD.encode(&raw_pub[1..33]);
    let y = URL_SAFE_NO_PAD.encode(&raw_pub[33..65]);
    let decoding_key = DecodingKey::from_ec_components(&x, &y)
        .map_err(|err| EdgeError::Tls(format!("failed building ES256 decoding key: {err}")))?;
    let kid = Uuid::new_v4().to_string();

    Ok(LocalSigner {
        encoding_key,
        decoding_key,
        kid,
    })
}

fn claims_to_identity(
    auth_mode: AuthMode,
    claims: EdgeJwtClaims,
) -> Result<EdgeIdentity, EdgeError> {
    let subject = claims.sub.trim().to_string();
    if subject.is_empty() {
        return Err(EdgeError::Unauthorized(
            "JWT sub claim must not be empty".to_string(),
        ));
    }

    let tenant_raw = claims
        .tenant
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| EdgeError::Unauthorized("missing mandatory tenant claim".to_string()))?;

    let tenant_public_id = Uuid::parse_str(tenant_raw).map_err(|_| {
        EdgeError::Unauthorized(format!(
            "mandatory tenant claim {tenant_raw:?} is not a valid UUID"
        ))
    })?;

    let teams: Vec<String> = claims
        .teams
        .map(StringOrVec::into_vec)
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let mut scopes = BTreeSet::new();
    for claim in [claims.scope, claims.scp].into_iter().flatten() {
        for item in claim.into_vec() {
            for part in item.split_whitespace() {
                let s = part.trim();
                if !s.is_empty() {
                    scopes.insert(s.to_string());
                }
            }
        }
    }

    Ok(EdgeIdentity {
        auth_mode,
        tenant_public_id,
        subject,
        teams,
        scopes,
        audit_roles: claims.roles.unwrap_or_default(),
        exp: claims.exp,
    })
}

/// Encrypted local edge session JWT bundle zeroized on drop.
#[derive(Debug, Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop, PartialEq, Eq)]
pub struct EdgeSessionJwtBundle {
    /// Signed session JWT string.
    pub token: String,
    /// Expiration timestamp in Unix seconds.
    pub expires_at_unix: i64,
}

#[derive(Debug, Clone, Deserialize, Zeroize, ZeroizeOnDrop)]
struct StoredOidcTokenSubset {
    access_token: String,
    #[serde(default)]
    expires_at_unix: i64,
}

fn map_secret_auth_err(err: SecretStoreError) -> EdgeError {
    match err {
        SecretStoreError::Io(io_err) => EdgeError::Io(io_err),
        other => EdgeError::Unauthorized(other.to_string()),
    }
}

/// Persists the local `aia edge` session JWT according to OS policy:
/// OS keychain (`edge-jwt`) on Linux/Windows (failing loudly when unavailable), or
/// `XChaCha20-Poly1305` `0600` file (`fallback_path`) on macOS or when `AA_NO_KEYRING=1`.
pub fn save_edge_session_jwt(
    jwt: &str,
    expires_at_unix: i64,
    fallback_path: &Path,
) -> Result<(), EdgeError> {
    ensure_no_keyring_policy_conflict().map_err(map_secret_auth_err)?;
    let policy = resolve_secret_backend_policy();
    save_edge_session_jwt_with_store(
        jwt,
        expires_at_unix,
        fallback_path,
        policy,
        &OsKeychainStore,
    )
}

/// Persists the local `aia edge` session JWT using an explicit backend policy and keychain store.
pub fn save_edge_session_jwt_with_store<S: KeychainStore>(
    jwt: &str,
    expires_at_unix: i64,
    fallback_path: &Path,
    policy: SecretBackendPolicy,
    store: &S,
) -> Result<(), EdgeError> {
    let bundle = EdgeSessionJwtBundle {
        token: jwt.to_string(),
        expires_at_unix,
    };
    let serialized = Zeroizing::new(serde_json::to_string(&bundle)?);
    match policy {
        SecretBackendPolicy::OsKeychain => {
            store_chunked_secret(
                store,
                KEYRING_SERVICE,
                KEYRING_EDGE_JWT_USER,
                &serialized,
                default_keyring_chunk_limit(),
            )
            .map_err(map_secret_auth_err)?;
            remove_file_if_exists(fallback_path).map_err(map_secret_auth_err)?;
            Ok(())
        }
        SecretBackendPolicy::LocalFiles => save_encrypted_edge_jwt_file(&bundle, fallback_path),
    }
}

/// Clears any stored local `aia edge` session JWT from the OS keyring and `fallback_path`.
pub fn clear_edge_session_jwt(fallback_path: &Path) {
    let policy = resolve_secret_backend_policy();
    clear_edge_session_jwt_with_store(fallback_path, policy, &OsKeychainStore);
}

/// Clears any stored local `aia edge` session JWT using an explicit backend policy and keychain store.
pub fn clear_edge_session_jwt_with_store<S: KeychainStore>(
    fallback_path: &Path,
    policy: SecretBackendPolicy,
    store: &S,
) {
    if policy == SecretBackendPolicy::OsKeychain {
        let _ = delete_chunked_secret(store, KEYRING_SERVICE, KEYRING_EDGE_JWT_USER);
    }
    let _ = remove_file_if_exists(fallback_path);
}

/// Clears any stored local `aia edge` session JWT only if the currently persisted
/// token matches `expected_token`, preventing an exiting daemon from wiping a newer
/// daemon's session token.
pub fn clear_edge_session_jwt_if_matches(fallback_path: &Path, expected_token: &str) {
    let policy = resolve_secret_backend_policy();
    clear_edge_session_jwt_if_matches_with_store(
        fallback_path,
        expected_token,
        policy,
        &OsKeychainStore,
    );
}

/// Clears any stored local `aia edge` session JWT using an explicit backend policy
/// and keychain store only when the persisted token equals `expected_token`.
pub fn clear_edge_session_jwt_if_matches_with_store<S: KeychainStore>(
    fallback_path: &Path,
    expected_token: &str,
    policy: SecretBackendPolicy,
    store: &S,
) {
    if load_stored_local_edge_jwt_raw(policy, fallback_path, store).as_deref()
        == Some(expected_token)
    {
        clear_edge_session_jwt_with_store(fallback_path, policy, store);
    }
}

fn load_stored_local_edge_jwt_raw<S: KeychainStore>(
    policy: SecretBackendPolicy,
    edge_fallback: &Path,
    store: &S,
) -> Option<String> {
    match policy {
        SecretBackendPolicy::OsKeychain => {
            let raw = load_chunked_secret(store, KEYRING_SERVICE, KEYRING_EDGE_JWT_USER).ok()??;
            let parsed = serde_json::from_str::<EdgeSessionJwtBundle>(&raw).ok()?;
            Some(parsed.token.clone())
        }
        SecretBackendPolicy::LocalFiles => {
            let parsed =
                load_encrypted_blob::<EdgeSessionJwtBundle>(edge_fallback, EDGE_ENC_FILE_MAGIC)
                    .ok()??;
            Some(parsed.token.clone())
        }
    }
}

/// Loads an unexpired bearer JWT for connecting to `aia edge`, checking:
/// 1. `AA_EDGE_JWT` env var
/// 2. `AA_AUTH_TOKEN` env var (only when `auth_mode == AuthMode::Oidc`)
/// 3. In `AuthMode::Oidc`: OS keyring (`oidc-tokens`) on Linux/Windows, or `auth-tokens.enc` on macOS/`AA_NO_KEYRING=1`
/// 4. In `AuthMode::Local`: OS keyring (`edge-jwt`) on Linux/Windows, or `edge-jwt.enc` on macOS/`AA_NO_KEYRING=1`
pub fn load_edge_bearer_token(auth_mode: AuthMode) -> Option<String> {
    if let Ok(env_jwt) = std::env::var(ENV_EDGE_JWT) {
        let trimmed = env_jwt.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if auth_mode == AuthMode::Oidc
        && let Ok(env_tok) = std::env::var("AA_AUTH_TOKEN")
    {
        let trimmed = env_tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    if ensure_no_keyring_policy_conflict().is_err() {
        return None;
    }
    let policy = resolve_secret_backend_policy();
    let oidc_fallback = resolve_oidc_token_fallback_path();
    let edge_fallback = resolve_edge_jwt_fallback_path();
    load_edge_bearer_token_from_backends(
        auth_mode,
        policy,
        &oidc_fallback,
        &edge_fallback,
        &OsKeychainStore,
    )
}

/// Loads an unexpired bearer token for outbound `aa-server` gRPC calls, checking
/// `AA_AUTH_TOKEN` first and falling back to persisted OIDC credentials when
/// running in [`AuthMode::Oidc`].
pub fn load_grpc_bearer_token(auth_mode: AuthMode) -> Option<String> {
    if let Ok(env_tok) = std::env::var("AA_AUTH_TOKEN") {
        let trimmed = env_tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if auth_mode != AuthMode::Oidc || ensure_no_keyring_policy_conflict().is_err() {
        return None;
    }
    let policy = resolve_secret_backend_policy();
    let oidc_fallback = resolve_oidc_token_fallback_path();
    let edge_fallback = resolve_edge_jwt_fallback_path();
    load_edge_bearer_token_from_backends(
        AuthMode::Oidc,
        policy,
        &oidc_fallback,
        &edge_fallback,
        &OsKeychainStore,
    )
}

/// Loads an unexpired bearer JWT from persisted backends (without consulting env vars).
pub fn load_edge_bearer_token_from_backends<S: KeychainStore>(
    auth_mode: AuthMode,
    policy: SecretBackendPolicy,
    oidc_fallback: &Path,
    edge_fallback: &Path,
    store: &S,
) -> Option<String> {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    match (auth_mode, policy) {
        (AuthMode::Oidc, SecretBackendPolicy::OsKeychain) => {
            let raw = load_chunked_secret(store, KEYRING_SERVICE, KEYRING_OIDC_USER).ok()??;
            let parsed = serde_json::from_str::<StoredOidcTokenSubset>(&raw).ok()?;
            (parsed.expires_at_unix == 0 || parsed.expires_at_unix > now)
                .then(|| parsed.access_token.clone())
        }
        (AuthMode::Oidc, SecretBackendPolicy::LocalFiles) => {
            let parsed =
                load_encrypted_blob::<StoredOidcTokenSubset>(oidc_fallback, OIDC_ENC_FILE_MAGIC)
                    .ok()??;
            (parsed.expires_at_unix == 0 || parsed.expires_at_unix > now)
                .then(|| parsed.access_token.clone())
        }
        (AuthMode::Local, SecretBackendPolicy::OsKeychain) => {
            let raw = load_chunked_secret(store, KEYRING_SERVICE, KEYRING_EDGE_JWT_USER).ok()??;
            let parsed = serde_json::from_str::<EdgeSessionJwtBundle>(&raw).ok()?;
            (parsed.expires_at_unix > now).then(|| parsed.token.clone())
        }
        (AuthMode::Local, SecretBackendPolicy::LocalFiles) => {
            let parsed =
                load_encrypted_blob::<EdgeSessionJwtBundle>(edge_fallback, EDGE_ENC_FILE_MAGIC)
                    .ok()??;
            (parsed.expires_at_unix > now).then(|| parsed.token.clone())
        }
    }
}

/// Encrypts and atomically writes `bundle` (`0600`) using `XChaCha20-Poly1305`.
pub fn save_encrypted_edge_jwt_file(
    bundle: &EdgeSessionJwtBundle,
    path: &Path,
) -> Result<(), EdgeError> {
    let plaintext = Zeroizing::new(serde_json::to_vec(bundle)?);
    save_protocol_encrypted_blob(path, EDGE_ENC_FILE_MAGIC, &plaintext).map_err(map_secret_auth_err)
}

/// Loads and decrypts an [`EdgeSessionJwtBundle`] from `path`.
pub fn load_encrypted_edge_jwt_file(
    path: &Path,
) -> Result<Option<EdgeSessionJwtBundle>, EdgeError> {
    load_encrypted_blob(path, EDGE_ENC_FILE_MAGIC)
}

fn load_encrypted_blob<T: serde::de::DeserializeOwned>(
    path: &Path,
    magic: &[u8; 8],
) -> Result<Option<T>, EdgeError> {
    let Some(plaintext) = load_protocol_encrypted_blob(path, magic).map_err(map_secret_auth_err)?
    else {
        return Ok(None);
    };
    let parsed: T = serde_json::from_slice(&plaintext)?;
    Ok(Some(parsed))
}

/// Decodes a JWT's `exp` claim without verifying the signature (used only by clients
/// checking local cache expiry before deciding to refresh).
pub fn peek_jwt_exp(jwt: &str) -> Option<i64> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let val = serde_json::from_slice::<serde_json::Value>(&bytes).ok()?;
    val.get("exp").and_then(serde_json::Value::as_i64)
}

#[derive(Clone)]
struct CachedJwk {
    kid: Option<String>,
    decoding_key: DecodingKey,
    algorithms: Vec<Algorithm>,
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
}

#[derive(Debug, Deserialize)]
struct OidcDiscoveryDoc {
    issuer: String,
    jwks_uri: String,
}

/// Generation-counted OIDC JWKS cache (never holds locks across `.await`).
struct EdgeJwksCache {
    issuer_url: String,
    http: reqwest::Client,
    generation: AtomicU64,
    state: RwLock<JwksState>,
}

impl std::fmt::Debug for EdgeJwksCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EdgeJwksCache")
            .field("issuer_url", &self.issuer_url)
            .field("generation", &self.generation.load(Ordering::Relaxed))
            .finish()
    }
}

impl EdgeJwksCache {
    fn new(issuer_url: &str) -> Result<Self, EdgeError> {
        let issuer = issuer_url.trim().trim_end_matches('/').to_string();
        let parsed = url::Url::parse(&issuer)
            .map_err(|err| EdgeError::Unauthorized(format!("invalid oidc issuer_url: {err}")))?;
        if parsed.scheme() != "https" && parsed.scheme() != "http" {
            return Err(EdgeError::Unauthorized(format!(
                "unsupported oidc issuer_url scheme {:?}",
                parsed.scheme()
            )));
        }

        ensure_rustls_crypto_provider();
        let root_store = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let tls_config = rustls::ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(tls_config)
            .timeout(DISCOVERY_TIMEOUT)
            .build()
            .map_err(|err| {
                EdgeError::Unauthorized(format!("failed building OIDC HTTP client: {err}"))
            })?;

        Ok(Self {
            issuer_url: issuer,
            http,
            generation: AtomicU64::new(0),
            state: RwLock::new(JwksState::default()),
        })
    }

    async fn seed(&self) -> Result<(), EdgeError> {
        self.refresh_internal(true).await
    }

    async fn refresh(&self) -> Result<(), EdgeError> {
        self.refresh_internal(false).await
    }

    fn lookup_sync(&self, kid: Option<&str>) -> Option<CachedJwk> {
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

    async fn get_or_reload_key(&self, kid: Option<&str>) -> Result<CachedJwk, EdgeError> {
        if let Some(found) = self.lookup_sync(kid) {
            return Ok(found);
        }
        self.refresh().await?;
        self.lookup_sync(kid).ok_or_else(|| {
            EdgeError::Unauthorized(format!("unknown JWK kid {}", kid.unwrap_or("<none>")))
        })
    }

    async fn refresh_internal(&self, force_discovery: bool) -> Result<(), EdgeError> {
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
            return Err(EdgeError::Unauthorized(
                "JWKS endpoint returned zero usable asymmetric signing keys".to_string(),
            ));
        }

        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.generation.load(Ordering::Acquire) != start_gen {
            return Ok(());
        }
        guard.jwks_uri = Some(jwks_uri);
        guard.by_kid = by_kid;
        guard.fallback_keys = fallback_keys;
        self.generation.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    async fn fetch_discovery_jwks_uri(&self) -> Result<String, EdgeError> {
        let discovery_url = format!("{}/.well-known/openid-configuration", self.issuer_url);
        let resp =
            self.http.get(&discovery_url).send().await.map_err(|err| {
                EdgeError::Unauthorized(format!("GET {discovery_url} failed: {err}"))
            })?;
        if !resp.status().is_success() {
            return Err(EdgeError::Unauthorized(format!(
                "OIDC discovery {discovery_url} returned HTTP {}",
                resp.status()
            )));
        }
        let doc: OidcDiscoveryDoc = resp.json().await.map_err(|err| {
            EdgeError::Unauthorized(format!("invalid OIDC discovery JSON: {err}"))
        })?;
        if doc.issuer.trim().trim_end_matches('/') != self.issuer_url {
            return Err(EdgeError::Unauthorized(format!(
                "OIDC discovery issuer mismatch: expected {:?}, got {:?}",
                self.issuer_url, doc.issuer
            )));
        }
        let jwks_uri = doc.jwks_uri.trim().to_string();
        if jwks_uri.is_empty() {
            return Err(EdgeError::Unauthorized(
                "OIDC discovery document missing jwks_uri".to_string(),
            ));
        }
        Ok(jwks_uri)
    }

    async fn fetch_jwk_set(&self, jwks_uri: &str) -> Result<JwkSet, EdgeError> {
        let resp = self
            .http
            .get(jwks_uri)
            .send()
            .await
            .map_err(|err| EdgeError::Unauthorized(format!("GET {jwks_uri} failed: {err}")))?;
        if !resp.status().is_success() {
            return Err(EdgeError::Unauthorized(format!(
                "JWKS endpoint {jwks_uri} returned HTTP {}",
                resp.status()
            )));
        }
        resp.json::<JwkSet>()
            .await
            .map_err(|err| EdgeError::Unauthorized(format!("invalid JWKS JSON: {err}")))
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
        && matches!(key_use, PublicKeyUse::Encryption)
    {
        return None;
    }
    let algorithms = allowed_algorithms_for_jwk(jwk);
    if algorithms.is_empty() {
        return None;
    }
    let decoding_key = DecodingKey::from_jwk(jwk).ok()?;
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
        AlgorithmParameters::OctetKey(_) | AlgorithmParameters::Other(_) | _ => Vec::new(),
    }
}
