//! Pure-Rust local ECC P-256 CA and leaf TLS provisioning (`rcgen` + `rustls` +
//! `aws-lc-rs` + `webpki-roots`) for `aia edge` HTTPS WebSocket transport.
//!
//! Private keys (`edge-ca-key` and `edge-leaf-key`) follow the OS secret storage policy:
//! OS keychain (`keyring`) on non-macOS systems by default, and `0600` local key files
//! on macOS (or when `AA_NO_KEYRING=1` / explicit `--tls-key` overrides are supplied).

use std::fmt;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use aa_protocol::secrets::{
    KEYRING_EDGE_CA_KEY_USER, KEYRING_EDGE_LEAF_KEY_USER, KEYRING_SERVICE, KeychainStore,
    OsKeychainStore, SecretBackendPolicy, SecretStoreError, default_keyring_chunk_limit,
    ensure_no_keyring_policy_conflict, load_chunked_secret, remove_file_if_exists,
    resolve_secret_backend_policy, store_chunked_secret,
};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, SanType,
};
use rustls::RootCertStore;
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use time::{Duration as TimeDuration, OffsetDateTime};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use zeroize::Zeroizing;

use crate::error::EdgeError;
use crate::paths::{
    ensure_private_dir, resolve_edge_tls_dir, write_private_atomic, write_public_atomic,
};

const CA_VALIDITY_DAYS: i64 = 365;
const LEAF_VALIDITY_DAYS: i64 = 90;
const LEAF_MAX_REUSE_AGE: Duration = Duration::from_secs(60 * 24 * 60 * 60);

/// Backing storage mechanism used for `aia edge` TLS private keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeTlsKeyStorage {
    /// Stored in the OS keychain (`Secret Service` / `Credential Manager` / `Keychain`).
    Keyring,
    /// Stored as a `0600` PEM file on local disk (macOS default or `AA_NO_KEYRING=1`).
    LocalFile,
    /// Explicitly supplied `--tls-cert` + `--tls-key` file paths.
    ExplicitOverride,
}

/// Resolved TLS artifacts for `aia edge`, holding public cert paths and zeroized in-memory leaf key PEM.
#[derive(Clone)]
pub struct EdgeTlsMaterial {
    /// Local CA public certificate PEM (`0644` when auto-generated).
    pub ca_cert_path: PathBuf,
    /// Server leaf certificate PEM (`0644` when auto-generated).
    pub cert_path: PathBuf,
    /// Server leaf private key PEM path when persisted on disk (`None` when stored in OS keychain).
    pub key_path: Option<PathBuf>,
    /// Server leaf private key PEM bytes held strictly zeroized in process memory.
    pub leaf_key_pem: Zeroizing<String>,
    /// Where the edge private keys are persisted.
    pub key_storage: EdgeTlsKeyStorage,
}

impl fmt::Debug for EdgeTlsMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EdgeTlsMaterial")
            .field("ca_cert_path", &self.ca_cert_path)
            .field("cert_path", &self.cert_path)
            .field("key_path", &self.key_path)
            .field("leaf_key_pem", &"[REDACTED]")
            .field("key_storage", &self.key_storage)
            .finish()
    }
}

fn map_secret_tls_err(err: SecretStoreError) -> EdgeError {
    match err {
        SecretStoreError::Io(io_err) => EdgeError::Io(io_err),
        other => EdgeError::Tls(other.to_string()),
    }
}

/// Installs the process-wide `rustls` `aws-lc-rs` crypto provider once.
pub fn ensure_rustls_crypto_provider() {
    static PROVIDER_READY: OnceLock<()> = OnceLock::new();
    PROVIDER_READY.get_or_init(|| {
        let _ = aws_lc_rs::default_provider().install_default();
    });
}

/// Ensures local ECC P-256 TLS material exists for `aia edge` using the default state TLS directory
/// and the OS-appropriate secret storage policy.
pub fn ensure_edge_tls_material(
    cert_override: Option<&Path>,
    key_override: Option<&Path>,
    ca_override: Option<&Path>,
    extra_san_ips: &[IpAddr],
) -> Result<EdgeTlsMaterial, EdgeError> {
    ensure_no_keyring_policy_conflict().map_err(map_secret_tls_err)?;
    let tls_dir = resolve_edge_tls_dir();
    let policy = resolve_secret_backend_policy();
    ensure_edge_tls_material_with_store(
        &tls_dir,
        cert_override,
        key_override,
        ca_override,
        extra_san_ips,
        policy,
        &OsKeychainStore,
    )
}

