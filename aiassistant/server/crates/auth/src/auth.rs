//! Core authenticator, JWT claim validation, Tonic interceptor, async Tower
//! middleware layer, and `ScopeContext` DB resolver.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use aa_db::{DEFAULT_TENANT_PUBLIC_ID, DatabaseConnection, ScopeContext, ScopedDb};
use aa_protocol::config::{AuthConfig, AuthMode};
use aa_protocol::proto::RequestContext;
use jsonwebtoken::{Validation, decode, decode_header};
use metrics::{counter, histogram};
use serde::Deserialize;
use tonic::metadata::MetadataMap;
use tonic::service::Interceptor;
use tower::{Layer, Service};
use uuid::Uuid;

use crate::error::AuthError;
use crate::identity::{
    AuthenticatedIdentity, SCOPE_ASSISTANT_READ, SCOPE_ASSISTANT_WRITE, SCOPE_RULES_ADMIN,
};
use crate::jwks::{CachedJwk, JwksCache};

const METADATA_TENANT_HEADER: &str = "x-tenant-id";
const DEFAULT_CLOCK_SKEW_LEEWAY_SECS: u64 = 30;

#[derive(Debug, Deserialize)]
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

#[derive(Debug, Deserialize)]
struct JwtClaims {
    sub: String,
    #[allow(dead_code)]
    iss: String,
    #[allow(dead_code)]
    aud: StringOrVec,
    #[allow(dead_code)]
    exp: u64,
    #[allow(dead_code)]
    nbf: Option<u64>,
    tenant: Option<String>,
    teams: Option<StringOrVec>,
    scope: Option<StringOrVec>,
    scp: Option<StringOrVec>,
    roles: Option<Vec<String>>,
    email: Option<String>,
    name: Option<String>,
}

/// Validates incoming callers in either [`AuthMode::Local`] or [`AuthMode::Oidc`]
/// and resolves tenant/team/user [`ScopeContext`] boundaries for [`ScopedDb`].
#[derive(Clone, Debug)]
pub struct Authenticator {
    config: AuthConfig,
    local_tenant_public_id: Uuid,
    jwks: Option<Arc<JwksCache>>,
}

