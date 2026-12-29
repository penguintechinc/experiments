//! Unified OS-specific secret, token, API key, and private key storage policy.
//!
//! - **Non-macOS systems (Linux & Windows)**: stores all tokens, LLM/embedder API
//!   keys, and `aia edge` TLS private keys in the native OS keychain (`keyring`:
//!   Secret Service / Windows Credential Manager) by default, failing loudly when
//!   unavailable unless `AA_NO_KEYRING=1` (or `AA_EDGE_JWT_NO_KEYRING=1`) is set
//!   for headless CI/test environments.
//! - **macOS (`target_os = "macos"`)**: uses `0600` local (`XChaCha20-Poly1305`
//!   encrypted or private key) files by default to avoid Keychain ACL prompts on
//!   unsigned binaries until Apple binary signing CI is enabled (can be opted into
//!   OS Keychain explicitly via `AA_USE_MACOS_KEYCHAIN=1`).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, Generate};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// OS keyring service name shared across `aia`, `aia edge`, and `aa-server`.
pub const KEYRING_SERVICE: &str = "agentic-assistant";

/// OS keyring account storing the OIDC token bundle (`aia auth login`).
pub const KEYRING_OIDC_USER: &str = "oidc-tokens";

/// OS keyring account storing the active local `aia edge` session JWT.
pub const KEYRING_EDGE_JWT_USER: &str = "edge-jwt";

/// OS keyring account storing the `aia edge` local ECC P-256 CA private key PEM.
pub const KEYRING_EDGE_CA_KEY_USER: &str = "edge-ca-key";

/// OS keyring account storing the `aia edge` local ECC P-256 leaf TLS private key PEM.
pub const KEYRING_EDGE_LEAF_KEY_USER: &str = "edge-leaf-key";

/// Global opt-out for OS keyring (forces local `0600` files for headless CI/tests).
pub const ENV_NO_KEYRING: &str = "AA_NO_KEYRING";

/// Legacy edge-specific opt-out alias for [`ENV_NO_KEYRING`].
pub const ENV_EDGE_JWT_NO_KEYRING: &str = "AA_EDGE_JWT_NO_KEYRING";

/// Fail-closed opt-in forbidding fallback to local files when keychain is unreachable.
pub const ENV_EDGE_JWT_KEYRING_ONLY: &str = "AA_EDGE_JWT_KEYRING_ONLY";

/// Opt-in on macOS to use Apple Keychain once binaries are code-signed.
pub const ENV_USE_MACOS_KEYCHAIN: &str = "AA_USE_MACOS_KEYCHAIN";

/// Encrypted local API key map filename under the Agentic Assistant state directory.
pub const API_KEYS_FILE_NAME: &str = "api-keys.enc";

/// Safe per-entry UTF-8 byte ceiling so UTF-16LE encoding stays below Windows
/// Credential Manager's 2,560-byte `CRED_MAX_CREDENTIAL_BLOB_SIZE`.
pub const WINDOWS_KEYRING_CHUNK_THRESHOLD: usize = 1_100;

const API_KEYS_ENC_MAGIC: &[u8; 8] = b"AAKEYv1\0";
const MIN_CIPHER_OVERHEAD: usize = 8 + 24 + 24 + 16;

/// Resolved storage backend governing tokens, API keys, and edge TLS private keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretBackendPolicy {
    /// Store secrets in the OS keychain (`Secret Service` / `Credential Manager` / `Keychain`).
    OsKeychain,
    /// Store secrets in local `0600` files (`XChaCha20-Poly1305` for tokens/keys, `0600` PEM for TLS).
    LocalFiles,
}

/// Concrete storage backend reported by auth/status commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretStorageKind {
    /// Stored in the OS keyring (`Keychain` / `Secret Service` / `Credential Manager`).
    Keyring,
    /// Stored in `$XDG_STATE_HOME/agentic-assistant/*.enc` encrypted with `XChaCha20-Poly1305`.
    EncryptedFile,
}

