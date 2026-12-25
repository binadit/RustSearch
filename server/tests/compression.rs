use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use flate2::{Compression, write::GzEncoder};
use rustsearch_server::app;
use serde_json::Value;
use std::io::Write;
use tower::ServiceExt;

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

async fn send(
    api: &Router,
    method: &str,
    path: &str,
    encodings: &[&str],
    body: Vec<u8>,
    status: u16,
) -> Vec<u8> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(
            header::CONTENT_TYPE,
            if path.ends_with("_bulk") {
                "application/x-ndjson"
            } else {
                "application/json"
            },
        )
        .header(header::CONTENT_LENGTH, body.len());
    for name in encodings {
        builder = builder.header(header::CONTENT_ENCODING, *name);
    }
    let req = builder.body(Body::from(body)).unwrap();
    let response = api.clone().oneshot(req).await.unwrap();
    let code = response.status();
    let data = to_bytes(response.into_body(), 65536).await.unwrap();
    assert_eq!(
        code,
        status,
        "{method} {path}: {}",
        String::from_utf8_lossy(&data)
    );
    data.to_vec()
}

#[tokio::test]
async fn gzip_json_and_bulk_leave_plain_requests_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    send(
        &api,
        "PUT",
        "/tickets/_doc/a",
        &["GZip"],
        gzip(br#"{"subject":"printer"}"#),
        201,
    )
    .await;
    let bulk = b"{\"index\":{\"_id\":\"b\"}}\n{\"subject\":\"scanner\"}\n";
    send(&api, "POST", "/tickets/_bulk", &["gzip"], gzip(bulk), 200).await;
    for encodings in [vec![], vec!["identity"], vec!["gzip"]] {
        let body = if encodings == ["gzip"] {
            gzip(b"{}")
        } else {
            b"{}".to_vec()
        };
        let reply = send(&api, "POST", "/tickets/_count", &encodings, body, 200).await;
        assert_eq!(serde_json::from_slice::<Value>(&reply).unwrap()["count"], 2);
    }
}

#[tokio::test]
async fn invalid_encodings_and_gzip_corruption_never_reach_writes() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let path = "/tickets/_doc/a";
    let doc = br#"{"subject":"printer"}"#;
    let good = gzip(doc);
    let mut crc = good.clone();
    let trailer = crc.len() - 8;
    crc[trailer] ^= 1;
    for data in [
        Vec::new(),
        doc.to_vec(),
        crc,
        good[..good.len() - 1].to_vec(),
        [good.as_slice(), b"extra"].concat(),
        [good.as_slice(), good.as_slice()].concat(),
    ] {
        send(&api, "PUT", path, &["gzip"], data, 400).await;
    }
    for encodings in [
        vec!["br"],
        vec!["gzip, identity"],
        vec!["gzip", "gzip"],
        vec!["identity", "br"],
    ] {
        send(&api, "PUT", path, &encodings, doc.to_vec(), 415).await;
    }
    send(&api, "GET", "/tickets", &[], Vec::new(), 404).await;
}

#[tokio::test]
async fn compressed_and_expanded_limits_reject_even_valid_json_before_execution() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (path, limit) in [
        ("/_reindex", 16 * 1024),
        ("/_aliases", 128 * 1024),
        ("/_index_template/_simulate_index/catalog", 1024),
        ("/_index_template/catalog", 128 * 1024),
        ("/_index_template/_simulate", 128 * 1024),
        ("/_index_template/_simulate/catalog", 128 * 1024),
        ("/_count", 64 * 1024),
        ("/_flush", 1024),
        ("/_segments", 1024),
        ("/tickets/_segments", 1024),
        ("/tickets/_flush", 1024),
        ("/_analyze", 64 * 1024),
        ("/tickets/_analyze", 64 * 1024),
        ("/tickets/_msearch", 1024 * 1024),
        ("/_msearch", 1024 * 1024),
        ("/tickets/_search", 8 * 1024 * 1024),
    ] {
        let mut bytes = vec![b' '; limit + 1];
        bytes[..2].copy_from_slice(b"{}");
        let compressed = gzip(&bytes);
        assert!(compressed.len() < limit);
        send(&api, "POST", path, &["gzip"], compressed, 413).await;
        send(&api, "POST", path, &["gzip"], bytes, 413).await;
    }
    send(
        &api,
        "GET",
        "/_alias/live",
        &["gzip"],
        gzip(&[b' '; 1025]),
        413,
    )
    .await;
    for (method, path) in [
        ("GET", "/_data_stream"),
        ("GET", "/_data_stream/events"),
        ("PUT", "/_data_stream/events"),
    ] {
        send(&api, method, path, &["gzip"], gzip(&[b' '; 1025]), 413).await;
    }
    let mut doc = br#"{"subject":"printer"}"#.to_vec();
    doc.resize(8 * 1024 * 1024, b' ');
    send(&api, "PUT", "/tickets/_doc/a", &["gzip"], gzip(&doc), 201).await;
}
