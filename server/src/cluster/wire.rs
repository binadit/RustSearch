//! Connections between members, plain or with mutual TLS 1.3. With TLS each
//! member proves by a certificate of the group's own authority which number
//! it has in which group. The shared secret is still checked afterwards.
#![allow(deprecated)] // the ring provider, see tls.rs
use super::{Failure, Member, NodeId};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject};
use std::{
    io::{self, Read, Write},
    path::Path,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tokio_rustls::{
    TlsAcceptor, TlsConnector, TlsStream,
    rustls::{
        ClientConfig, ClientConnection, RootCertStore, ServerConfig, StreamOwned,
        crypto::ring::default_provider, server::WebPkiClientVerifier, version::TLS13,
    },
};

const HANDSHAKE: Duration = Duration::from_secs(5);
const IO_WAIT: Duration = Duration::from_secs(30);

pub(super) struct Tls {
    client: Arc<ClientConfig>,
    server: Arc<ServerConfig>,
    group: [u8; 16],
}

/// The name a certificate must carry to speak for one member of one group.
fn name(group: &[u8; 16], id: NodeId) -> String {
    let group: String = group.iter().map(|b| format!("{b:02x}")).collect();
    format!("member-{id}.group-{group}")
}

fn speaks_for(cert: &CertificateDer<'_>, group: &[u8; 16], id: NodeId) -> bool {
    let Ok(name) = ServerName::try_from(name(group, id)) else {
        return false;
    };
    webpki::EndEntityCert::try_from(cert)
        .is_ok_and(|cert| cert.verify_is_valid_for_subject_name(&name).is_ok())
}

impl Tls {
    pub(super) fn load(
        cert: &Path,
        key: &Path,
        ca: &Path,
        group: [u8; 16],
        id: NodeId,
    ) -> Result<Self, Failure> {
        use std::os::unix::fs::MetadataExt;
        let read = |path: &Path| -> Result<Vec<CertificateDer<'static>>, Failure> {
            let chain = CertificateDer::pem_file_iter(path)
                .and_then(Iterator::collect::<Result<Vec<_>, _>>)
                .map_err(|e| format!("cannot read a cluster certificate: {e}"))?;
            if chain.is_empty() {
                return Err("a cluster certificate file holds no certificate".into());
            }
            Ok(chain)
        };
        let meta = key
            .symlink_metadata()
            .map_err(|_| "cannot read the cluster TLS key")?;
        if !meta.is_file() || meta.mode() & 0o7777 != 0o600 {
            return Err("cluster TLS key must be a regular file with mode 0600".into());
        }
        let secret = PrivateKeyDer::from_pem_file(key)
            .map_err(|e| format!("invalid cluster TLS key: {e}"))?;
        let chain = read(cert)?;
        let mut roots = RootCertStore::empty();
        for authority in read(ca)? {
            roots.add(authority)?;
        }
        let roots = Arc::new(roots);
        let provider = Arc::new(default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(roots.clone(), provider.clone()).build()?;
        // Refuse at the start what every other member would refuse later.
        let expected = name(&group, id);
        if !speaks_for(&chain[0], &group, id) {
            return Err(format!("the cluster certificate must name {expected}").into());
        }
        verifier
            .verify_client_cert(&chain[0], &chain[1..], UnixTime::now())
            .map_err(|e| format!("the cluster authority does not vouch for this member: {e}"))?;
        let server = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&TLS13])?
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain.clone(), secret.clone_key())
            .map_err(|e| format!("cluster TLS key and certificate do not match: {e}"))?;
        let client = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])?
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, secret)?;
        Ok(Self {
            client: Arc::new(client),
            server: Arc::new(server),
            group,
        })
    }
}

fn denied(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, reason)
}

/// One open connection to another member.
pub(super) enum Wire {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl Wire {
    /// The certificate that answers must be the intended member's.
    pub(super) async fn dial(tls: Option<&Tls>, member: Member) -> io::Result<Self> {
        let late = |_| io::Error::from(io::ErrorKind::TimedOut);
        let stream = tokio::time::timeout(Duration::from_secs(1), TcpStream::connect(member.peer))
            .await
            .map_err(late)??;
        let _ = stream.set_nodelay(true);
        let Some(tls) = tls else {
            return Ok(Self::Plain(stream));
        };
        let name = ServerName::try_from(name(&tls.group, member.id))
            .map_err(|_| denied("invalid member name"))?;
        let connect = TlsConnector::from(tls.client.clone()).connect(name, stream);
        let stream = tokio::time::timeout(HANDSHAKE, connect)
            .await
            .map_err(late)??;
        Ok(Self::Tls(Box::new(stream.into())))
    }

    /// Without a certificate of the group's authority nothing is read.
    pub(super) async fn accept(tls: Option<&Tls>, stream: TcpStream) -> io::Result<Self> {
        let Some(tls) = tls else {
            return Ok(Self::Plain(stream));
        };
        let accept = TlsAcceptor::from(tls.server.clone()).accept(stream);
        let stream = tokio::time::timeout(HANDSHAKE, accept)
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
        Ok(Self::Tls(Box::new(stream.into())))
    }

    /// Whether the other side may speak for this member.
    pub(super) fn proves(&self, tls: Option<&Tls>, id: NodeId) -> bool {
        match (self, tls) {
            (Self::Plain(_), None) => true,
            (Self::Tls(stream), Some(tls)) => stream
                .get_ref()
                .1
                .peer_certificates()
                .and_then(|chain| chain.first())
                .is_some_and(|cert| speaks_for(cert, &tls.group, id)),
            _ => false,
        }
    }