impl Authenticator {
    /// Constructs an [`Authenticator`] from [`AuthConfig`]. When `mode == Oidc`,
    /// validates `issuer_url`, `client_id`, and `audience` and initializes the JWKS cache.
    pub fn new(config: AuthConfig) -> Result<Self, AuthError> {
        let local_tenant_public_id = Uuid::parse_str(DEFAULT_TENANT_PUBLIC_ID)
            .map_err(|err| AuthError::Config(format!("invalid default tenant UUID: {err}")))?;

        let jwks = match config.mode {
            AuthMode::Local => None,
            AuthMode::Oidc => {
                let issuer = config
                    .issuer_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AuthError::Config("auth.mode=\"oidc\" requires issuer_url".to_string())
                    })?;
                let aud = config
                    .audience
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AuthError::Config("auth.mode=\"oidc\" requires audience".to_string())
                    })?;
                let _client_id = config
                    .client_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AuthError::Config("auth.mode=\"oidc\" requires client_id".to_string())
                    })?;
                let _ = aud;
                Some(Arc::new(JwksCache::new(issuer)?))
            }
        };

        Ok(Self {
            config,
            local_tenant_public_id,
            jwks,
        })
    }

    /// Seeds the OIDC JWKS cache at startup when running in `AuthMode::Oidc`.
    /// No-op in `AuthMode::Local`.
    pub async fn seed(&self) -> Result<(), AuthError> {
        if let Some(ref jwks) = self.jwks {
            jwks.seed().await?;
        }
        Ok(())
    }

    /// Returns the configured [`AuthMode`].
    pub const fn mode(&self) -> AuthMode {
        self.config.mode
    }

    /// Returns a reference to the underlying [`JwksCache`] when `mode == Oidc`.
    pub fn jwks_cache(&self) -> Option<&Arc<JwksCache>> {
        self.jwks.as_ref()
    }

    /// Returns the local single-user identity granting `assistant:read`,
    /// `assistant:write`, and `rules:admin` scoped to the default tenant.
    pub fn local_identity(&self) -> AuthenticatedIdentity {
        AuthenticatedIdentity {
            auth_mode: AuthMode::Local,
            tenant_public_id: self.local_tenant_public_id,
            subject: "local".to_string(),
            teams: vec![self.config.default_team_slug.clone()],
            scopes: BTreeSet::from([
                SCOPE_ASSISTANT_READ.to_string(),
                SCOPE_ASSISTANT_WRITE.to_string(),
                SCOPE_RULES_ADMIN.to_string(),
            ]),
            audit_roles: Vec::new(),
            email: None,
            display_name: Some("Local User".to_string()),
        }
    }

    /// Authenticates gRPC metadata asynchronously, performing lazy JWKS refresh
    /// on unknown `kid`s without holding locks across `.await`.
    #[tracing::instrument(name = "aa_auth.authenticate_metadata", skip(self, metadata))]
    pub async fn authenticate_metadata(
        &self,
        metadata: &MetadataMap,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        let start = Instant::now();
        let identity = match self.config.mode {
            AuthMode::Local => {
                let id = self.local_identity();
                let header_tenant = extract_optional_header(metadata, METADATA_TENANT_HEADER);
                id.verify_tenant_match(header_tenant.as_deref())?;
                id
            }
            AuthMode::Oidc => {
                let token = extract_bearer_token(metadata)?;
                let header = decode_header(token).map_err(|err| {
                    AuthError::InvalidToken(format!("malformed JWT header: {err}"))
                })?;
                let jwks = self.jwks.as_ref().ok_or_else(|| {
                    AuthError::Config("JWKS cache uninitialized in OIDC mode".to_string())
                })?;
                let key = jwks.get_or_reload_key(header.kid.as_deref()).await?;
                let id = self.verify_with_jwk(token, &key)?;
                let header_tenant = extract_optional_header(metadata, METADATA_TENANT_HEADER);
                id.verify_tenant_match(header_tenant.as_deref())?;
                id
            }
        };

        histogram!("aa_auth_verify_seconds").record(start.elapsed().as_secs_f64());
        counter!("aa_auth_requests_total", "mode" => self.config.mode.as_str(), "status" => "ok")
            .increment(1);
        Ok(identity)
    }

    /// Synchronously authenticates gRPC metadata using already-cached JWKS keys.
    /// Used by [`TonicAuthInterceptor`]; rejects uncached `kid`s loudly until refreshed.
    pub fn authenticate_metadata_sync(
        &self,
        metadata: &MetadataMap,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        match self.config.mode {
            AuthMode::Local => {
                let id = self.local_identity();
                let header_tenant = extract_optional_header(metadata, METADATA_TENANT_HEADER);
                id.verify_tenant_match(header_tenant.as_deref())?;
                Ok(id)
            }
            AuthMode::Oidc => {
                let token = extract_bearer_token(metadata)?;
                let header = decode_header(token).map_err(|err| {
                    AuthError::InvalidToken(format!("malformed JWT header: {err}"))
                })?;
                let jwks = self.jwks.as_ref().ok_or_else(|| {
                    AuthError::Config("JWKS cache uninitialized in OIDC mode".to_string())
                })?;
                let key = jwks.lookup_sync(header.kid.as_deref()).ok_or_else(|| {
                    AuthError::UnknownKeyId(header.kid.unwrap_or_else(|| "<none>".to_string()))
                })?;
                let id = self.verify_with_jwk(token, &key)?;
                let header_tenant = extract_optional_header(metadata, METADATA_TENANT_HEADER);
                id.verify_tenant_match(header_tenant.as_deref())?;
                Ok(id)
            }
        }
    }

    /// Resolves an [`AuthenticatedIdentity`] into a PostgreSQL [`ScopeContext`]
    /// enforcing optional request tenant parity before opening any RLS transaction.
    #[tracing::instrument(name = "aa_auth.resolve_scope_context", skip(self, db, identity))]
    pub async fn resolve_scope_context(
        &self,
        db: &DatabaseConnection,
        identity: &AuthenticatedIdentity,
        requested_tenant: Option<&str>,
    ) -> Result<ScopeContext, AuthError> {
        identity.verify_tenant_match(requested_tenant)?;

        match identity.auth_mode {
            AuthMode::Local => {
                let ctx = ScopedDb::resolve_local_scope(
                    db,
                    &self.config.default_tenant_slug,
                    &self.config.default_team_slug,
                    identity.can_admin_rules(),
                )
                .await?;
                Ok(ctx)
            }
            AuthMode::Oidc => {
                let ctx = ScopedDb::resolve_oidc_scope(
                    db,
                    identity.tenant_public_id,
                    &identity.subject,
                    &identity.teams,
                    identity.email.as_deref(),
                    identity.display_name.as_deref(),
                    identity.can_admin_rules(),
                )
                .await?;
                Ok(ctx)
            }
        }
    }

    /// Builds a Tonic [`TonicAuthInterceptor`] backed by this authenticator.
    pub fn interceptor(&self) -> TonicAuthInterceptor {
        TonicAuthInterceptor { auth: self.clone() }
    }

    /// Builds an async Tower [`AuthLayer`] that supports lazy JWKS reloads on unknown `kid`s.
    pub fn layer(&self) -> AuthLayer {
        AuthLayer { auth: self.clone() }
    }

    fn verify_with_jwk(
        &self,
        token: &str,
        jwk: &CachedJwk,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        let issuer = self
            .config
            .issuer_url
            .as_deref()
            .map(|s| s.trim().trim_end_matches('/'))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AuthError::Config("missing issuer_url".to_string()))?;
        let audience = self
            .config
            .audience
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AuthError::Config("missing audience".to_string()))?;

        let mut validation = Validation::new(jwk.algorithms[0]);
        validation.algorithms = jwk.algorithms.clone();
        validation.set_issuer(&[issuer, &format!("{issuer}/")]);
        validation.set_audience(&[audience]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.validate_exp = true;
        validation.validate_nbf = true;
        validation.leeway = DEFAULT_CLOCK_SKEW_LEEWAY_SECS;

        let token_data = decode::<JwtClaims>(token, &jwk.decoding_key, &validation)
            .map_err(|err| AuthError::InvalidToken(format!("JWT validation failed: {err}")))?;
        let claims = token_data.claims;

        if claims.sub.trim().is_empty() {
            return Err(AuthError::InvalidToken(
                "JWT sub claim must not be empty".to_string(),
            ));
        }

        let tenant_raw = claims
            .tenant
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AuthError::TenantMismatch("missing mandatory tenant claim".to_string())
            })?;

        let tenant_public_id = Uuid::parse_str(tenant_raw).map_err(|_| {
            AuthError::TenantMismatch(format!(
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
        if let Some(scope_claim) = claims.scope {
            for item in scope_claim.into_vec() {
                for token_scope in item.split_whitespace() {
                    let s = token_scope.trim();
                    if !s.is_empty() {
                        scopes.insert(s.to_string());
                    }
                }
            }
        }
        if let Some(scp_claim) = claims.scp {
            for item in scp_claim.into_vec() {
                for token_scope in item.split_whitespace() {
                    let s = token_scope.trim();
                    if !s.is_empty() {
                        scopes.insert(s.to_string());
                    }
                }
            }
        }

        Ok(AuthenticatedIdentity {
            auth_mode: AuthMode::Oidc,
            tenant_public_id,
            subject: claims.sub,
            teams,
            scopes,
            audit_roles: claims.roles.unwrap_or_default(),
            email: claims.email,
            display_name: claims.name,
        })
    }
}

/// Tonic gRPC interceptor attaching [`AuthenticatedIdentity`] to incoming request
/// extensions and rejecting invalid or cross-tenant calls before service dispatch.
#[derive(Clone, Debug)]
pub struct TonicAuthInterceptor {
    auth: Authenticator,
}

impl Interceptor for TonicAuthInterceptor {
    fn call(
        &mut self,
        mut request: tonic::Request<()>,
    ) -> Result<tonic::Request<()>, tonic::Status> {
        let identity = self
            .auth
            .authenticate_metadata_sync(request.metadata())
            .map_err(|err| {
                counter!("aa_auth_requests_total", "mode" => self.auth.mode().as_str(), "status" => "rejected").increment(1);
                tonic::Status::from(err)
            })?;
        request.extensions_mut().insert(identity);
        Ok(request)
    }
}

/// Tower [`Layer`] wrapping Tonic services with asynchronous JWT authentication
/// and lazy JWKS key-rotation recovery.
#[derive(Clone, Debug)]
pub struct AuthLayer {
    auth: Authenticator,
}

impl<S> Layer<S> for AuthLayer {
    type Service = AuthService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        AuthService {
            inner,
            auth: self.auth.clone(),
        }
    }
}

/// Tower [`Service`] enforcing OIDC/Local authentication asynchronously on gRPC requests.
#[derive(Clone, Debug)]
pub struct AuthService<S> {
    inner: S,
    auth: Authenticator,
}

impl<S, B, ResBody> Service<tonic::codegen::http::Request<B>> for AuthService<S>
where
    S: Service<
            tonic::codegen::http::Request<B>,
            Response = tonic::codegen::http::Response<ResBody>,
        > + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    B: Send + 'static,
    ResBody: Default + Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: tonic::codegen::http::Request<B>) -> Self::Future {
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        let auth = self.auth.clone();

        Box::pin(async move {
            let metadata = MetadataMap::from_headers(req.headers().clone());
            match auth.authenticate_metadata(&metadata).await {
                Ok(identity) => {
                    req.extensions_mut().insert(identity);
                    inner.call(req).await
                }
                Err(err) => {
                    let status = tonic::Status::from(err);
                    Ok(status.into_http())
                }
            }
        })
    }
}

