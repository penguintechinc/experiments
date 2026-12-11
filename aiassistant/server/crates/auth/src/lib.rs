//! Authentication and OIDC/Local tenant-scope resolution for `aa-server`.

pub mod auth;
pub mod error;
pub mod identity;
pub mod jwks;

pub use auth::{
    AuthLayer, AuthService, Authenticator, TonicAuthInterceptor, extract_and_verify_context,
    extract_identity,
};
pub use error::AuthError;
pub use identity::{
    AuthenticatedIdentity, SCOPE_ASSISTANT_READ, SCOPE_ASSISTANT_WRITE, SCOPE_RULES_ADMIN,
};
pub use jwks::{CachedJwk, JwksCache};

#[cfg(test)]
mod tests {
    use super::*;
    use aa_db::{DbConfig, ScopedDb, connect_pool};
    use aa_migration::{DEFAULT_TENANT_PUBLIC_ID, Migrator};
    use aa_protocol::config::{AuthConfig, AuthMode};
    use aa_protocol::proto::RequestContext;
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256};
    use sea_orm::{ConnectionTrait, Statement, TransactionTrait};
    use sea_orm_migration::MigratorTrait;
    use serde::Serialize;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tonic::Request;
    use tonic::metadata::{MetadataMap, MetadataValue};
    use tonic::service::Interceptor;
    use uuid::Uuid;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request as WireRequest, Respond, ResponseTemplate};

    #[derive(Serialize)]
    struct TestClaims {
        sub: String,
        iss: String,
        aud: String,
        exp: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        nbf: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tenant: Option<String>,
        teams: Vec<String>,
        scope: String,
        roles: Vec<String>,
    }

    fn generate_es256_key(kid: &str) -> (EncodingKey, serde_json::Value) {
        let kp = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate P-256 key");
        let encoding = EncodingKey::from_ec_der(kp.serialized_der());
        let raw_pub = kp.public_key_raw();
        assert_eq!(raw_pub.len(), 65);
        assert_eq!(raw_pub[0], 0x04);
        let x = URL_SAFE_NO_PAD.encode(&raw_pub[1..33]);
        let y = URL_SAFE_NO_PAD.encode(&raw_pub[33..65]);
        let jwk = serde_json::json!({
            "kty": "EC",
            "crv": "P-256",
            "alg": "ES256",
            "use": "sig",
            "kid": kid,
            "x": x,
            "y": y,
        });
        (encoding, jwk)
    }

    fn sign_token(kid: &str, claims: &TestClaims, key: &EncodingKey) -> String {
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(kid.to_string());
        encode(&header, claims, key).expect("sign test JWT")
    }

    fn now_secs() -> u64 {
        u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp()).expect("positive unix time")
    }

    struct DynamicJwksResponder {
        current: Arc<Mutex<serde_json::Value>>,
    }

    impl Respond for DynamicJwksResponder {
        fn respond(&self, _request: &WireRequest) -> ResponseTemplate {
            let body = self.current.lock().expect("lock mock jwks").clone();
            ResponseTemplate::new(200).set_body_json(body)
        }
    }

    async fn mount_oidc_server(
        initial_jwks: serde_json::Value,
    ) -> (MockServer, Arc<Mutex<serde_json::Value>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock port");
        let server = MockServer::builder().listener(listener).start().await;
        let issuer = server.uri();
        let jwks_uri = format!("{issuer}/jwks.json");
        let state = Arc::new(Mutex::new(initial_jwks));

        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": issuer,
                "jwks_uri": jwks_uri,
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/jwks.json"))
            .respond_with(DynamicJwksResponder {
                current: Arc::clone(&state),
            })
            .mount(&server)
            .await;

        (server, state)
    }

    fn oidc_config(issuer: &str) -> AuthConfig {
        AuthConfig {
            mode: AuthMode::Oidc,
            issuer_url: Some(issuer.to_string()),
            client_id: Some("aa-cli".to_string()),
            audience: Some("aa-server".to_string()),
            ..AuthConfig::default()
        }
    }

    #[test]
    fn local_mode_grants_read_write_admin_and_validates_tenant() {
        let auth = Authenticator::new(AuthConfig::default()).expect("local auth");
        let id = auth.local_identity();
        assert!(id.can_read());
        assert!(id.can_write());
        assert!(id.can_admin_rules());
        assert_eq!(id.tenant_public_id.to_string(), DEFAULT_TENANT_PUBLIC_ID);

        let mismatch = id.verify_tenant_match(Some(&Uuid::new_v4().to_string()));
        assert!(matches!(mismatch, Err(AuthError::TenantMismatch(_))));

        let mut interceptor = auth.interceptor();
        let intercepted = interceptor
            .call(Request::new(()))
            .expect("local interceptor passes");
        let extracted = extract_identity(&intercepted).expect("extracted local identity");
        assert_eq!(extracted.subject, "local");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn oidc_validates_claims_enforces_scopes_not_roles_and_rejects_tenant_mismatch() {
        let (enc1, jwk1) = generate_es256_key("kid-1");
        let (server, _jwks_state) = mount_oidc_server(serde_json::json!({ "keys": [jwk1] })).await;
        let issuer = server.uri();

        let auth = Authenticator::new(oidc_config(&issuer)).expect("build oidc auth");
        auth.seed().await.expect("seed discovery and jwks");

        let tenant_a = Uuid::new_v4();
        let tenant_b = Uuid::new_v4();
        let now = now_secs();

        // Token with `roles: ["admin"]` but ONLY `scope: "assistant:read"` must NOT get write/admin!
        let read_only_jwt = sign_token(
            "kid-1",
            &TestClaims {
                sub: "user-1".to_string(),
                iss: issuer.clone(),
                aud: "aa-server".to_string(),
                exp: now + 3600,
                nbf: Some(now - 5),
                tenant: Some(tenant_a.to_string()),
                teams: vec!["eng-core".to_string()],
                scope: "openid assistant:read".to_string(),
                roles: vec!["admin".to_string(), "super-admin".to_string()],
            },
            &enc1,
        );

        let mut req = Request::new(());
        req.metadata_mut().insert(
            "authorization",
            MetadataValue::try_from(format!("Bearer {read_only_jwt}")).unwrap(),
        );
        let mut interceptor = auth.interceptor();
        let intercepted = interceptor.call(req).expect("valid read-only JWT passes");
        let id = extract_identity(&intercepted).expect("identity in extensions");
        assert!(id.can_read());
        assert!(!id.can_write(), "must check scopes, never roles");
        assert!(!id.can_admin_rules(), "must check scopes, never roles");
        assert!(matches!(
            id.require_scope(SCOPE_RULES_ADMIN),
            Err(AuthError::InsufficientScope { .. })
        ));

        // Request context with mismatched tenant must fail immediately with TenantMismatch.
        let bad_ctx = RequestContext {
            tenant_id: tenant_b.to_string(),
            ..Default::default()
        };
        let status = extract_and_verify_context(&intercepted, Some(&bad_ctx)).unwrap_err();
        assert_eq!(status.code(), tonic::Code::PermissionDenied);

        // Missing mandatory `tenant` claim -> TenantMismatch -> PermissionDenied.
        let missing_tenant_jwt = sign_token(
            "kid-1",
            &TestClaims {
                sub: "user-1".to_string(),
                iss: issuer.clone(),
                aud: "aa-server".to_string(),
                exp: now + 3600,
                nbf: None,
                tenant: None,
                teams: vec![],
                scope: "assistant:read assistant:write rules:admin".to_string(),
                roles: vec![],
            },
            &enc1,
        );
        let mut md = MetadataMap::new();
        md.insert(
            "authorization",
            MetadataValue::try_from(format!("Bearer {missing_tenant_jwt}")).unwrap(),
        );
        let err = auth.authenticate_metadata(&md).await.unwrap_err();
        assert!(matches!(err, AuthError::TenantMismatch(_)));

        // Wildcard `*:write` + `rules:admin` works, while expired / future nbf / wrong aud / wrong iss fail.
        let bad_cases = [
            // Future nbf (beyond 30s leeway)
            TestClaims {
                sub: "u".into(),
                iss: issuer.clone(),
                aud: "aa-server".into(),
                exp: now + 3600,
                nbf: Some(now + 120),
                tenant: Some(tenant_a.to_string()),
                teams: vec![],
                scope: "*:write".into(),
                roles: vec![],
            },
            // Expired exp (beyond 30s leeway)
            TestClaims {
                sub: "u".into(),
                iss: issuer.clone(),
                aud: "aa-server".into(),
                exp: now.saturating_sub(120),
                nbf: None,
                tenant: Some(tenant_a.to_string()),
                teams: vec![],
                scope: "*:write".into(),
                roles: vec![],
            },
            // Wrong audience
            TestClaims {
                sub: "u".into(),
                iss: issuer.clone(),
                aud: "wrong-service".into(),
                exp: now + 3600,
                nbf: None,
                tenant: Some(tenant_a.to_string()),
                teams: vec![],
                scope: "*:write".into(),
                roles: vec![],
            },
            // Wrong issuer
            TestClaims {
                sub: "u".into(),
                iss: "https://evil.example.com".into(),
                aud: "aa-server".into(),
                exp: now + 3600,
                nbf: None,
                tenant: Some(tenant_a.to_string()),
                teams: vec![],
                scope: "*:write".into(),
                roles: vec![],
            },
        ];

        for claims in bad_cases {
            let bad_jwt = sign_token("kid-1", &claims, &enc1);
            let mut md = MetadataMap::new();
            md.insert(
                "authorization",
                MetadataValue::try_from(format!("Bearer {bad_jwt}")).unwrap(),
            );
            let err = auth.authenticate_metadata(&md).await.unwrap_err();
            assert!(
                matches!(err, AuthError::InvalidToken(_)),
                "expected InvalidToken, got {err:?}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn oidc_jwks_cache_lazy_reloads_rotated_kid_and_invalidates_safely() {
        let (enc1, jwk1) = generate_es256_key("kid-1");
        let (enc2, jwk2) = generate_es256_key("kid-2");
        let (server, jwks_state) = mount_oidc_server(serde_json::json!({ "keys": [jwk1] })).await;
        let issuer = server.uri();

        let auth = Authenticator::new(oidc_config(&issuer)).expect("oidc auth");
        auth.seed().await.expect("initial seed");

        let tenant_id = Uuid::new_v4();
        let now = now_secs();

        // Rotate mock JWKS server to `kid-2`.
        *jwks_state.lock().expect("lock jwks") = serde_json::json!({ "keys": [jwk2] });

        let rotated_jwt = sign_token(
            "kid-2",
            &TestClaims {
                sub: "svc-runner".into(),
                iss: issuer.clone(),
                aud: "aa-server".into(),
                exp: now + 600,
                nbf: None,
                tenant: Some(tenant_id.to_string()),
                teams: vec!["ops".into()],
                scope: "*:read *:write rules:admin".into(),
                roles: vec![],
            },
            &enc2,
        );

        let mut md = MetadataMap::new();
        md.insert(
            "authorization",
            MetadataValue::try_from(format!("Bearer {rotated_jwt}")).unwrap(),
        );
        let id = auth
            .authenticate_metadata(&md)
            .await
            .expect("lazy reload must discover kid-2");
        assert!(id.can_read());
        assert!(id.can_write());
        assert!(id.can_admin_rules());

        // Old kid-1 is no longer in JWKS after rotation -> fails loudly.
        let stale_jwt = sign_token(
            "kid-1",
            &TestClaims {
                sub: "old".into(),
                iss: issuer,
                aud: "aa-server".into(),
                exp: now + 600,
                nbf: None,
                tenant: Some(tenant_id.to_string()),
                teams: vec![],
                scope: "assistant:read".into(),
                roles: vec![],
            },
            &enc1,
        );
        let mut stale_md = MetadataMap::new();
        stale_md.insert(
            "authorization",
            MetadataValue::try_from(format!("Bearer {stale_jwt}")).unwrap(),
        );
        let err = auth.authenticate_metadata(&stale_md).await.unwrap_err();
        assert!(matches!(err, AuthError::UnknownKeyId(_)));

        // Verify generation counter increments on invalidate and clears keys.
        let cache = auth.jwks_cache().expect("jwks cache present");
        let gen_before = cache.generation();
        cache.invalidate();
        assert_eq!(cache.generation(), gen_before + 1);
        assert!(cache.lookup_sync(Some("kid-2")).is_none());
    }

    #[tokio::test]
    async fn local_mode_resolves_live_postgres_scope_context() {
        let mut app_url = std::env::var("DATABASE_URL").ok().filter(|s| !s.is_empty());
        let mut migrate_url = std::env::var("AA_MIGRATE_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty());
        if app_url.is_none() || migrate_url.is_none() {
            let env_path = std::env::var_os("AA_DB_ENV_FILE")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|h| PathBuf::from(h).join(".config/agentic-assistant/db.env"))
                })
                .expect("db.env path");
            let contents = std::fs::read_to_string(&env_path).expect("read db.env");
            for line in contents.lines() {
                if let Some((k, v)) = line.trim().split_once('=') {
                    let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                    if k.trim() == "DATABASE_URL" && app_url.is_none() {
                        app_url = Some(val);
                    } else if k.trim() == "AA_MIGRATE_DATABASE_URL" && migrate_url.is_none() {
                        migrate_url = Some(val);
                    }
                }
            }
        }

        let mig_db = connect_pool(&DbConfig::new(migrate_url.expect("migrate url")))
            .await
            .expect("connect migrate");
        let tx = mig_db.begin().await.expect("begin tx");
        tx.execute_unprepared("SELECT pg_advisory_xact_lock(8421001)")
            .await
            .expect("lock");
        Migrator::up(&tx, None).await.expect("ensure migrated");
        tx.commit().await.expect("commit");

        let app_db = connect_pool(&DbConfig::new(app_url.expect("app url")))
            .await
            .expect("connect app");
        let auth = Authenticator::new(AuthConfig::default()).expect("local auth");
        let id = auth.local_identity();
        let scope = auth
            .resolve_scope_context(&app_db, &id, None)
            .await
            .expect("resolve local scope");
        assert!(scope.can_admin_rules);
        assert_eq!(scope.tenant_public_id.to_string(), DEFAULT_TENANT_PUBLIC_ID);
        assert!(!scope.team_ids.is_empty());

        let scoped_db = ScopedDb::new(app_db, scope);
        let rules = scoped_db.list_arch_rules(None, true).await.unwrap();
        assert!(rules.len() >= 6);
        let _ = Statement::from_string(sea_orm::DbBackend::Postgres, "SELECT 1");
    }
}
