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
    if bytes.is_empty() || code == 413 {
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

async fn check(api: &Router, readers: usize, count: usize) {
    let expected =
        json!({"count":count,"_shards":{"total":readers,"successful":readers,"failed":0}});
    assert_eq!(get(api, "/_count").await, expected);
    assert_eq!(
        call(
            api,
            Request::post("/_count")
                .body(Body::from(r#"{"query":{"match_all":{}}}"#))
                .unwrap(),
            200
        )
        .await,
        expected
    );
}
#[tokio::test]
async fn global_counts_live_readers_once() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    check(&api, 0, 0).await;
    put(&api, "/stock/_doc/a", json!({"n":1}), 201).await;
    put(&api, "/stock/_alias/products", Value::Null, 200).await;
    put(&api, "/stock/_alias/stockroom", Value::Null, 200).await;
    check(&api, 1, 1).await;
    let mapping = json!({"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"},"n":{"type":"long"}}}}});
    put(&api, "/_index_template/t", mapping, 200).await;
    put(&api, "/_data_stream/events", Value::Null, 200).await;
    let event = json!({"@timestamp":"2026-01-02T03:04:05Z","n":2});
    put(&api, "/events/_create/a", event.clone(), 201).await;
    check(&api, 2, 2).await;
    let uuid =
        get(&api, "/_data_stream/events").await["data_streams"][0]["indices"][0]["index_uuid"]
            .to_string();
    let req = Request::post("/events/_rollover")
        .header("if-match", uuid)
        .header("x-rustsearch-stream-rollover", "true")
        .body(Body::empty())
        .unwrap();
    call(&api, req, 200).await;
    check(&api, 3, 2).await;
    put(&api, "/events/_create/a", event, 201).await;
    check(&api, 3, 3).await;
    let req = Request::get("/_count")
        .body(Body::from(r#"{"query":{"term":{"n":2}}}"#))
        .unwrap();
    assert_eq!(call(&api, req, 200).await["count"], 2);
    drop(api);
    let api = app(dir.path()).unwrap();
    check(&api, 3, 3).await;
    let active =
        get(&api, "/_data_stream/events").await["data_streams"][0]["indices"][1]["index_uuid"]
            .to_string();
    call(
        &api,
        Request::delete("/_data_stream/events")
            .header("if-match", active)
            .body(Body::empty())
            .unwrap(),
        200,
    )
    .await;
    check(&api, 1, 1).await;
}

#[tokio::test]
async fn unsupported_and_scoped_requests_never_report_success() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for req in [
        Request::get("/_count?ignore_unavailable=true")
            .body(Body::empty())
            .unwrap(),
        Request::post("/_count")
            .body(Body::from(r#"{"size":0}"#))
            .unwrap(),
        Request::get("/_count")
            .header("origin", "http://localhost")
            .body(Body::empty())
            .unwrap(),
        Request::head("/_count").body(Body::empty()).unwrap(),
        Request::post("/_count").body(Body::from("{")).unwrap(),
    ] {
        assert!(call(&api, req, 400).await.get("count").is_none());
    }
    call(
        &api,
        Request::post("/_count")
            .body(Body::from(" ".repeat(65537)))
            .unwrap(),
        413,
    )
    .await;
    call(
        &api,
        Request::get("/_count")
            .extension(rustsearch_server::ScopedGrant)
            .body(Body::empty())
            .unwrap(),
        403,
    )
    .await;
    put(&api, "/one/_doc/a", json!({"n":1}), 201).await;
    put(&api, "/two/_doc/a", json!({"other":2}), 201).await;
    let req = Request::post("/_count")
        .body(Body::from(r#"{"query":{"term":{"n":1}}}"#))
        .unwrap();
    let failed = call(&api, req, 400).await;
    assert!(failed.get("count").is_none());
    check(&api, 2, 2).await;
}

#[tokio::test]
async fn follower_counts_only_the_local_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let feed = dir.path().join("feed");
    let api = app(&source).unwrap();
    put(&api, "/stock/_doc/a", json!({"n":1}), 201).await;
    drop(api);
    let _writer = rustsearch_server::replicated_app(&source, Some(feed.clone()), None).unwrap();
    let follower =
        rustsearch_server::replicated_app(&dir.path().join("follower"), None, Some(feed)).unwrap();
    let before = get(&follower, "/_rustsearch/replication").await;
    check(&follower, 1, 1).await;
    assert_eq!(get(&follower, "/_rustsearch/replication").await, before);
}