/// Ensures local ECC P-256 TLS material exists under `tls_dir` using `LocalFiles` policy
/// (intended for deterministic hermetic tests under `TempDir` without mutating host keychains).
pub fn ensure_edge_tls_material_in_dir(
    tls_dir: &Path,
    cert_override: Option<&Path>,
    key_override: Option<&Path>,
    ca_override: Option<&Path>,
    extra_san_ips: &[IpAddr],
) -> Result<EdgeTlsMaterial, EdgeError> {
    ensure_edge_tls_material_with_store(
        tls_dir,
        cert_override,
        key_override,
        ca_override,
        extra_san_ips,
        SecretBackendPolicy::LocalFiles,
        &OsKeychainStore,
    )
}

/// Ensures local ECC P-256 TLS material exists under `tls_dir` with explicit backend policy and store.
///
/// When `cert_override` and `key_override` are both supplied, validates their presence
/// and returns them without generating local files. Supplying only one of cert/key fails loudly.
pub fn ensure_edge_tls_material_with_store<S: KeychainStore>(
    tls_dir: &Path,
    cert_override: Option<&Path>,
    key_override: Option<&Path>,
    ca_override: Option<&Path>,
    extra_san_ips: &[IpAddr],
    policy: SecretBackendPolicy,
    store: &S,
) -> Result<EdgeTlsMaterial, EdgeError> {
    ensure_rustls_crypto_provider();

    match (cert_override, key_override) {
        (Some(cert_path), Some(key_path)) => {
            if !cert_path.exists() {
                return Err(EdgeError::Tls(format!(
                    "configured edge TLS certificate does not exist: {}",
                    cert_path.display()
                )));
            }
            if !key_path.exists() {
                return Err(EdgeError::Tls(format!(
                    "configured edge TLS private key does not exist: {}",
                    key_path.display()
                )));
            }
            let leaf_key_pem = Zeroizing::new(fs::read_to_string(key_path).map_err(|err| {
                EdgeError::Tls(format!(
                    "failed reading configured edge TLS private key {}: {err}",
                    key_path.display()
                ))
            })?);
            let _ = load_certificates(cert_path)?;
            let _ = parse_private_key_pem(&leaf_key_pem)?;
            let ca_cert_path = ca_override
                .map(Path::to_path_buf)
                .unwrap_or_else(|| cert_path.to_path_buf());
            return Ok(EdgeTlsMaterial {
                ca_cert_path,
                cert_path: cert_path.to_path_buf(),
                key_path: Some(key_path.to_path_buf()),
                leaf_key_pem,
                key_storage: EdgeTlsKeyStorage::ExplicitOverride,
            });
        }
        (Some(_), None) | (None, Some(_)) => {
            return Err(EdgeError::Tls(
                "edge TLS cert and key overrides must both be provided together".to_string(),
            ));
        }
        (None, None) => {}
    }

    ensure_private_dir(tls_dir)?;

    let ca_cert_path = ca_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| tls_dir.join("edge-ca.pem"));
    let ca_key_path = tls_dir.join("edge-ca.key");
    let cert_path = tls_dir.join("edge-cert.pem");
    let key_path = tls_dir.join("edge-key.pem");

    match policy {
        SecretBackendPolicy::OsKeychain => {
            let ca_key_pem = ensure_ca_material_keychain(&ca_cert_path, &ca_key_path, store)?;
            let existing_leaf_key =
                load_chunked_secret(store, KEYRING_SERVICE, KEYRING_EDGE_LEAF_KEY_USER)
                    .map_err(map_secret_tls_err)?;

            let reusable_leaf = if extra_san_ips.is_empty()
                && cert_path.exists()
                && is_fresh_file(&cert_path, LEAF_MAX_REUSE_AGE)
            {
                if let Some(kc_leaf) = existing_leaf_key
                    && build_edge_tls_acceptor_from_pem(&cert_path, &kc_leaf).is_ok()
                {
                    Some(kc_leaf)
                } else if key_path.exists() {
                    let disk_leaf =
                        Zeroizing::new(fs::read_to_string(&key_path).map_err(|err| {
                            EdgeError::Tls(format!(
                                "failed reading legacy edge TLS leaf key {}: {err}",
                                key_path.display()
                            ))
                        })?);
                    if build_edge_tls_acceptor_from_pem(&cert_path, &disk_leaf).is_ok() {
                        store_chunked_secret(
                            store,
                            KEYRING_SERVICE,
                            KEYRING_EDGE_LEAF_KEY_USER,
                            &disk_leaf,
                            default_keyring_chunk_limit(),
                        )
                        .map_err(map_secret_tls_err)?;
                        Some(disk_leaf)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

            let leaf_key_pem = match reusable_leaf {
                Some(pem) => pem,
                None => {
                    let ca_key = KeyPair::from_pem(&ca_key_pem).map_err(|err| {
                        EdgeError::Tls(format!("invalid edge CA private key: {err}"))
                    })?;
                    let ca_params = local_ca_params()?;
                    let issuer = Issuer::new(ca_params, ca_key);
                    let (leaf_cert_pem, new_leaf_key) = generate_leaf_cert(&issuer, extra_san_ips)?;
                    store_chunked_secret(
                        store,
                        KEYRING_SERVICE,
                        KEYRING_EDGE_LEAF_KEY_USER,
                        &new_leaf_key,
                        default_keyring_chunk_limit(),
                    )
                    .map_err(map_secret_tls_err)?;
                    write_public_atomic(&cert_path, leaf_cert_pem.as_bytes())?;
                    new_leaf_key
                }
            };

            // Remove any un-keychained disk key files once keychain storage is active.
            remove_file_if_exists(&ca_key_path).map_err(map_secret_tls_err)?;
            remove_file_if_exists(&key_path).map_err(map_secret_tls_err)?;

            Ok(EdgeTlsMaterial {
                ca_cert_path,
                cert_path,
                key_path: None,
                leaf_key_pem,
                key_storage: EdgeTlsKeyStorage::Keyring,
            })
        }
        SecretBackendPolicy::LocalFiles => {
            let ca_key_pem = if ca_cert_path.exists() && ca_key_path.exists() {
                Zeroizing::new(fs::read_to_string(&ca_key_path).map_err(|err| {
                    EdgeError::Tls(format!(
                        "failed reading edge CA key {}: {err}",
                        ca_key_path.display()
                    ))
                })?)
            } else {
                let (cert_pem, key_pem) = generate_local_ca()?;
                write_public_atomic(&ca_cert_path, cert_pem.as_bytes())?;
                write_private_atomic(&ca_key_path, key_pem.as_bytes())?;
                key_pem
            };

            let reusable_leaf = if extra_san_ips.is_empty()
                && cert_path.exists()
                && key_path.exists()
                && is_fresh_file(&cert_path, LEAF_MAX_REUSE_AGE)
            {
                let disk_leaf = Zeroizing::new(fs::read_to_string(&key_path).map_err(|err| {
                    EdgeError::Tls(format!(
                        "failed reading edge leaf key {}: {err}",
                        key_path.display()
                    ))
                })?);
                if build_edge_tls_acceptor_from_pem(&cert_path, &disk_leaf).is_ok() {
                    Some(disk_leaf)
                } else {
                    None
                }
            } else {
                None
            };

            let leaf_key_pem = match reusable_leaf {
                Some(pem) => pem,
                None => {
                    let ca_key = KeyPair::from_pem(&ca_key_pem).map_err(|err| {
                        EdgeError::Tls(format!("invalid edge CA private key: {err}"))
                    })?;
                    let ca_params = local_ca_params()?;
                    let issuer = Issuer::new(ca_params, ca_key);
                    let (leaf_cert_pem, new_leaf_key) = generate_leaf_cert(&issuer, extra_san_ips)?;
                    write_public_atomic(&cert_path, leaf_cert_pem.as_bytes())?;
                    write_private_atomic(&key_path, new_leaf_key.as_bytes())?;
                    new_leaf_key
                }
            };

            Ok(EdgeTlsMaterial {
                ca_cert_path,
                cert_path,
                key_path: Some(key_path),
                leaf_key_pem,
                key_storage: EdgeTlsKeyStorage::LocalFile,
            })
        }
    }
}

fn ensure_ca_material_keychain<S: KeychainStore>(
    ca_cert_path: &Path,
    ca_key_path: &Path,
    store: &S,
) -> Result<Zeroizing<String>, EdgeError> {
    if ca_cert_path.exists() {
        if let Some(kc_ca_key) =
            load_chunked_secret(store, KEYRING_SERVICE, KEYRING_EDGE_CA_KEY_USER)
                .map_err(map_secret_tls_err)?
            && KeyPair::from_pem(&kc_ca_key).is_ok()
        {
            return Ok(kc_ca_key);
        }
        if ca_key_path.exists() {
            let disk_ca_key = Zeroizing::new(fs::read_to_string(ca_key_path).map_err(|err| {
                EdgeError::Tls(format!(
                    "failed reading legacy edge CA key {}: {err}",
                    ca_key_path.display()
                ))
            })?);
            let _ = KeyPair::from_pem(&disk_ca_key).map_err(|err| {
                EdgeError::Tls(format!(
                    "invalid legacy edge CA key {}: {err}",
                    ca_key_path.display()
                ))
            })?;
            store_chunked_secret(
                store,
                KEYRING_SERVICE,
                KEYRING_EDGE_CA_KEY_USER,
                &disk_ca_key,
                default_keyring_chunk_limit(),
            )
            .map_err(map_secret_tls_err)?;
            return Ok(disk_ca_key);
        }
    } else {
        // Still probe keychain availability loudly before generating new CA material.
        let _ = load_chunked_secret(store, KEYRING_SERVICE, KEYRING_EDGE_CA_KEY_USER)
            .map_err(map_secret_tls_err)?;
    }

    let (ca_cert_pem, ca_key_pem) = generate_local_ca()?;
    store_chunked_secret(
        store,
        KEYRING_SERVICE,
        KEYRING_EDGE_CA_KEY_USER,
        &ca_key_pem,
        default_keyring_chunk_limit(),
    )
    .map_err(map_secret_tls_err)?;
    write_public_atomic(ca_cert_path, ca_cert_pem.as_bytes())?;
    Ok(ca_key_pem)
}

fn is_fresh_file(path: &Path, max_age: Duration) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    let Ok(age) = modified.elapsed() else {
        return false;
    };
    age <= max_age
}

fn local_ca_params() -> Result<CertificateParams, EdgeError> {
    let now = OffsetDateTime::now_utc();
    let mut ca_params = CertificateParams::new(Vec::new())
        .map_err(|err| EdgeError::Tls(format!("failed building CA params: {err}")))?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "Agentic Assistant Local Edge CA");
    ca_params.distinguished_name = dn;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    ca_params.not_before = now - TimeDuration::minutes(5);
    ca_params.not_after = now + TimeDuration::days(CA_VALIDITY_DAYS);
    Ok(ca_params)
}

