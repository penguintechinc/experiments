//! OIDC authentication (`aia auth login|status|logout`) supporting PKCE loopback
//! redirect and RFC 8628 Device Code flows, storing tokens in OS keychain (`keyring`)
//! on Linux/Windows and `XChaCha20-Poly1305` `0600` encrypted files on macOS.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aa_edge::paths::resolve_state_dir;
use aa_protocol::config::{AssistantConfig, AuthMode};
use aa_protocol::sanitize::mask_secret;
pub use aa_protocol::secrets::SecretStorageKind as TokenStorageKind;
use aa_protocol::secrets::{
    KEYRING_OIDC_USER, KEYRING_SERVICE, KeychainStore, OsKeychainStore, SecretBackendPolicy,
    SecretStorageKind, default_keyring_chunk_limit, delete_api_key, delete_chunked_secret,
    ensure_no_keyring_policy_conflict, load_api_key, load_chunked_secret,
    load_encrypted_blob as load_protocol_encrypted_blob, remove_file_if_exists,
    resolve_secret_backend_policy, save_api_key,
    save_encrypted_blob as save_protocol_encrypted_blob, store_chunked_secret,
};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::XNonce;
use chacha20poly1305::aead::Generate;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::backend::build_rustls_http_client;

const KEYRING_USERNAME: &str = KEYRING_OIDC_USER;
const ENC_FILE_MAGIC: &[u8; 8] = b"AATOKv1\0";
const PKCE_CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

