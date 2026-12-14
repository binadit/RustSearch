use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn exchange(api: &Router, method: &str, path: &str, body: &str) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = api.clone().oneshot(req).await.unwrap();
    assert!(
        response.status().is_success(),
        "{method} {path}: {}",
        response.status()
    );
    serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap()
}

#[tokio::test]
async fn local_readers_track_index_and_document_changes() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let cat = "/_cat/indices?format=json";
    assert_eq!(exchange(&api, "GET", cat, "").await, json!([]));
    for path in ["/z/_doc/1", "/z/_doc/1", "/z/_doc/2", "/a/_doc/1"] {
        exchange(
            &api,
            "PUT",
            path,
            r#"{"title":"<script>alert(1)</script>"}"#,
        )
        .await;
    }
    let indices = exchange(&api, "GET", cat, "").await;
    assert_eq!(indices[0]["index"], "a");
    assert_eq!(indices[1]["docs.count"], "2");
    let health = exchange(&api, "GET", "/_cluster/health", "").await;
    assert_eq!(health["number_of_nodes"], 1);
    assert_eq!(health["number_of_indices"], 2);
    assert_eq!(health["status"], "green");
    assert_eq!(health["scope"], "local_readers");
    exchange(&api, "DELETE", "/z/_doc/2", "").await;
    exchange(&api, "DELETE", "/a", "").await;
    let nodes = exchange(&api, "GET", "/_nodes", "").await;
    assert_eq!(nodes, exchange(&api, "GET", "/_nodes/_local", "").await);
    assert_eq!(nodes["nodes"]["local"]["indices"]["docs"]["count"], 1);
    assert_eq!(nodes["nodes"]["local"]["indices"]["count"], 1);
}

#[tokio::test]
async fn static_assets_are_locked_down_and_do_not_embed_data() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    exchange(
        &api,
        "PUT",
        "/private/_doc/1",
        r#"{"title":"private-data-marker"}"#,
    )
    .await;
    for (path, kind) in [
        ("/_dashboard", "text/html"),
        ("/_dashboard/app.css", "text/css"),
        ("/_dashboard/app.js", "text/javascript"),
    ] {
        let response = api
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert!(headers["content-type"].to_str().unwrap().starts_with(kind));
        assert!(
            headers["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
        assert_eq!(headers["x-content-type-options"], "nosniff");
        let body = to_bytes(response.into_body(), 65536).await.unwrap();
        let asset = std::str::from_utf8(&body).unwrap();
        assert!(!asset.contains("private-data-marker"));
        assert!(!asset.contains("innerHTML"));
    }
    for (host, origin) in [
        ("localhost:9200", "https://example.org"),
        ("example.org", "http://example.org"),
        ("localhost:9200", "http://localhost:9000"),
    ] {
        let req = Request::get("/_nodes")
            .header("host", host)
            .header("origin", origin)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            api.clone().oneshot(req).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    let req = Request::get("/_cat/indices?format=yaml")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        api.oneshot(req).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
}