fn generate_local_ca() -> Result<(String, Zeroizing<String>), EdgeError> {
    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|err| EdgeError::Tls(format!("failed generating ECC P-256 CA key: {err}")))?;
    let ca_params = local_ca_params()?;
    let ca_cert = ca_params
        .self_signed(&ca_key)
        .map_err(|err| EdgeError::Tls(format!("failed self-signing edge CA cert: {err}")))?;
    let key_pem = Zeroizing::new(ca_key.serialize_pem());
    Ok((ca_cert.pem(), key_pem))
}

fn generate_leaf_cert(
    issuer: &Issuer<'_, KeyPair>,
    extra_san_ips: &[IpAddr],
) -> Result<(String, Zeroizing<String>), EdgeError> {
    let leaf_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|err| EdgeError::Tls(format!("failed generating ECC P-256 leaf key: {err}")))?;
    let now = OffsetDateTime::now_utc();

    let mut leaf_params = CertificateParams::new(vec![
        "localhost".to_string(),
        "host.openshell.internal".to_string(),
        "host.docker.internal".to_string(),
    ])
    .map_err(|err| EdgeError::Tls(format!("failed building leaf SAN params: {err}")))?;

    let mut san_ips: Vec<IpAddr> = vec![
        IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
    ];
    for ip in extra_san_ips {
        if !san_ips.contains(ip) {
            san_ips.push(*ip);
        }
    }
    for ip in san_ips {
        leaf_params.subject_alt_names.push(SanType::IpAddress(ip));
    }

    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "Agentic Assistant Edge Localhost");
    leaf_params.distinguished_name = dn;
    leaf_params.is_ca = IsCa::NoCa;
    leaf_params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf_params.not_before = now - TimeDuration::minutes(5);
    leaf_params.not_after = now + TimeDuration::days(LEAF_VALIDITY_DAYS);

    let leaf_cert = leaf_params
        .signed_by(&leaf_key, issuer)
        .map_err(|err| EdgeError::Tls(format!("failed signing edge leaf cert: {err}")))?;
    let key_pem = Zeroizing::new(leaf_key.serialize_pem());
    Ok((leaf_cert.pem(), key_pem))
}