/// Extracts the authenticated [`AuthenticatedIdentity`] from a Tonic request
/// populated by [`TonicAuthInterceptor`] or [`AuthLayer`].
pub fn extract_identity<T>(
    request: &tonic::Request<T>,
) -> Result<&AuthenticatedIdentity, tonic::Status> {
    request
        .extensions()
        .get::<AuthenticatedIdentity>()
        .ok_or_else(|| tonic::Status::unauthenticated("missing authenticated identity in request"))
}

/// Extracts [`AuthenticatedIdentity`] and verifies optional `RequestContext.tenant_id`
/// parity against the token's verified tenant claim.
pub fn extract_and_verify_context<'a, T>(
    request: &'a tonic::Request<T>,
    ctx: Option<&RequestContext>,
) -> Result<&'a AuthenticatedIdentity, tonic::Status> {
    let identity = extract_identity(request)?;
    identity
        .verify_request_context(ctx)
        .map_err(tonic::Status::from)?;
    Ok(identity)
}

fn extract_bearer_token(metadata: &MetadataMap) -> Result<&str, AuthError> {
    let raw = metadata
        .get("authorization")
        .ok_or_else(|| AuthError::Unauthenticated("missing authorization metadata".to_string()))?
        .to_str()
        .map_err(|_| AuthError::Unauthenticated("non-ASCII authorization metadata".to_string()))?
        .trim();

    if let Some(rest) = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
    {
        let token = rest.trim();
        if token.is_empty() {
            return Err(AuthError::Unauthenticated("empty bearer token".to_string()));
        }
        return Ok(token);
    }

    Err(AuthError::Unauthenticated(
        "authorization metadata must use Bearer scheme".to_string(),
    ))
}

fn extract_optional_header(metadata: &MetadataMap, key: &str) -> Option<String> {
    metadata
        .get(key)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}
