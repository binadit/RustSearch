//! Namespace boundaries for operations that require physical indexes.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(api: &Router, method: &str, path: &str, body: impl ToString, expected: u16) -> Value {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if path.contains("/_rollover/") {
        req = req.header("x-rustsearch-single-target", "true");
    }
    let response = api
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected, "{method} {path}");
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn mapping() -> Value {
    json!({"mappings":{"properties":{"message":{"type":"keyword"}}}})
}
async fn setup(api: &Router) {
    send(api, "PUT", "/blue", mapping(), 200).await;
    send(
        api,
        "PUT",
        "/blue/_alias/current",
        json!({"is_write_index":true}),
        200,
    )
    .await;
    let template = json!({
        "index_patterns":["events*"],
        "data_stream":{},
        "template":{"mappings":{"properties":{
            "@timestamp":{"type":"date"},
            "message":{"type":"keyword"}
        }}}
    });
    send(api, "PUT", "/_index_template/feed", template, 200).await;
    send(api, "PUT", "/_data_stream/events", "", 200).await;
}

async fn check_original(api: &Router) {
    assert_eq!(
        send(api, "GET", "/_alias/current", "", 200).await,
        json!({"blue":{"aliases":{"current":{"is_write_index":true}}}})
    );
    send(api, "GET", "/_data_stream/events", "", 200).await;
}

#[tokio::test]
async fn alias_changes_never_shadow_a_stream_or_partially_commit() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let actions = json!({"actions":[
        {"remove":{"index":"blue","alias":"current"}},
        {"add":{"index":"blue","alias":"events","is_write_index":true}}
    ]});
    send(&api, "POST", "/_aliases", actions, 400).await;
    send(&api, "PUT", "/blue/_alias/events", "", 400).await;
    send(&api, "POST", "/events/_aliases/other", "", 400).await;
    check_original(&api).await;
}

#[tokio::test]
async fn stream_is_neither_a_physical_source_nor_a_fresh_destination() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let original = json!({"@timestamp":"2026-01-02T03:04:05Z","message":"original"});
    send(&api, "PUT", "/events/_create/1", &original, 201).await;
    send(
        &api,
        "POST",
        "/events/_search/point_in_time?keep_alive=30s",
        "",
        400,
    )
    .await;
    for (source, dest) in [
        ("events", "fresh"),
        ("blue", "events"),
        ("blue", "events-next"),
    ] {
        send(
            &api,
            "POST",
            "/_reindex",
            json!({"source":{"index":source},"dest":{"index":dest}}),
            400,
        )
        .await;
    }
    for path in [
        "/current/_rollover/events?dry_run=true",
        "/current/_rollover/events",
        "/events/_rollover/fresh",
        "/current/_rollover/events-next",
    ] {
        send(&api, "POST", path, mapping(), 400).await;
    }
    assert!(!dir.path().join("index-events").exists());
    assert!(!dir.path().join("index-events-next").exists());
    assert!(!dir.path().join("index-fresh").exists());
    drop(api);
    let reopened = app(dir.path()).unwrap();
    check_original(&reopened).await;
    let hits = send(&reopened, "POST", "/events/_search", json!({}), 200).await;
    assert_eq!(hits["hits"]["total"]["value"], 1);
    assert_eq!(hits["hits"]["hits"][0]["_source"], original);
}

#[tokio::test]
async fn rollover_and_reindex_include_streams_in_the_open_index_limit() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    for n in 0..30 {
        send(&api, "PUT", &format!("/other-{n}"), mapping(), 200).await;
    }
    send(
        &api,
        "POST",
        "/_reindex",
        json!({"source":{"index":"blue"},"dest":{"index":"copy"}}),
        400,
    )
    .await;
    send(&api, "POST", "/current/_rollover/fresh", mapping(), 400).await;
    assert!(!dir.path().join("index-copy").exists());
    assert!(!dir.path().join("index-fresh").exists());
    check_original(&api).await;
}

#[tokio::test]
async fn existing_stream_retains_template_coverage() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    send(&api, "DELETE", "/_index_template/feed", "", 400).await;
    send(
        &api,
        "PUT",
        "/_index_template/not-stream",
        json!({
            "index_patterns":["events"],"priority":50,"template":mapping()
        }),
        400,
    )
    .await;
    drop(api);
    check_original(&app(dir.path()).unwrap()).await;
}