/// Failures raised by OS keychain or encrypted file secret storage operations.
#[derive(Debug, thiserror::Error)]
pub enum SecretStoreError {
    /// OS keychain is unreachable, locked, or returned a backend failure.
    #[error("OS keychain unavailable: {0}")]
    KeychainUnavailable(String),

    /// Contradictory environment policy flags (`AA_EDGE_JWT_KEYRING_ONLY=1` with opt-out).
    #[error("conflicting secret storage policy: {0}")]
    PolicyConflict(String),

    /// `XChaCha20-Poly1305` encryption, decryption, or blob framing failure.
    #[error("secret encryption error: {0}")]
    Crypto(String),

    /// Local filesystem I/O failure.
    #[error("secret storage I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization/deserialization failure.
    #[error("secret serialization error: {0}")]
    Serialization(String),
}

/// Pure policy resolver parameterized so both macOS and non-macOS branches are unit-tested on any host.
pub const fn resolve_secret_backend_policy_for(
    is_macos: bool,
    no_keyring: bool,
    use_macos_keychain: bool,
) -> SecretBackendPolicy {
    if no_keyring {
        SecretBackendPolicy::LocalFiles
    } else if is_macos {
        if use_macos_keychain {
            SecretBackendPolicy::OsKeychain
        } else {
            SecretBackendPolicy::LocalFiles
        }
    } else {
        SecretBackendPolicy::OsKeychain
    }
}

fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|raw| matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true"))
}

/// Resolves the active secret storage backend policy for the current host and process env.
pub fn resolve_secret_backend_policy() -> SecretBackendPolicy {
    let no_keyring = env_flag_enabled(ENV_NO_KEYRING) || env_flag_enabled(ENV_EDGE_JWT_NO_KEYRING);
    let use_macos_keychain = env_flag_enabled(ENV_USE_MACOS_KEYCHAIN);
    resolve_secret_backend_policy_for(cfg!(target_os = "macos"), no_keyring, use_macos_keychain)
}

/// Fails loudly when mutually contradictory keyring flags are set simultaneously.
pub fn ensure_no_keyring_policy_conflict() -> Result<(), SecretStoreError> {
    if env_flag_enabled(ENV_EDGE_JWT_KEYRING_ONLY)
        && (env_flag_enabled(ENV_NO_KEYRING) || env_flag_enabled(ENV_EDGE_JWT_NO_KEYRING))
    {
        return Err(SecretStoreError::PolicyConflict(
            "AA_EDGE_JWT_KEYRING_ONLY=1 cannot be combined with AA_NO_KEYRING=1 or AA_EDGE_JWT_NO_KEYRING=1"
                .to_string(),
        ));
    }
    Ok(())
}

/// Returns the default maximum UTF-8 bytes per raw keyring entry on this OS (`Some(1100)` on Windows).
pub const fn default_keyring_chunk_limit() -> Option<usize> {
    if cfg!(target_os = "windows") {
        Some(WINDOWS_KEYRING_CHUNK_THRESHOLD)
    } else {
        None
    }
}

/// Abstraction over the OS keyring backend so tests can inject an in-memory store without D-Bus/ACL prompts.
pub trait KeychainStore {
    /// Reads a raw entry, returning `Ok(None)` when missing.
    fn get_raw(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, SecretStoreError>;

    /// Stores or overwrites a raw entry.
    fn set_raw(&self, service: &str, account: &str, secret: &str) -> Result<(), SecretStoreError>;

    /// Deletes an entry if present (`Ok(())` when absent).
    fn delete_raw(&self, service: &str, account: &str) -> Result<(), SecretStoreError>;
}

/// Default OS keychain backend backed by `keyring` (`Secret Service` / `Credential Manager` / `Keychain`).
#[derive(Debug, Default, Clone, Copy)]
pub struct OsKeychainStore;

fn keychain_unavailable_err(action: &str, account: &str, err: keyring::Error) -> SecretStoreError {
    SecretStoreError::KeychainUnavailable(format!(
        "failed {action} `{account}` in OS keychain: {err}; unlock your OS keychain (Secret Service / Credential Manager) or set {ENV_NO_KEYRING}=1 for headless local encrypted files"
    ))
}

impl KeychainStore for OsKeychainStore {
    fn get_raw(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, SecretStoreError> {
        let entry = keyring::Entry::new(service, account)
            .map_err(|err| keychain_unavailable_err("opening", account, err))?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(keychain_unavailable_err("reading", account, err)),
        }
    }