/// Subcommands for `aia auth`.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum AuthCmd {
    /// Authenticate via OIDC PKCE browser flow or `--device-code`.
    Login {
        /// Use RFC 8628 Device Authorization Grant instead of browser PKCE loopback.
        #[arg(long)]
        device_code: bool,
        /// Override `auth.issuer_url` from configuration.
        #[arg(long)]
        issuer_url: Option<String>,
        /// Override `auth.client_id` from configuration.
        #[arg(long)]
        client_id: Option<String>,
        /// Override `auth.audience` from configuration.
        #[arg(long)]
        audience: Option<String>,
    },
    /// Show current OIDC/local authentication status and token expiration.
    Status {
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Clear stored OIDC credentials from keyring and encrypted local fallback storage.
    Logout,
    /// Store an LLM provider API key according to OS policy (stdin only; never a CLI arg).
    SetKey {
        /// Key identifier (e.g. `GEMINI_API_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`).
        name: String,
    },
    /// Delete a stored LLM provider API key from OS keychain / encrypted secret storage.
    DeleteKey {
        /// Key identifier to delete.
        name: String,
    },
    /// Show which LLM provider API keys are available via env or OS secret storage (masked, never raw).
    KeyStatus {
        /// Specific key identifier to check (defaults to GEMINI/ANTHROPIC/OPENAI keys).
        #[arg(long)]
        name: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Retrieve the active `aia edge` JWT or mint an attenuated sandbox JWT via `auth.mint`.
    EdgeToken {
        /// Target subject identity when minting an attenuated sandbox token (e.g. `sandbox:kritika`).
        #[arg(long)]
        sub: Option<String>,
        /// Requested scope(s) for attenuated minting (repeatable; e.g. `--scope assistant:read`).
        #[arg(long = "scope")]
        scopes: Vec<String>,
        /// Token lifetime in seconds when minting (`60..=86400`).
        #[arg(long)]
        ttl_secs: Option<i64>,
        /// Print ONLY the raw JWT string to stdout (for `AA_EDGE_JWT` capture; default masks token).
        #[arg(long)]
        raw: bool,
        /// Emit machine-readable JSON metadata (masked token unless `--raw` is used).
        #[arg(long)]
        json: bool,
    },
}

/// Persisted OIDC token bundle zeroized automatically on drop.
#[derive(Debug, Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop, PartialEq, Eq)]
pub struct StoredTokens {
    /// OAuth2/OIDC bearer access token.
    pub access_token: String,
    /// Optional refresh token.
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Optional OIDC ID token.
    #[serde(default)]
    pub id_token: Option<String>,
    /// Token type label (typically `"Bearer"`).
    #[serde(default)]
    pub token_type: String,
    /// Access token expiration timestamp in Unix seconds (0 when unknown).
    #[serde(default)]
    pub expires_at_unix: i64,
    /// OIDC issuer URL that issued the tokens.
    pub issuer_url: String,
    /// OIDC client ID used for acquisition.
    pub client_id: String,
    /// Optional audience claim target.
    #[serde(default)]
    pub audience: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OidcDiscoveryDoc {
    #[serde(default)]
    authorization_endpoint: String,
    #[serde(default)]
    token_endpoint: String,
    #[serde(default)]
    device_authorization_endpoint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenEndpointResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct DeviceAuthResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[serde(default)]
    verification_uri_complete: Option<String>,
    #[serde(default = "default_device_expires")]
    expires_in: u64,
    #[serde(default = "default_device_interval")]
    interval: u64,
}

fn default_device_expires() -> u64 {
    600
}

fn default_device_interval() -> u64 {
    5
}

/// Returns the default path for the `0600` XChaCha20-Poly1305 encrypted token fallback file.
pub fn encrypted_token_fallback_path() -> PathBuf {
    resolve_state_dir().join("auth-tokens.enc")
}

/// Loads an unexpired bearer access token from `AA_AUTH_TOKEN`, or (when
/// `auth.mode == "oidc"`) from the OS keyring or encrypted local fallback file
/// without printing secret values.
pub fn load_active_bearer_token(config: &AssistantConfig) -> Option<String> {
    if let Ok(env_tok) = std::env::var("AA_AUTH_TOKEN") {
        let trimmed = env_tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if config.auth.mode != AuthMode::Oidc {
        return None;
    }
    let fallback = encrypted_token_fallback_path();
    let (tokens, _) = load_tokens_with_fallback(&fallback).ok()??;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    if tokens.expires_at_unix > 0 && tokens.expires_at_unix <= now {
        tracing::debug!("cached OIDC token is expired; run `aia auth login`");
        return None;
    }
    Some(tokens.access_token.clone())
}

/// Executes `aia auth <login|status|logout|set-key|delete-key|key-status|edge-token>`.
pub async fn run_auth_command(cmd: AuthCmd, config: &AssistantConfig) -> Result<()> {
    let fallback_path = encrypted_token_fallback_path();
    match cmd {
        AuthCmd::Login {
            device_code,
            issuer_url,
            client_id,
            audience,
        } => {
            let issuer = issuer_url
                .or_else(|| config.auth.issuer_url.clone())
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    anyhow!("auth.issuer_url is not configured (set via config or --issuer-url)")
                })?;
            let cid = client_id
                .or_else(|| config.auth.client_id.clone())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    anyhow!("auth.client_id is not configured (set via config or --client-id)")
                })?;
            let aud = audience
                .or_else(|| config.auth.audience.clone())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            let http = build_rustls_http_client(Duration::from_secs(15))?;
            let discovery_url = format!("{issuer}/.well-known/openid-configuration");
            let discovery: OidcDiscoveryDoc = http
                .get(&discovery_url)
                .send()
                .await
                .with_context(|| format!("failed fetching OIDC discovery from {discovery_url}"))?
                .error_for_status()
                .context("OIDC discovery endpoint returned error")?
                .json()
                .await
                .context("failed decoding OIDC discovery JSON")?;

            let scopes = if config.auth.scopes.is_empty() {
                "openid profile assistant:read assistant:write".to_string()
            } else {
                config.auth.scopes.join(" ")
            };

            let tokens = if device_code {
                login_device_code(&http, &discovery, &issuer, &cid, aud.as_deref(), &scopes).await?
            } else {
                login_pkce(&http, &discovery, &issuer, &cid, aud.as_deref(), &scopes).await?
            };

            let masked = mask_secret(&tokens.access_token);
            let stored_via = save_tokens_with_fallback(&tokens, &fallback_path)?;
            let storage_label = match stored_via {
                TokenStorageKind::Keyring => "OS keyring",
                TokenStorageKind::EncryptedFile => "XChaCha20-Poly1305 encrypted file (0600)",
            };
            println!("Authenticated with {issuer} (token {masked}, stored in {storage_label}).");
        }
        AuthCmd::Status { json } => {
            let loaded = load_tokens_with_fallback(&fallback_path)?;
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            match loaded {
                Some((tokens, storage)) => {
                    let expired = tokens.expires_at_unix > 0 && tokens.expires_at_unix <= now;
                    let claims = decode_jwt_display_claims(&tokens.access_token);
                    let storage_name = match storage {
                        TokenStorageKind::Keyring => "keyring",
                        TokenStorageKind::EncryptedFile => "encrypted_file",
                    };
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "authenticated": !expired,
                                "expired": expired,
                                "auth_mode": config.auth.mode.as_str(),
                                "storage": storage_name,
                                "issuer_url": tokens.issuer_url,
                                "client_id": tokens.client_id,
                                "token_masked": mask_secret(&tokens.access_token),
                                "expires_at_unix": tokens.expires_at_unix,
                                "subject": claims.sub,
                                "tenant": claims.tenant,
                            }))?
                        );
                    } else {
                        println!(
                            "Auth mode: {} | Status: {} | Storage: {} | Issuer: {} | Token: {}",
                            config.auth.mode.as_str(),
                            if expired { "expired" } else { "authenticated" },
                            storage_name,
                            tokens.issuer_url,
                            mask_secret(&tokens.access_token)
                        );
                        if let Some(sub) = claims.sub {
                            println!("Subject: {sub}");
                        }
                        if let Some(tenant) = claims.tenant {
                            println!("Tenant: {tenant}");
                        }
                    }
                }
                None => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "authenticated": false,
                                "auth_mode": config.auth.mode.as_str(),
                            }))?
                        );
                    } else {
                        println!(
                            "Auth mode: {} | Status: not logged in",
                            config.auth.mode.as_str()
                        );
                    }
                }
            }
        }
        AuthCmd::Logout => {
            clear_tokens(&fallback_path)?;
            println!("Cleared stored OIDC credentials.");
        }
        AuthCmd::SetKey { name } => {
            use std::io::Read;
            let account = name.trim();
            if account.is_empty() || account.chars().any(char::is_whitespace) {
                bail!(
                    "key name must be a non-empty identifier without whitespace (e.g. GEMINI_API_KEY)"
                );
            }
            let mut raw = Zeroizing::new(String::new());
            std::io::stdin()
                .take(16 * 1024)
                .read_to_string(&mut raw)
                .context("failed reading API key from stdin")?;
            let secret = Zeroizing::new(raw.trim().to_string());
            if secret.is_empty() {
                bail!(
                    "no key received on stdin; pipe the secret via stdin (e.g. `printf '%s' \"$KEY\" | aia auth set-key {account}`)"
                );
            }
            let stored_kind = save_api_key(account, secret.as_str())?;
            let storage_label = match stored_kind {
                SecretStorageKind::Keyring => format!("OS keychain (service `{KEYRING_SERVICE}`)"),
                SecretStorageKind::EncryptedFile => {
                    "XChaCha20-Poly1305 encrypted file (0600)".to_string()
                }
            };
            println!(
                "Stored {account} ({}) in {storage_label}.",
                mask_secret(secret.as_str())
            );
        }
        AuthCmd::DeleteKey { name } => {
            let account = name.trim();
            if account.is_empty() || account.chars().any(char::is_whitespace) {
                bail!("key name must be a non-empty identifier without whitespace");
            }
            if delete_api_key(account)? {
                println!("Deleted {account} from secret storage.");
            } else {
                println!("No stored credential removed for {account}.");
            }
        }
        AuthCmd::KeyStatus { name, json } => {
            let keys: Vec<String> = match name {
                Some(n) if !n.trim().is_empty() => vec![n.trim().to_string()],
                _ => vec![
                    "GEMINI_API_KEY".to_string(),
                    "ANTHROPIC_API_KEY".to_string(),
                    "OPENAI_API_KEY".to_string(),
                ],
            };
            let mut rows = Vec::new();
            for key_name in keys {
                let env_val = std::env::var(&key_name)
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let (source, masked) = if let Some(ref v) = env_val {
                    ("env", Some(mask_secret(v)))
                } else if let Some((secret, kind)) = load_api_key(&key_name)? {
                    let src = match kind {
                        SecretStorageKind::Keyring => "keyring",
                        SecretStorageKind::EncryptedFile => "encrypted_file",
                    };
                    (src, Some(mask_secret(secret.as_str())))
                } else {
                    ("missing", None)
                };
                rows.push(serde_json::json!({
                    "name": key_name,
                    "present": source != "missing",
                    "source": source,
                    "masked": masked,
                }));
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else {
                for row in &rows {
                    let name = row["name"].as_str().unwrap_or("");
                    let src = row["source"].as_str().unwrap_or("missing");
                    let mask = row["masked"].as_str().unwrap_or("-");
                    println!("{name}: {src} ({mask})");
                }
            }
        }
        AuthCmd::EdgeToken {
            sub,
            scopes,
            ttl_secs,
            raw,
            json,
        } => {
            use aa_edge::{
                MintEdgeTokenRequest, MintEdgeTokenResponse, edge_ws_call_with_reload,
                load_edge_bearer_token, resolve_edge_ca_path, resolve_edge_endpoint,
            };

            let wants_mint = sub.is_some() || !scopes.is_empty() || ttl_secs.is_some();
            if wants_mint {
                if scopes.is_empty() {
                    bail!(
                        "--scope is required when minting an attenuated edge token (e.g. --scope assistant:read)"
                    );
                }
                let caller_token = load_edge_bearer_token(config.auth.mode).ok_or_else(|| {
                    anyhow!(
                        "no active edge bearer JWT found to authorize minting; start `aia edge` or run `aia auth login`"
                    )
                })?;
                let endpoint = resolve_edge_endpoint(Some(&config.wrapper));
                let ca_path = resolve_edge_ca_path(Some(&config.wrapper));
                let timeout = Duration::from_millis(config.wrapper.request_timeout_ms.max(1_500));
                let req_body = MintEdgeTokenRequest {
                    subject: sub,
                    scopes,
                    teams: Vec::new(),
                    ttl_secs,
                };
                let mut first = true;
                let minted: MintEdgeTokenResponse = edge_ws_call_with_reload(
                    &endpoint,
                    Some(&ca_path),
                    || {
                        if first {
                            first = false;
                            Some(caller_token.clone())
                        } else {
                            load_edge_bearer_token(config.auth.mode)
                        }
                    },
                    true,
                    "auth.mint",
                    &req_body,
                    timeout,
                )
                .await?;

                if raw {
                    println!("{}", minted.token);
                } else if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ok": minted.ok,
                            "subject": minted.subject,
                            "tenant_id": minted.tenant_id,
                            "scopes": minted.scopes,
                            "expires_at_unix": minted.expires_at_unix,
                            "token_masked": mask_secret(&minted.token),
                        }))?
                    );
                } else {
                    println!(
                        "Minted edge JWT {} for {} (tenant={}, scopes=[{}], expires_at={}).",
                        mask_secret(&minted.token),
                        minted.subject,
                        minted.tenant_id,
                        minted.scopes.join(" "),
                        minted.expires_at_unix
                    );
                }
            } else {
                let token = load_edge_bearer_token(config.auth.mode).ok_or_else(|| {
                    anyhow!(
                        "no active edge session JWT found; start `aia edge` or run `aia auth login`"
                    )
                })?;
                if raw {
                    println!("{token}");
                } else if json {
                    let claims = decode_jwt_display_claims(&token);
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ok": true,
                            "auth_mode": config.auth.mode.as_str(),
                            "subject": claims.sub,
                            "tenant_id": claims.tenant,
                            "token_masked": mask_secret(&token),
                        }))?
                    );
                } else {
                    let claims = decode_jwt_display_claims(&token);
                    println!(
                        "Active edge JWT: {} (auth_mode={}, subject={}, tenant={}).",
                        mask_secret(&token),
                        config.auth.mode.as_str(),
                        claims.sub.as_deref().unwrap_or("<unknown>"),
                        claims.tenant.as_deref().unwrap_or("<unknown>"),
                    );
                }
            }
        }
    }
    Ok(())
}

