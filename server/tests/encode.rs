use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header},
    response::Response,
};
use flate2::read::GzDecoder;
use rustsearch_server::app;
use serde_json::{Value, json};
use std::io::Read;
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, accept: &[&str], body: &str) -> Response {
    let mut req = Request::builder().method(method).uri(path).header(
        header::CONTENT_TYPE,
        if path.ends_with("_msearch") {
            "application/x-ndjson"
        } else {
            "application/json"
        },
    );
    for value in accept {
        req = req.header(header::ACCEPT_ENCODING, *value);
    }
    api.clone()
        .oneshot(req.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap()
}

async fn decode(response: Response, gzip: bool) -> Value {
    assert_eq!(response.status(), 200);
    let headers = response.headers();
    assert_eq!(headers[header::VARY], "Accept-Encoding");
    assert_eq!(
        headers
            .get(header::CONTENT_ENCODING)
            .map(|h| h.to_str().unwrap()),
        gzip.then_some("gzip")
    );
    let length = headers
        .get(header::CONTENT_LENGTH)
        .map(|h| h.to_str().unwrap().parse::<usize>().unwrap());
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    if gzip {
        assert_eq!(length, Some(bytes.len()));
        let mut output = Vec::new();
        GzDecoder::new(bytes.as_ref())
            .read_to_end(&mut output)
            .unwrap();
        serde_json::from_slice(&output).unwrap()
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

#[tokio::test]
async fn quality_wildcards_multiple_lines_and_plain_responses() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let doc = json!({"name":"text ".repeat(1200)});
    let path = "/products/_source/a";
    assert_eq!(
        call(&api, "PUT", "/products/_doc/a", &["gzip"], &doc.to_string())
            .await
            .status(),
        201
    );
    for (headers, gzip) in [
        (vec![], false),
        (vec![""], false),
        (vec!["br"], false),
        (vec!["gzip"], true),
        (vec!["br", "GZip;Q=0.123"], true),
        (vec!["*;q=0.5"], true),
        (vec!["*;q=1, gzip;q=0"], false),
        (vec!["gzip;q=1.001"], false),
        (vec!["gzip;q=0.1234"], false),
        (vec!["gzip;q=0.9, identity;q=1"], false),
        (vec!["identity;q=0.1,gzip;q=0.2"], true),
        (vec!["gzip;q=0.000", "gzip"], false),
    ] {
        let response = call(&api, "GET", path, &headers, "").await;
        assert_eq!(decode(response, gzip).await, doc, "{headers:?}");
    }
}

#[tokio::test]
async fn mandatory_gzip_supports_small_reads_and_rejects_writes_before_execution() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let required = ["gzip, identity;q=0"];
    let path = "/products/_doc/a";
    for headers in [&required, &["br, *;q=0"], &["identity;q=0,gzip;q=0"]] {
        assert_eq!(
            call(&api, "PUT", path, headers, "{\"n\":1}").await.status(),
            406
        );
    }
    assert_eq!(call(&api, "GET", "/products", &[], "").await.status(), 404);
    assert_eq!(
        call(&api, "PUT", path, &[], "{\"n\":1}").await.status(),
        201
    );
    for (route, body) in [
        ("/products/_search", "{}"),
        ("/_count", "{}"),
        ("/products/_mget", r#"{"ids":["a"]}"#),
        ("/products/_msearch", "{}\n{}\n"),
        ("/_index_template/_simulate_index/products", ""),
        ("/_analyze", r#"{"text":"short"}"#),
        ("/_mget", r#"{"docs":[{"_index":"products","_id":"a"}]}"#),
        ("/_msearch", "{\"index\":\"products\"}\n{}\n"),
    ] {
        decode(call(&api, "POST", route, &required, body).await, true).await;
    }
    decode(
        call(&api, "GET", "/_data_stream", &required, "").await,
        true,
    )
    .await;
    assert_eq!(
        call(&api, "PUT", "/_data_stream/events", &required, "")
            .await
            .status(),
        406
    );
    decode(call(&api, "GET", "/", &["gzip"], "").await, false).await;
    decode(call(&api, "GET", "/", &["*;q=0,gzip;q=1"], "").await, true).await;
    assert_eq!(
        call(&api, "GET", "/", &["identity;q=0, br"], "")
            .await
            .status(),
        406
    );
}

#[tokio::test]
async fn dashboard_head_and_error_responses_stay_plain() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (method, path, status) in [
        ("HEAD", "/", 200),
        ("GET", "/_dashboard", 200),
        ("GET", "/absent", 404),
        ("GET", "/_rustsearch/replication", 200),
    ] {
        let response = call(&api, method, path, &["gzip, identity;q=0"], "").await;
        assert_eq!(response.status(), status, "{method} {path}");
        assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
    }
}
