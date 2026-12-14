use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, req: Request<Body>, code: u16) -> Value {
    let res = api.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), code);
    let bytes = to_bytes(res.into_body(), 65536).await.unwrap();
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

async fn get(api: &Router, url: &str) -> Value {
    call(api, Request::get(url).body(Body::empty()).unwrap(), 200).await
}

async fn put(api: &Router, url: &str, body: Value, code: u16) {
    let text = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    call(api, Request::put(url).body(Body::from(text)).unwrap(), code).await;
}

async fn refresh(api: &Router, n: usize) {
    let expected = json!({"_shards":{"total":n,"successful":n,"failed":0}});
    assert_eq!(get(api, "/_refresh").await, expected);
    assert_eq!(
        call(
            api,
            Request::post("/_refresh").body(Body::empty()).unwrap(),
            200
        )
        .await,
        expected
    );
}

#[tokio::test]
async fn global_reload_counts_physical_readers_once() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    refresh(&api, 0).await;
    put(&api, "/stock/_doc/a", json!({"n":1}), 201).await;
    put(&api, "/stock/_alias/products", Value::Null, 200).await;
    refresh(&api, 1).await;
    let mapping = json!({"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"}}}}});
    put(&api, "/_index_template/t", mapping, 200).await;
    put(&api, "/_data_stream/events", Value::Null, 200).await;
    put(
        &api,
        "/events/_create/a",
        json!({"@timestamp":"2026-01-02T03:04:05Z"}),
        201,
    )
    .await;
    refresh(&api, 2).await;
    let uuid =
        get(&api, "/_data_stream/events").await["data_streams"][0]["indices"][0]["index_uuid"]
            .to_string();
    let req = Request::post("/events/_rollover")
        .header("if-match", uuid)
        .header("x-rustsearch-stream-rollover", "true")
        .body(Body::empty())
        .unwrap();
    call(&api, req, 200).await;
    refresh(&api, 3).await;
    assert_eq!(get(&api, "/events/_count").await["count"], 1);
    assert_eq!(get(&api, "/products/_count").await["count"], 1);
    drop(api);
    let api = app(dir.path()).unwrap();
    refresh(&api, 3).await;
}

#[tokio::test]
async fn unsupported_refresh_inputs_never_report_success() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for req in [
        Request::get("/_refresh?ignore_unavailable=true")
            .body(Body::empty())
            .unwrap(),
        Request::post("/_refresh").body(Body::from("{}")).unwrap(),
        Request::get("/_refresh")
            .header("origin", "http://localhost")
            .body(Body::empty())
            .unwrap(),
        Request::head("/_refresh").body(Body::empty()).unwrap(),
    ] {
        assert!(call(&api, req, 400).await.get("_shards").is_none());
    }
}

#[tokio::test]
async fn read_only_follower_only_reloads_local_readers() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let feed = dir.path().join("feed");
    let api = app(&source).unwrap();
    put(&api, "/stock/_doc/a", json!({"n":1}), 201).await;
    drop(api);
    let primary = rustsearch_server::replicated_app(&source, Some(feed.clone()), None).unwrap();
    let follower =
        rustsearch_server::replicated_app(&dir.path().join("follower"), None, Some(feed)).unwrap();
    let before = get(&follower, "/_rustsearch/replication").await;
    refresh(&primary, 1).await;
    refresh(&follower, 1).await;
    assert_eq!(get(&follower, "/_rustsearch/replication").await, before);
    assert_eq!(get(&follower, "/stock/_count").await["count"], 1);
    put(&follower, "/stock/_doc/b", json!({"n":2}), 403).await;
}

#[tokio::test]
async fn unavailable_reader_prevents_success_and_recovers_on_retry() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for index in ["north", "south"] {
        put(
            &api,
            &format!("/{index}"),
            json!({"mappings":{"properties":{"n":{"type":"long"}}}}),
            200,
        )
        .await;
    }
    refresh(&api, 2).await;
    let metadata = dir.path().join("index-south/meta.json");
    let held = dir.path().join("held.json");
    std::fs::rename(&metadata, &held).unwrap();
    let failed = call(
        &api,
        Request::post("/_refresh").body(Body::empty()).unwrap(),
        500,
    )
    .await;
    assert!(failed.get("_shards").is_none());
    std::fs::rename(held, metadata).unwrap();
    refresh(&api, 2).await;
}