async fn login_pkce(
    http: &reqwest::Client,
    discovery: &OidcDiscoveryDoc,
    issuer: &str,
    client_id: &str,
    audience: Option<&str>,
    scopes: &str,
) -> Result<StoredTokens> {
    if discovery.authorization_endpoint.trim().is_empty()
        || discovery.token_endpoint.trim().is_empty()
    {
        bail!("OIDC discovery missing authorization_endpoint or token_endpoint");
    }

    let verifier_bytes = random_bytes_48();
    let code_verifier = Zeroizing::new(URL_SAFE_NO_PAD.encode(*verifier_bytes));
    let challenge_digest = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(challenge_digest);
    let expected_state = URL_SAFE_NO_PAD.encode(&XNonce::generate()[..16]);

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("failed binding loopback PKCE callback listener")?;
    let local_port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{local_port}/callback");

    let mut auth_url = url::Url::parse(&discovery.authorization_endpoint)
        .context("invalid OIDC authorization_endpoint URL")?;
    {
        let mut qp = auth_url.query_pairs_mut();
        qp.append_pair("response_type", "code");
        qp.append_pair("client_id", client_id);
        qp.append_pair("redirect_uri", &redirect_uri);
        qp.append_pair("scope", scopes);
        qp.append_pair("state", &expected_state);
        qp.append_pair("code_challenge", &code_challenge);
        qp.append_pair("code_challenge_method", "S256");
        if let Some(aud) = audience {
            qp.append_pair("audience", aud);
        }
    }

    eprintln!("Open this URL in your browser to authenticate:\n  {auth_url}");

    let code = tokio::time::timeout(PKCE_CALLBACK_TIMEOUT, async {
        loop {
            let (stream, _) = listener.accept().await?;
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            let mut first_line = String::new();
            let n = reader.read_line(&mut first_line).await?;
            if n == 0 {
                continue;
            }
            let target = first_line.split_whitespace().nth(1).unwrap_or("/");
            if !target.starts_with("/callback") {
                let _ = write_half
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                    .await;
                continue;
            }

            let parsed_cb = url::Url::parse(&format!("http://127.0.0.1{target}"))
                .context("invalid callback query")?;
            let params: HashMap<String, String> = parsed_cb
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();

            if let Some(err_code) = params.get("error") {
                let desc = params.get("error_description").map(String::as_str).unwrap_or("");
                let html = "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<html><body><h3>Authentication failed</h3></body></html>";
                let _ = write_half.write_all(html.as_bytes()).await;
                bail!("OIDC authorization error `{err_code}`: {desc}");
            }

            let state_ok = params
                .get("state")
                .is_some_and(|s| s == &expected_state);
            if !state_ok {
                let _ = write_half
                    .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\nInvalid state")
                    .await;
                bail!("OIDC PKCE state parameter mismatch");
            }

            let code = params
                .get("code")
                .cloned()
                .ok_or_else(|| anyhow!("OIDC callback missing authorization code"))?;

            let html = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<html><body><h3>Authentication complete. You may close this window.</h3></body></html>";
            let _ = write_half.write_all(html.as_bytes()).await;
            let _ = write_half.flush().await;
            return Ok::<String, anyhow::Error>(code);
        }
    })
    .await
    .map_err(|_| anyhow!("OIDC PKCE browser login timed out"))??;

    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("client_id", client_id),
        ("code_verifier", code_verifier.as_str()),
    ];
    if let Some(aud) = audience {
        form.push(("audience", aud));
    }

    let encoded_form = encode_form_urlencoded(&form);
    let tok: TokenEndpointResponse = http
        .post(&discovery.token_endpoint)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(encoded_form)
        .send()
        .await
        .context("failed exchanging PKCE authorization code")?
        .error_for_status()
        .context("OIDC token endpoint rejected authorization code")?
        .json()
        .await
        .context("failed decoding OIDC token response")?;

    Ok(build_stored_tokens(tok, issuer, client_id, audience))
}