    /// Hand the connection to a blocking thread.
    pub(super) fn into_blocking(self) -> io::Result<Box<dyn Duplex>> {
        let settle = |stream: TcpStream| -> io::Result<std::net::TcpStream> {
            let stream = stream.into_std()?;
            stream.set_nonblocking(false)?;
            limited(stream)
        };
        Ok(match self {
            Self::Plain(stream) => Box::new(settle(stream)?),
            Self::Tls(stream) => match *stream {
                TlsStream::Server(stream) => {
                    let (stream, session) = stream.into_inner();
                    Box::new(StreamOwned::new(session, settle(stream)?))
                }
                TlsStream::Client(stream) => {
                    let (stream, session) = stream.into_inner();
                    Box::new(StreamOwned::new(session, settle(stream)?))
                }
            },
        })
    }
}

/// A blocking connection for one state transfer.
pub(super) trait Duplex: Read + Write + Send {}
impl<T: Read + Write + Send> Duplex for T {}

fn limited(stream: std::net::TcpStream) -> io::Result<std::net::TcpStream> {
    stream.set_read_timeout(Some(IO_WAIT))?;
    stream.set_write_timeout(Some(IO_WAIT))?;
    Ok(stream)
}

/// Like `dial` for a blocking thread. The first write or read shakes hands.
pub(super) fn connect(tls: Option<&Tls>, member: Member) -> io::Result<Box<dyn Duplex>> {
    let stream = limited(std::net::TcpStream::connect_timeout(
        &member.peer,
        Duration::from_secs(2),
    )?)?;
    let Some(tls) = tls else {
        return Ok(Box::new(stream));
    };
    let name = ServerName::try_from(name(&tls.group, member.id))
        .map_err(|_| denied("invalid member name"))?;
    let session = ClientConnection::new(tls.client.clone(), name).map_err(io::Error::other)?;
    Ok(Box::new(StreamOwned::new(session, stream)))
}

impl AsyncRead for Wire {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Wire {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const GROUP: [u8; 16] = [7; 16];

    struct Authority(Issuer<'static, KeyPair>, String);

    fn authority() -> Authority {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let pem = params.self_signed(&key).unwrap().pem();
        Authority(Issuer::new(params, key), pem)
    }

    fn member(authority: &Authority, group: [u8; 16], id: NodeId) -> Tls {
        let dir = tempfile::tempdir().unwrap();
        let [cert, key, ca] = ["cert", "key", "ca"].map(|name| dir.path().join(name));
        let own = KeyPair::generate().unwrap();
        let params = CertificateParams::new(vec![name(&group, id)]).unwrap();
        std::fs::write(&cert, params.signed_by(&own, &authority.0).unwrap().pem()).unwrap();
        std::fs::write(&ca, &authority.1).unwrap();
        std::fs::write(&key, own.serialize_pem()).unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        Tls::load(&cert, &key, &ca, group, id).unwrap()
    }

    /// Member 2 listens. Returns what each side gets from one connection.
    async fn meet(server: Option<&Tls>, client: Option<&Tls>, to: NodeId) -> (bool, Option<Wire>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = Member {
            id: to,
            peer: listener.local_addr().unwrap(),
            http: "127.0.0.1:1".parse().unwrap(),
        };
        let dialed = async {
            let mut wire = Wire::dial(client, target).await.ok()?;
            wire.write_all(b"hello").await.ok()?;
            wire.flush().await.ok()?;
            let mut answer = [0; 2];
            wire.read_exact(&mut answer).await.ok()?;
            (answer == *b"ok").then_some(())
        };
        let accepted = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut wire = Wire::accept(server, stream).await.ok()?;
            let mut greeting = [0; 5];
            wire.read_exact(&mut greeting).await.ok()?;
            wire.write_all(b"ok").await.ok()?;
            wire.flush().await.ok()?;
            (greeting == *b"hello").then_some(wire)
        };
        let (dialed, accepted) = tokio::join!(dialed, accepted);
        (dialed.is_some(), accepted)
    }

    #[tokio::test]
    async fn a_certificate_speaks_for_one_member_of_one_group() {
        let ours = authority();
        let (one, two) = (member(&ours, GROUP, 1), member(&ours, GROUP, 2));
        let (dialed, wire) = meet(Some(&two), Some(&one), 2).await;
        let wire = wire.unwrap();
        assert!(dialed);
        assert!(wire.proves(Some(&two), 1));
        // Member 1 cannot vote or write in the name of another member.
        for other in [2, 3, 11] {
            assert!(!wire.proves(Some(&two), other));
        }
        assert!(!wire.proves(None, 1));
        // The address answers, but not as the member that was dialed.
        assert!(!meet(Some(&two), Some(&one), 3).await.0);
        // The same authority may serve two groups. Their members stay apart.
        let stranger = member(&ours, [8; 16], 1);
        let (dialed, wire) = meet(Some(&two), Some(&stranger), 2).await;
        assert!(!dialed);
        assert!(wire.is_none_or(|wire| !wire.proves(Some(&two), 1)));
        // Another authority proves nothing in either direction.
        let forged = member(&authority(), GROUP, 1);
        for (server, client) in [(&two, &forged), (&forged, &two)] {
            let to = if std::ptr::eq(server, &two) { 2 } else { 1 };
            let (dialed, wire) = meet(Some(server), Some(client), to).await;
            assert!(!dialed && wire.is_none());
        }
        // A plain member and one with TLS never exchange a byte of content.
        for (server, client) in [(Some(&two), None), (None, Some(&one))] {
            let (dialed, wire) = meet(server, client, 2).await;
            assert!(!dialed && wire.is_none());
        }
        let (dialed, wire) = meet(None, None, 2).await;
        assert!(dialed && wire.unwrap().proves(None, 1));
    }
}
