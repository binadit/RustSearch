#![allow(deprecated)] // the ring provider, see server/src/tls.rs
use rcgen::{CertifiedKey, generate_simple_self_signed};
use rustsearch_server::tls::{Listener, load};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};

fn write(dir: &Path, name: &str, text: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path
}

fn connector(cert: &CertifiedKey<rcgen::KeyPair>) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    roots.add(cert.cert.der().clone()).unwrap();
    let config = ClientConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

async fn get(connector: &TlsConnector, port: u16, path: &str) -> String {
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let name = ServerName::try_from("localhost").unwrap();
    let mut tls = connector.connect(name, tcp).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    tls.read_to_string(&mut reply).await.unwrap();
    reply
}

#[tokio::test]
async fn serves_https_and_survives_stalled_and_plain_clients() {
    let dir = tempfile::tempdir().unwrap();
    let cert = generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert_path = write(dir.path(), "cert.pem", &cert.cert.pem());
    let key_path = write(dir.path(), "key.pem", &cert.signing_key.serialize_pem());
    let acceptor = load(&cert_path, &key_path).unwrap();
    let app = rustsearch_server::app(&dir.path().join("data")).unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(Listener::new(tcp, acceptor), app).await });

    // A connection that never starts a handshake must not block others.
    let _stalled = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    // Plain HTTP on the TLS port gets no HTTP answer.
    let mut plain = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    plain
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let mut buffer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), plain.read_to_end(&mut buffer)).await;
    assert!(!buffer.starts_with(b"HTTP/1.1 200"));

    let connector = connector(&cert);
    let reply = tokio::time::timeout(Duration::from_secs(5), get(&connector, port, "/healthz"))
        .await
        .expect("a stalled client blocked the listener");
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");

    // A client that does not trust the certificate is refused.
    let other = generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let refused = crate::connector(&other)
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await;
    assert!(refused.is_err());
    // The server keeps answering after the failed handshakes.
    assert!(
        get(&connector, port, "/healthz")
            .await
            .starts_with("HTTP/1.1 200")
    );
}

#[test]
fn refuses_missing_mismatched_and_malformed_files() {
    let dir = tempfile::tempdir().unwrap();
    let one = generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let two = generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert = write(dir.path(), "cert.pem", &one.cert.pem());
    let key = write(dir.path(), "key.pem", &one.signing_key.serialize_pem());
    let wrong = write(dir.path(), "wrong.pem", &two.signing_key.serialize_pem());
    let empty = write(dir.path(), "empty.pem", "");
    let junk = write(
        dir.path(),
        "junk.pem",
        "-----BEGIN CERTIFICATE-----\nnot base64\n",
    );
    assert!(load(&cert, &key).is_ok());
    assert!(load(&cert, &wrong).is_err(), "a key of another certificate");
    assert!(load(&key, &key).is_err(), "a key in place of a certificate");
    assert!(
        load(&cert, &cert).is_err(),
        "a certificate in place of a key"
    );
    assert!(load(&empty, &key).is_err());
    assert!(load(&junk, &key).is_err());
    assert!(load(&dir.path().join("absent.pem"), &key).is_err());
    assert!(load(&cert, &dir.path().join("absent.pem")).is_err());
}