async fn login_device_code(
    http: &reqwest::Client,
    discovery: &OidcDiscoveryDoc,
    issuer: &str,
    client_id: &str,
    audience: Option<&str>,
    scopes: &str,
) -> Result<StoredTokens> {
    let device_endpoint = discovery
        .device_authorization_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("OIDC provider does not advertise device_authorization_endpoint"))?;

    let mut req_form = vec![("client_id", client_id), ("scope", scopes)];
    if let Some(aud) = audience {
        req_form.push(("audience", aud));
    }

    let encoded_req_form = encode_form_urlencoded(&req_form);
    let dev: DeviceAuthResponse = http
        .post(device_endpoint)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(encoded_req_form)
        .send()
        .await
        .context("failed starting OIDC device code authorization")?
        .error_for_status()
        .context("device authorization endpoint returned error")?
        .json()
        .await
        .context("failed decoding device authorization response")?;

    if let Some(ref complete) = dev.verification_uri_complete {
        eprintln!("Authenticate in your browser:\n  {complete}");
    } else {
        eprintln!(
            "Visit {} and enter user code: {}",
            dev.verification_uri, dev.user_code
        );
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(dev.expires_in.max(30));
    let mut poll_interval = Duration::from_secs(dev.interval.max(1));

    loop {
        if tokio::time::Instant::now() >= deadline {
            bail!("OIDC device code authorization expired before approval");
        }
        tokio::time::sleep(poll_interval).await;

        let poll_form = [
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("device_code", dev.device_code.as_str()),
            ("client_id", client_id),
        ];
        let encoded_poll_form = encode_form_urlencoded(&poll_form);
        let resp = http
            .post(&discovery.token_endpoint)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(encoded_poll_form)
            .send()
            .await
            .context("device token poll request failed")?;

        if resp.status().is_success() {
            let tok: TokenEndpointResponse = resp
                .json()
                .await
                .context("failed decoding device token response")?;
            return Ok(build_stored_tokens(tok, issuer, client_id, audience));
        }

        let err_json: serde_json::Value = resp.json().await.unwrap_or_default();
        let err_code = err_json
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown_error");
        match err_code {
            "authorization_pending" => continue,
            "slow_down" => {
                poll_interval += Duration::from_secs(5);
                continue;
            }
            other => {
                let desc = err_json
                    .get("error_description")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                bail!("device authorization failed `{other}`: {desc}");
            }
        }
    }
}

