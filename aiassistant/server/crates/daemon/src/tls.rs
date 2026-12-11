//! Pure-Rust TLS (`rustls` + `aws-lc-rs`) acceptor and Tonic `Connected` stream wrapper.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use rustls::RootCertStore;
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::server::Connected;
use tracing::{debug, warn};

use crate::error::DaemonError;

/// Connection metadata attached to incoming TLS-wrapped gRPC requests.
#[derive(Debug, Clone)]
pub struct TlsConnectInfo {
    /// Remote peer socket address.
    pub remote_addr: SocketAddr,
    /// Verified client certificate chain when mTLS client authentication is enabled.
    pub peer_certificates: Option<Vec<CertificateDer<'static>>>,
}

/// Async stream wrapper adapting `tokio_rustls::server::TlsStream<TcpStream>` to Tonic's `Connected`.
pub struct RustlsGrpcStream {
    inner: TlsStream<TcpStream>,
    remote_addr: SocketAddr,
}

impl RustlsGrpcStream {
    /// Returns the remote peer address for this TLS session.
    pub fn remote_addr(&self) -> SocketAddr {
        self.remote_addr
    }
}

impl Connected for RustlsGrpcStream {
    type ConnectInfo = TlsConnectInfo;

    fn connect_info(&self) -> Self::ConnectInfo {
        let peer_certificates = self
            .inner
            .get_ref()
            .1
            .peer_certificates()
            .map(|certs| certs.iter().map(|c| c.clone().into_owned()).collect());
        TlsConnectInfo {
            remote_addr: self.remote_addr,
            peer_certificates,
        }
    }
}

impl AsyncRead for RustlsGrpcStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for RustlsGrpcStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Loads PEM server certificate/key (ECC P-256 or RSA) and optional mTLS client CA into `TlsAcceptor`.
pub fn build_tls_acceptor(
    cert_path: &Path,
    key_path: &Path,
    client_ca_path: Option<&Path>,
) -> Result<TlsAcceptor, DaemonError> {
    if !cert_path.exists() {
        return Err(DaemonError::Tls(format!(
            "TLS certificate file does not exist: {}",
            cert_path.display()
        )));
    }
    if !key_path.exists() {
        return Err(DaemonError::Tls(format!(
            "TLS private key file does not exist: {}",
            key_path.display()
        )));
    }

    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_path)
        .map_err(|err| {
            DaemonError::Tls(format!(
                "failed reading TLS cert {}: {err}",
                cert_path.display()
            ))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| {
            DaemonError::Tls(format!(
                "invalid PEM certificate entry in {}: {err}",
                cert_path.display()
            ))
        })?;
    if certs.is_empty() {
        return Err(DaemonError::Tls(format!(
            "no certificates found in {}",
            cert_path.display()
        )));
    }

    let key = PrivateKeyDer::from_pem_file(key_path).map_err(|err| {
        DaemonError::Tls(format!(
            "failed loading private key {}: {err}",
            key_path.display()
        ))
    })?;

    let provider = Arc::new(aws_lc_rs::default_provider());
    let builder = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|err| DaemonError::Tls(format!("protocol configuration error: {err}")))?;

    let builder = match client_ca_path {
        Some(ca_path) => {
            if !ca_path.exists() {
                return Err(DaemonError::Tls(format!(
                    "mTLS client CA file does not exist: {}",
                    ca_path.display()
                )));
            }
            let ca_certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(ca_path)
                .map_err(|err| {
                    DaemonError::Tls(format!(
                        "failed reading client CA {}: {err}",
                        ca_path.display()
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|err| {
                    DaemonError::Tls(format!(
                        "invalid CA cert entry in {}: {err}",
                        ca_path.display()
                    ))
                })?;
            let mut roots = RootCertStore::empty();
            for ca in ca_certs {
                roots
                    .add(ca)
                    .map_err(|err| DaemonError::Tls(format!("invalid CA certificate: {err}")))?;
            }
            let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .map_err(|err| DaemonError::Tls(format!("client verifier error: {err}")))?;
            builder.with_client_cert_verifier(verifier)
        }
        None => builder.with_no_client_auth(),
    };

    let mut server_cfg = builder
        .with_single_cert(certs, key)
        .map_err(|err| DaemonError::Tls(format!("invalid TLS cert/key pair: {err}")))?;
    server_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    Ok(TlsAcceptor::from(Arc::new(server_cfg)))
}

/// Spawns a non-blocking TLS handshake accept loop over `listener`, returning a Tonic incoming stream.
pub fn spawn_tls_incoming(
    listener: TcpListener,
    acceptor: TlsAcceptor,
) -> (
    ReceiverStream<Result<RustlsGrpcStream, io::Error>>,
    tokio::task::JoinHandle<()>,
) {
    let (tx, rx) = mpsc::channel(64);
    let handle = tokio::spawn(async move {
        loop {
            let (tcp_stream, remote_addr) = match listener.accept().await {
                Ok(pair) => pair,
                Err(err) => {
                    warn!(error = %err, "TCP accept failed on TLS gRPC listener");
                    break;
                }
            };
            let acceptor_clone = acceptor.clone();
            let tx_clone = tx.clone();
            tokio::spawn(async move {
                match acceptor_clone.accept(tcp_stream).await {
                    Ok(tls_stream) => {
                        let wrapped = RustlsGrpcStream {
                            inner: tls_stream,
                            remote_addr,
                        };
                        let _ = tx_clone.send(Ok(wrapped)).await;
                    }
                    Err(err) => {
                        debug!(remote = %remote_addr, error = %err, "TLS handshake failed");
                    }
                }
            });
        }
    });
    (ReceiverStream::new(rx), handle)
}
