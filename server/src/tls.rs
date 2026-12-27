//! HTTPS with rustls and the ring provider. Handshakes run in their own
//! tasks with a deadline, so a client that never finishes one cannot hold
//! up the listener. A failed handshake closes only that connection.
//! The ring provider builds for the static Linux releases without extra
//! tools. It offers no post-quantum key exchange, which rustls flags as
//! deprecated.
#![allow(deprecated)]
use std::{error::Error, io, net::SocketAddr, path::Path, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc},
};
use tokio_rustls::{
    TlsAcceptor, TlsConnector,
    rustls::{
        ClientConfig, RootCertStore, ServerConfig,
        crypto::ring::default_provider,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
    server::TlsStream,
};

const HANDSHAKE: Duration = Duration::from_secs(10);
const PENDING: usize = 256;

/// Read a PEM certificate chain and its private key. Refuses a key that
/// does not belong to the first certificate.
pub fn load(cert: &Path, key: &Path) -> Result<TlsAcceptor, Box<dyn Error>> {
    let chain = CertificateDer::pem_file_iter(cert)
        .map_err(|e| format!("cannot read TLS certificate: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("invalid TLS certificate: {e}"))?;
    if chain.is_empty() {
        return Err("the TLS certificate file holds no certificate".into());
    }
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("invalid TLS key: {e}"))?;
    let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|e| format!("TLS key and certificate do not match: {e}"))?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Connect only to servers with a certificate of this PEM authority.
pub fn trust(authority: &Path) -> Result<TlsConnector, Box<dyn Error + Send + Sync>> {
    client(authority).map(TlsConnector::from)
}

/// The same for a connection outside the asynchronous runtime.
pub(crate) fn client(authority: &Path) -> Result<Arc<ClientConfig>, Box<dyn Error + Send + Sync>> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(authority)
        .map_err(|e| format!("cannot read the TLS authority: {e}"))?
    {
        roots.add(cert.map_err(|e| format!("invalid TLS authority: {e}"))?)?;
    }
    if roots.is_empty() {
        return Err("the TLS authority file holds no certificate".into());
    }
    let config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// A listener for `axum::serve` that yields only completed TLS sessions.
pub struct Listener {
    ready: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    local: io::Result<SocketAddr>,
}

impl Listener {
    pub fn new(tcp: TcpListener, acceptor: TlsAcceptor) -> Self {
        let local = tcp.local_addr();
        let (sender, ready) = mpsc::channel(PENDING);
        let pending = Arc::new(Semaphore::new(PENDING));
        tokio::spawn(async move {
            loop {
                let Ok(permit) = pending.clone().acquire_owned().await else {
                    return;
                };
                let (stream, peer) = match tcp.accept().await {
                    Ok(accepted) => accepted,
                    // Out of descriptors or similar: wait instead of spinning.
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let (acceptor, ready) = (acceptor.clone(), sender.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Ok(Ok(tls)) =
                        tokio::time::timeout(HANDSHAKE, acceptor.accept(stream)).await
                    {
                        let _ = ready.send((tls, peer)).await;
                    }
                });
                if sender.is_closed() {
                    return;
                }
            }
        });
        Self { ready, local }
    }
}

impl axum::serve::Listener for Listener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.ready.recv().await {
            Some(accepted) => accepted,
            // The accept task only stops when this receiver is gone.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.local
            .as_ref()
            .map(|a| *a)
            .map_err(|e| io::Error::new(e.kind(), e.to_string()))
    }
}