fn build_stored_tokens(
    tok: TokenEndpointResponse,
    issuer: &str,
    client_id: &str,
    audience: Option<&str>,
) -> StoredTokens {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let expires_at_unix = tok
        .expires_in
        .filter(|e| *e > 0)
        .map(|e| now.saturating_add(e))
        .unwrap_or(0);
    StoredTokens {
        access_token: tok.access_token,
        refresh_token: tok.refresh_token,
        id_token: tok.id_token,
        token_type: tok.token_type.unwrap_or_else(|| "Bearer".to_string()),
        expires_at_unix,
        issuer_url: issuer.to_string(),
        client_id: client_id.to_string(),
        audience: audience.map(ToString::to_string),
    }
}

/// Persists `tokens` according to OS policy: OS keychain on Linux/Windows
/// (failing loudly if unavailable), or `XChaCha20-Poly1305` `0600` file on macOS / `AA_NO_KEYRING=1`.
pub fn save_tokens_with_fallback(
    tokens: &StoredTokens,
    fallback_path: &Path,
) -> Result<TokenStorageKind> {
    ensure_no_keyring_policy_conflict()?;
    let policy = resolve_secret_backend_policy();
    save_tokens_with_store(tokens, fallback_path, policy, &OsKeychainStore)
}

/// Persists `tokens` using an explicit [`SecretBackendPolicy`] and [`KeychainStore`].
pub fn save_tokens_with_store<S: KeychainStore>(
    tokens: &StoredTokens,
    fallback_path: &Path,
    policy: SecretBackendPolicy,
    store: &S,
) -> Result<TokenStorageKind> {
    let serialized = Zeroizing::new(serde_json::to_string(tokens)?);
    match policy {
        SecretBackendPolicy::OsKeychain => {
            store_chunked_secret(
                store,
                KEYRING_SERVICE,
                KEYRING_USERNAME,
                &serialized,
                default_keyring_chunk_limit(),
            )?;
            remove_file_if_exists(fallback_path)?;
            Ok(TokenStorageKind::Keyring)
        }
        SecretBackendPolicy::LocalFiles => {
            save_encrypted_tokens_file(tokens, fallback_path)?;
            Ok(TokenStorageKind::EncryptedFile)
        }
    }
}