fn load_certificates(cert_path: &Path) -> Result<Vec<CertificateDer<'static>>, EdgeError> {
    if !cert_path.exists() {
        return Err(EdgeError::Tls(format!(
            "TLS certificate file does not exist: {}",
            cert_path.display()
        )));
    }
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_path)
        .map_err(|err| {
            EdgeError::Tls(format!(
                "failed reading TLS cert {}: {err}",
                cert_path.display()
            ))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| {
            EdgeError::Tls(format!(
                "invalid PEM certificate entry in {}: {err}",
                cert_path.display()
            ))
        })?;
    if certs.is_empty() {
        return Err(EdgeError::Tls(format!(
            "no certificates found in {}",
            cert_path.display()
        )));
    }
    Ok(certs)
}

fn parse_private_key_pem(key_pem: &str) -> Result<PrivateKeyDer<'static>, EdgeError> {
    PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
        .map_err(|err| EdgeError::Tls(format!("failed parsing TLS private key PEM: {err}")))
}

/// Builds a pure-Rust `tokio_rustls::TlsAcceptor` from a certificate path and in-memory PEM private key.
pub fn build_edge_tls_acceptor_from_pem(
    cert_path: &Path,
    key_pem: &str,
) -> Result<TlsAcceptor, EdgeError> {
    ensure_rustls_crypto_provider();
    let certs = load_certificates(cert_path)?;
    let key = parse_private_key_pem(key_pem)?;
    let provider = Arc::new(aws_lc_rs::default_provider());
    let mut server_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|err| EdgeError::Tls(format!("TLS protocol error: {err}")))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|err| EdgeError::Tls(format!("invalid TLS cert/key pair: {err}")))?;
    server_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(server_cfg)))
}