    fn set_raw(&self, service: &str, account: &str, secret: &str) -> Result<(), SecretStoreError> {
        let entry = keyring::Entry::new(service, account)
            .map_err(|err| keychain_unavailable_err("opening", account, err))?;
        entry
            .set_password(secret)
            .map_err(|err| keychain_unavailable_err("storing", account, err))
    }

    fn delete_raw(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        let entry = keyring::Entry::new(service, account)
            .map_err(|err| keychain_unavailable_err("opening", account, err))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(keychain_unavailable_err("deleting", account, err)),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChunkManifest {
    #[serde(rename = "__aa_keyring_chunks")]
    chunks: usize,
}

fn chunk_account_name(account: &str, index: usize) -> String {
    format!("{account}.part.{index}")
}

fn split_utf8_chunks(secret: &str, max_bytes: usize) -> Vec<&str> {
    let bound = max_bytes.max(4);
    let mut chunks = Vec::new();
    let mut start = 0;
    for (idx, ch) in secret.char_indices() {
        let ch_len = ch.len_utf8();
        if idx > start && (idx - start) + ch_len > bound {
            chunks.push(&secret[start..idx]);
            start = idx;
        }
    }
    if start < secret.len() || chunks.is_empty() {
        chunks.push(&secret[start..]);
    }
    chunks
}

fn parse_chunk_manifest(raw: &str) -> Option<usize> {
    let manifest: ChunkManifest = serde_json::from_str(raw.trim()).ok()?;
    (manifest.chunks > 0).then_some(manifest.chunks)
}

/// Stores `secret` in `store`, transparently chunking values exceeding `chunk_limit` bytes.
pub fn store_chunked_secret<S: KeychainStore>(
    store: &S,
    service: &str,
    account: &str,
    secret: &str,
    chunk_limit: Option<usize>,
) -> Result<(), SecretStoreError> {
    let previous_chunks = match store.get_raw(service, account)? {
        Some(existing) => parse_chunk_manifest(&existing).unwrap_or(0),
        None => 0,
    };

    if let Some(limit) = chunk_limit
        && secret.len() > limit
    {
        let parts = split_utf8_chunks(secret, limit);
        for (idx, part) in parts.iter().enumerate() {
            store.set_raw(service, &chunk_account_name(account, idx), part)?;
        }
        let manifest = serde_json::to_string(&ChunkManifest {
            chunks: parts.len(),
        })
        .map_err(|err| SecretStoreError::Serialization(err.to_string()))?;
        store.set_raw(service, account, &manifest)?;
        for idx in parts.len()..previous_chunks {
            store.delete_raw(service, &chunk_account_name(account, idx))?;
        }
        return Ok(());
    }

    store.set_raw(service, account, secret)?;
    for idx in 0..previous_chunks {
        store.delete_raw(service, &chunk_account_name(account, idx))?;
    }
    Ok(())
}

/// Loads `secret` from `store`, transparently reassembling chunked entries when present.
pub fn load_chunked_secret<S: KeychainStore>(
    store: &S,
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, SecretStoreError> {
    let Some(raw) = store.get_raw(service, account)? else {
        return Ok(None);
    };
    let Some(total) = parse_chunk_manifest(&raw) else {
        return Ok(Some(raw));
    };

    let mut assembled = Zeroizing::new(String::new());
    for idx in 0..total {
        let part_name = chunk_account_name(account, idx);
        let Some(part) = store.get_raw(service, &part_name)? else {
            return Err(SecretStoreError::KeychainUnavailable(format!(
                "missing chunk `{part_name}` while reconstructing `{account}`"
            )));
        };
        assembled.push_str(&part);
    }
    Ok(Some(assembled))
}

/// Deletes `account` and any associated `.part.N` chunks from `store`.
pub fn delete_chunked_secret<S: KeychainStore>(
    store: &S,
    service: &str,
    account: &str,
) -> Result<(), SecretStoreError> {
    let previous_chunks = match store.get_raw(service, account) {
        Ok(Some(existing)) => parse_chunk_manifest(&existing).unwrap_or(0),
        Ok(None) => 0,
        Err(err) => return Err(err),
    };
    for idx in 0..previous_chunks {
        store.delete_raw(service, &chunk_account_name(account, idx))?;
    }
    store.delete_raw(service, account)
}

/// Returns the current local user identifier string (`euid` on Unix, `%USERNAME%` fallback elsewhere).
pub fn current_local_user_id() -> String {
    #[cfg(unix)]
    {
        nix::unistd::geteuid().as_raw().to_string()
    }
    #[cfg(not(unix))]
    {
        std::env::var("USERNAME")
            .or_else(|_| std::env::var("USER"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "local".to_string())
    }
}

/// Resolves the Agentic Assistant state directory (`$XDG_STATE_HOME/agentic-assistant` or `~/.local/state/agentic-assistant`).
pub fn resolve_state_dir() -> PathBuf {
    if let Ok(state_home) = std::env::var("XDG_STATE_HOME") {
        let trimmed = state_home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("agentic-assistant");
        }
    }
    if let Some(dir) = dirs::state_dir() {
        return dir.join("agentic-assistant");
    }
    if let Some(home) = dirs::home_dir() {
        return home.join(".local/state/agentic-assistant");
    }
    let uid = current_local_user_id();
    std::env::temp_dir().join(format!("agentic-assistant-state-{uid}"))
}

/// Resolves the default local encrypted API key file path (`api-keys.enc`).
pub fn resolve_api_keys_file_path() -> PathBuf {
    resolve_state_dir().join(API_KEYS_FILE_NAME)
}

/// Ensures `dir` exists with `0700` permissions on Unix platforms.
pub fn ensure_private_dir(dir: &Path) -> Result<(), SecretStoreError> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Atomically writes `bytes` to `path` with `0700` parent dir and `0600` file permissions.
pub fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), SecretStoreError> {
    use std::io::Write;

    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let rand_suffix = hex::encode(&XNonce::generate()[..8]);
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("state"),
        rand_suffix
    ));

    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    if let Err(err) = file.write_all(bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    if let Err(err) = file.sync_all() {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

/// Derives the local `XChaCha20-Poly1305` wrapping key bound to host, user, and home directory.
pub fn derive_local_file_key(salt: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut hasher = Sha256::new();
    hasher.update(b"agentic-assistant:auth-fallback:v1:");
    hasher.update(salt);
    if let Ok(env_key) = std::env::var("AA_TOKEN_KEY") {
        hasher.update(env_key.as_bytes());
    }
    if let Ok(machine_id) = fs::read("/etc/machine-id") {
        hasher.update(&machine_id);
    }
    #[cfg(unix)]
    {
        let uid = nix::unistd::geteuid().as_raw();
        hasher.update(uid.to_le_bytes());
    }
    #[cfg(not(unix))]
    {
        if let Ok(comp) = std::env::var("COMPUTERNAME") {
            hasher.update(comp.as_bytes());
        }
        hasher.update(current_local_user_id().as_bytes());
    }
    if let Some(home) = dirs::home_dir() {
        hasher.update(home.to_string_lossy().as_bytes());
    }
    let digest = hasher.finalize();
    let mut out = Zeroizing::new([0_u8; 32]);
    out.copy_from_slice(&digest);
    out
}

/// Encrypts `plaintext` with `XChaCha20-Poly1305` and writes it atomically to `path` (`0600`).
pub fn save_encrypted_blob(
    path: &Path,
    magic: &[u8; 8],
    plaintext: &[u8],
) -> Result<(), SecretStoreError> {
    let salt = XNonce::generate();
    let nonce = XNonce::generate();
    let key = derive_local_file_key(salt.as_slice());

    let cipher = XChaCha20Poly1305::new((&*key).into());
    let ciphertext = cipher.encrypt(&nonce, plaintext).map_err(|_| {
        SecretStoreError::Crypto("XChaCha20-Poly1305 encryption failed".to_string())
    })?;

    let mut blob = Vec::with_capacity(magic.len() + 24 + 24 + ciphertext.len());
    blob.extend_from_slice(magic);
    blob.extend_from_slice(salt.as_slice());
    blob.extend_from_slice(nonce.as_slice());
    blob.extend_from_slice(&ciphertext);

    write_private_file_atomic(path, &blob)
}

/// Reads and decrypts an `XChaCha20-Poly1305` blob framed with `magic`, returning `Ok(None)` when absent.
pub fn load_encrypted_blob(
    path: &Path,
    magic: &[u8; 8],
) -> Result<Option<Zeroizing<Vec<u8>>>, SecretStoreError> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };

    if bytes.len() < MIN_CIPHER_OVERHEAD || &bytes[..magic.len()] != magic {
        return Err(SecretStoreError::Crypto(format!(
            "corrupted encrypted secret file {}",
            path.display()
        )));
    }
    let salt = &bytes[8..32];
    let nonce_bytes = &bytes[32..56];
    let ciphertext = &bytes[56..];

    let key = derive_local_file_key(salt);
    let cipher = XChaCha20Poly1305::new((&*key).into());
    let nonce = XNonce::try_from(nonce_bytes)
        .map_err(|_| SecretStoreError::Crypto("invalid XNonce length".to_string()))?;
    let plaintext = cipher
        .decrypt(&nonce, ciphertext)
        .map_err(|_| SecretStoreError::Crypto(format!("failed decrypting {}", path.display())))?;
    Ok(Some(Zeroizing::new(plaintext)))
}

/// Removes `path` if it exists, ignoring `NotFound`.
pub fn remove_file_if_exists(path: &Path) -> Result<(), SecretStoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

#[derive(Default, Serialize, Deserialize)]
struct ApiKeysMap(BTreeMap<String, String>);

impl Zeroize for ApiKeysMap {
    fn zeroize(&mut self) {
        for value in self.0.values_mut() {
            value.zeroize();
        }
        self.0.clear();
    }
}

impl ZeroizeOnDrop for ApiKeysMap {}

fn load_api_keys_map(path: &Path) -> Result<ApiKeysMap, SecretStoreError> {
    let Some(plaintext) = load_encrypted_blob(path, API_KEYS_ENC_MAGIC)? else {
        return Ok(ApiKeysMap::default());
    };
    let parsed: BTreeMap<String, String> = serde_json::from_slice(&plaintext)
        .map_err(|err| SecretStoreError::Serialization(err.to_string()))?;
    Ok(ApiKeysMap(parsed))
}

fn save_api_keys_map(path: &Path, map: &ApiKeysMap) -> Result<(), SecretStoreError> {
    if map.0.is_empty() {
        return remove_file_if_exists(path);
    }
    let bytes = Zeroizing::new(
        serde_json::to_vec(&map.0)
            .map_err(|err| SecretStoreError::Serialization(err.to_string()))?,
    );
    save_encrypted_blob(path, API_KEYS_ENC_MAGIC, &bytes)
}

/// Stores an API key according to `policy` (`OsKeychain` on Linux/Windows, `0600` encrypted file on macOS).
pub fn save_api_key_with_store<S: KeychainStore>(
    account: &str,
    secret: &str,
    api_keys_path: &Path,
    policy: SecretBackendPolicy,
    store: &S,
) -> Result<SecretStorageKind, SecretStoreError> {
    match policy {
        SecretBackendPolicy::OsKeychain => {
            store_chunked_secret(
                store,
                KEYRING_SERVICE,
                account,
                secret,
                default_keyring_chunk_limit(),
            )?;
            if api_keys_path.exists()
                && let Ok(mut disk_map) = load_api_keys_map(api_keys_path)
                && disk_map.0.remove(account).is_some()
            {
                save_api_keys_map(api_keys_path, &disk_map)?;
            }
            Ok(SecretStorageKind::Keyring)
        }
        SecretBackendPolicy::LocalFiles => {
            let mut disk_map = load_api_keys_map(api_keys_path)?;
            disk_map.0.insert(account.to_string(), secret.to_string());
            save_api_keys_map(api_keys_path, &disk_map)?;
            Ok(SecretStorageKind::EncryptedFile)
        }
    }
}

/// Loads an API key according to `policy` and reports which backend held it.
pub fn load_api_key_with_store<S: KeychainStore>(
    account: &str,
    api_keys_path: &Path,
    policy: SecretBackendPolicy,
    store: &S,
) -> Result<Option<(Zeroizing<String>, SecretStorageKind)>, SecretStoreError> {
    match policy {
        SecretBackendPolicy::OsKeychain => {
            if let Some(secret) = load_chunked_secret(store, KEYRING_SERVICE, account)? {
                let trimmed = secret.trim().to_string();
                if !trimmed.is_empty() {
                    return Ok(Some((Zeroizing::new(trimmed), SecretStorageKind::Keyring)));
                }
            }
            if api_keys_path.exists()
                && let Some(val) = load_api_keys_map(api_keys_path)?.0.get(account)
            {
                let trimmed = val.trim().to_string();
                if !trimmed.is_empty() {
                    return Ok(Some((
                        Zeroizing::new(trimmed),
                        SecretStorageKind::EncryptedFile,
                    )));
                }
            }
            Ok(None)
        }
        SecretBackendPolicy::LocalFiles => {
            if let Some(val) = load_api_keys_map(api_keys_path)?.0.get(account) {
                let trimmed = val.trim().to_string();
                if !trimmed.is_empty() {
                    return Ok(Some((
                        Zeroizing::new(trimmed),
                        SecretStorageKind::EncryptedFile,
                    )));
                }
            }
            Ok(None)
        }
    }
}

/// Deletes an API key from the active backend (and prunes any legacy `api-keys.enc` copy).
pub fn delete_api_key_with_store<S: KeychainStore>(
    account: &str,
    api_keys_path: &Path,
    policy: SecretBackendPolicy,
    store: &S,
) -> Result<bool, SecretStoreError> {
    let mut removed = false;
    if policy == SecretBackendPolicy::OsKeychain {
        if load_chunked_secret(store, KEYRING_SERVICE, account)?.is_some() {
            removed = true;
        }
        delete_chunked_secret(store, KEYRING_SERVICE, account)?;
    }
    if api_keys_path.exists() {
        let mut disk_map = load_api_keys_map(api_keys_path)?;
        if disk_map.0.remove(account).is_some() {
            removed = true;
            save_api_keys_map(api_keys_path, &disk_map)?;
        }
    }
    Ok(removed)
}

/// Stores an API key using the active OS backend policy.
pub fn save_api_key(account: &str, secret: &str) -> Result<SecretStorageKind, SecretStoreError> {
    ensure_no_keyring_policy_conflict()?;
    let policy = resolve_secret_backend_policy();
    let path = resolve_api_keys_file_path();
    save_api_key_with_store(account, secret, &path, policy, &OsKeychainStore)
}

/// Loads an API key using the active OS backend policy.
pub fn load_api_key(
    account: &str,
) -> Result<Option<(Zeroizing<String>, SecretStorageKind)>, SecretStoreError> {
    ensure_no_keyring_policy_conflict()?;
    let policy = resolve_secret_backend_policy();
    let path = resolve_api_keys_file_path();
    load_api_key_with_store(account, &path, policy, &OsKeychainStore)
}

/// Deletes an API key using the active OS backend policy.
pub fn delete_api_key(account: &str) -> Result<bool, SecretStoreError> {
    ensure_no_keyring_policy_conflict()?;
    let policy = resolve_secret_backend_policy();
    let path = resolve_api_keys_file_path();
    delete_api_key_with_store(account, &path, policy, &OsKeychainStore)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use tempfile::TempDir;

    #[derive(Default)]
    struct MockKeychain {
        entries: RefCell<BTreeMap<(String, String), String>>,
        fail_all: bool,
    }

    impl KeychainStore for MockKeychain {
        fn get_raw(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Option<Zeroizing<String>>, SecretStoreError> {
            if self.fail_all {
                return Err(SecretStoreError::KeychainUnavailable(
                    "mock D-Bus offline".to_string(),
                ));
            }
            Ok(self
                .entries
                .borrow()
                .get(&(service.to_string(), account.to_string()))
                .cloned()
                .map(Zeroizing::new))
        }

        fn set_raw(
            &self,
            service: &str,
            account: &str,
            secret: &str,
        ) -> Result<(), SecretStoreError> {
            if self.fail_all {
                return Err(SecretStoreError::KeychainUnavailable(
                    "mock D-Bus offline".to_string(),
                ));
            }
            self.entries.borrow_mut().insert(
                (service.to_string(), account.to_string()),
                secret.to_string(),
            );
            Ok(())
        }

        fn delete_raw(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
            if self.fail_all {
                return Err(SecretStoreError::KeychainUnavailable(
                    "mock D-Bus offline".to_string(),
                ));
            }
            self.entries
                .borrow_mut()
                .remove(&(service.to_string(), account.to_string()));
            Ok(())
        }
    }

    #[test]
    fn os_secret_backend_policy_matches_macos_and_non_macos_rules() {
        assert_eq!(
            resolve_secret_backend_policy_for(true, false, false),
            SecretBackendPolicy::LocalFiles
        );
        assert_eq!(
            resolve_secret_backend_policy_for(true, false, true),
            SecretBackendPolicy::OsKeychain
        );
        assert_eq!(
            resolve_secret_backend_policy_for(true, true, true),
            SecretBackendPolicy::LocalFiles
        );
        assert_eq!(
            resolve_secret_backend_policy_for(false, false, false),
            SecretBackendPolicy::OsKeychain
        );
        assert_eq!(
            resolve_secret_backend_policy_for(false, true, false),
            SecretBackendPolicy::LocalFiles
        );
    }

    #[test]
    fn chunked_secret_roundtrips_and_cleans_up_parts() {
        let store = MockKeychain::default();
        let big = "a".repeat(250);
        store_chunked_secret(&store, KEYRING_SERVICE, "oidc-tokens", &big, Some(64)).unwrap();
        assert_eq!(
            store
                .entries
                .borrow()
                .keys()
                .filter(|(_, k)| k.starts_with("oidc-tokens.part."))
                .count(),
            4
        );
        let loaded = load_chunked_secret(&store, KEYRING_SERVICE, "oidc-tokens")
            .unwrap()
            .unwrap();
        assert_eq!(loaded.as_str(), big);

        // Overwriting with a short secret removes stale `.part.N` entries.
        store_chunked_secret(&store, KEYRING_SERVICE, "oidc-tokens", "short", Some(64)).unwrap();
        assert_eq!(
            store
                .entries
                .borrow()
                .keys()
                .filter(|(_, k)| k.starts_with("oidc-tokens.part."))
                .count(),
            0
        );
        assert_eq!(
            load_chunked_secret(&store, KEYRING_SERVICE, "oidc-tokens")
                .unwrap()
                .unwrap()
                .as_str(),
            "short"
        );

        // Multi-byte UTF-8 boundary split check.
        let unicode = "🔐🔑🛡️".repeat(20);
        store_chunked_secret(&store, KEYRING_SERVICE, "u", &unicode, Some(10)).unwrap();
        assert_eq!(
            load_chunked_secret(&store, KEYRING_SERVICE, "u")
                .unwrap()
                .unwrap()
                .as_str(),
            unicode
        );
        delete_chunked_secret(&store, KEYRING_SERVICE, "u").unwrap();
        assert!(
            load_chunked_secret(&store, KEYRING_SERVICE, "u")
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .entries
                .borrow()
                .keys()
                .all(|(_, k)| !k.starts_with("u"))
        );
    }

    #[test]
    fn api_key_policy_stores_in_keychain_on_non_macos_and_encrypted_file_on_macos() {
        let dir = TempDir::new().unwrap();
        let keys_path = dir.path().join("api-keys.enc");

        // macOS default (LocalFiles): never touches OS keychain, encrypts 0600 on disk.
        let broken_store = MockKeychain {
            fail_all: true,
            ..Default::default()
        };
        let stored_kind = save_api_key_with_store(
            "GEMINI_API_KEY",
            "dummy-gem-1234",
            &keys_path,
            SecretBackendPolicy::LocalFiles,
            &broken_store,
        )
        .unwrap();
        assert_eq!(stored_kind, SecretStorageKind::EncryptedFile);
        assert!(keys_path.is_file());
        let disk_bytes = fs::read(&keys_path).unwrap();
        assert!(!String::from_utf8_lossy(&disk_bytes).contains("dummy-gem-1234"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&keys_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let (val, src) = load_api_key_with_store(
            "GEMINI_API_KEY",
            &keys_path,
            SecretBackendPolicy::LocalFiles,
            &broken_store,
        )
        .unwrap()
        .unwrap();
        assert_eq!(val.as_str(), "dummy-gem-1234");
        assert_eq!(src, SecretStorageKind::EncryptedFile);

        // Non-macOS (OsKeychain): fails loudly if keychain is unavailable.
        let fail_err = save_api_key_with_store(
            "OPENAI_API_KEY",
            "dummy-oai-9999",
            &keys_path,
            SecretBackendPolicy::OsKeychain,
            &broken_store,
        )
        .unwrap_err();
        assert!(matches!(fail_err, SecretStoreError::KeychainUnavailable(_)));

        // Non-macOS (OsKeychain): stores in keychain and removes disk copy on save.
        let working_store = MockKeychain::default();
        let migrated_kind = save_api_key_with_store(
            "GEMINI_API_KEY",
            "dummy-gem-new",
            &keys_path,
            SecretBackendPolicy::OsKeychain,
            &working_store,
        )
        .unwrap();
        assert_eq!(migrated_kind, SecretStorageKind::Keyring);
        assert!(
            !keys_path.exists(),
            "last entry migrated out of api-keys.enc should remove file from disk"
        );
        let (kval, ksrc) = load_api_key_with_store(
            "GEMINI_API_KEY",
            &keys_path,
            SecretBackendPolicy::OsKeychain,
            &working_store,
        )
        .unwrap()
        .unwrap();
        assert_eq!(kval.as_str(), "dummy-gem-new");
        assert_eq!(ksrc, SecretStorageKind::Keyring);
        assert!(
            delete_api_key_with_store(
                "GEMINI_API_KEY",
                &keys_path,
                SecretBackendPolicy::OsKeychain,
                &working_store,
            )
            .unwrap()
        );
        assert!(
            load_api_key_with_store(
                "GEMINI_API_KEY",
                &keys_path,
                SecretBackendPolicy::OsKeychain,
                &working_store,
            )
            .unwrap()
            .is_none()
        );
    }
}