/// Loads [`StoredTokens`] according to OS policy (`OsKeychain` on Linux/Windows, `LocalFiles` on macOS).
pub fn load_tokens_with_fallback(
    fallback_path: &Path,
) -> Result<Option<(StoredTokens, TokenStorageKind)>> {
    ensure_no_keyring_policy_conflict()?;
    let policy = resolve_secret_backend_policy();
    load_tokens_with_store(fallback_path, policy, &OsKeychainStore)
}

/// Loads [`StoredTokens`] using an explicit [`SecretBackendPolicy`] and [`KeychainStore`].
pub fn load_tokens_with_store<S: KeychainStore>(
    fallback_path: &Path,
    policy: SecretBackendPolicy,
    store: &S,
) -> Result<Option<(StoredTokens, TokenStorageKind)>> {
    match policy {
        SecretBackendPolicy::OsKeychain => {
            let Some(raw) = load_chunked_secret(store, KEYRING_SERVICE, KEYRING_USERNAME)? else {
                return Ok(None);
            };
            let parsed: StoredTokens =
                serde_json::from_str(&raw).context("corrupted OIDC tokens in OS keychain")?;
            Ok(Some((parsed, TokenStorageKind::Keyring)))
        }
        SecretBackendPolicy::LocalFiles => {
            if let Some(tokens) = load_encrypted_tokens_file(fallback_path)? {
                return Ok(Some((tokens, TokenStorageKind::EncryptedFile)));
            }
            Ok(None)
        }
    }
}