/// Builds a pure-Rust `tokio_rustls::TlsAcceptor` from resolved [`EdgeTlsMaterial`] without reading keys from disk.
pub fn build_edge_tls_acceptor_from_material(
    material: &EdgeTlsMaterial,
) -> Result<TlsAcceptor, EdgeError> {
    build_edge_tls_acceptor_from_pem(&material.cert_path, &material.leaf_key_pem)
}

/// Builds a pure-Rust `tokio_rustls::TlsAcceptor` using `aws-lc-rs` and TLS 1.2/1.3 from disk paths.
pub fn build_edge_tls_acceptor(
    cert_path: &Path,
    key_path: &Path,
) -> Result<TlsAcceptor, EdgeError> {
    if !key_path.exists() {
        return Err(EdgeError::Tls(format!(
            "TLS private key file does not exist: {}",
            key_path.display()
        )));
    }
    let key_pem = Zeroizing::new(fs::read_to_string(key_path).map_err(|err| {
        EdgeError::Tls(format!(
            "failed loading TLS private key {}: {err}",
            key_path.display()
        ))
    })?);
    build_edge_tls_acceptor_from_pem(cert_path, &key_pem)
}

/// Builds a strict `tokio_rustls::TlsConnector` trusting `webpki-roots` plus an optional
/// local edge CA certificate PEM (`ca_path`). Never disables certificate verification.
pub fn build_edge_tls_connector(ca_path: Option<&Path>) -> Result<TlsConnector, EdgeError> {
    ensure_rustls_crypto_provider();
    let mut root_store = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    if let Some(path) = ca_path
        && path.exists()
    {
        let ca_certs = load_certificates(path)?;
        for cert in ca_certs {
            root_store
                .add(cert)
                .map_err(|err| EdgeError::Tls(format!("invalid edge CA certificate: {err}")))?;
        }
    }
    let provider = Arc::new(aws_lc_rs::default_provider());
    let client_cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|err| EdgeError::Tls(format!("TLS client protocol error: {err}")))?
        .with_root_certificates(root_store)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(client_cfg)))
}