/// Deletes stored tokens from the OS keyring (on non-macOS / keychain-enabled) and `fallback_path`.
pub fn clear_tokens(fallback_path: &Path) -> Result<()> {
    let policy = resolve_secret_backend_policy();
    clear_tokens_with_store(fallback_path, policy, &OsKeychainStore)
}

/// Deletes stored tokens using an explicit [`SecretBackendPolicy`] and [`KeychainStore`].
pub fn clear_tokens_with_store<S: KeychainStore>(
    fallback_path: &Path,
    policy: SecretBackendPolicy,
    store: &S,
) -> Result<()> {
    if policy == SecretBackendPolicy::OsKeychain {
        delete_chunked_secret(store, KEYRING_SERVICE, KEYRING_USERNAME)?;
    }
    remove_file_if_exists(fallback_path)?;
    Ok(())
}

/// Encrypts and atomically writes `tokens` to `path` (`0600`) using `XChaCha20-Poly1305`.
pub fn save_encrypted_tokens_file(tokens: &StoredTokens, path: &Path) -> Result<()> {
    let plaintext = Zeroizing::new(serde_json::to_vec(tokens)?);
    save_protocol_encrypted_blob(path, ENC_FILE_MAGIC, &plaintext)
        .map_err(|err| anyhow!("failed writing encrypted token fallback: {err}"))
}

/// Loads and decrypts [`StoredTokens`] from `path` using `XChaCha20-Poly1305`.
pub fn load_encrypted_tokens_file(path: &Path) -> Result<Option<StoredTokens>> {
    let Some(plaintext) = load_protocol_encrypted_blob(path, ENC_FILE_MAGIC)? else {
        return Ok(None);
    };
    let parsed: StoredTokens = serde_json::from_slice(&plaintext)?;
    Ok(Some(parsed))
}

fn encode_form_urlencoded(pairs: &[(&str, &str)]) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    ser.extend_pairs(pairs.iter().copied());
    ser.finish()
}

fn random_bytes_48() -> Zeroizing<[u8; 48]> {
    let mut buf = Zeroizing::new([0_u8; 48]);
    let n1 = XNonce::generate();
    let n2 = XNonce::generate();
    buf[..24].copy_from_slice(n1.as_slice());
    buf[24..].copy_from_slice(n2.as_slice());
    buf
}

#[derive(Default)]
struct JwtDisplayClaims {
    sub: Option<String>,
    tenant: Option<String>,
}

fn decode_jwt_display_claims(jwt: &str) -> JwtDisplayClaims {
    let Some(payload_b64) = jwt.split('.').nth(1) else {
        return JwtDisplayClaims::default();
    };
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload_b64) else {
        return JwtDisplayClaims::default();
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return JwtDisplayClaims::default();
    };
    JwtDisplayClaims {
        sub: val
            .get("sub")
            .and_then(serde_json::Value::as_str)
            .map(ToString::to_string),
        tenant: val
            .get("tenant")
            .and_then(serde_json::Value::as_str)
            .map(ToString::to_string),
    }
}
