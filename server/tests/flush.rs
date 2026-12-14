#![cfg(unix)]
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

async fn flush(api: &Router, n: usize) {
    let expected = json!({"_shards":{"total":n,"successful":n,"failed":0}});
    assert_eq!(get(api, "/_flush").await, expected);
    assert_eq!(
        call(
            api,
            Request::post("/_flush").body(Body::empty()).unwrap(),
            200
        )
        .await,
        expected
    );
}

#[tokio::test]
async fn global_flush_counts_physical_readers_once() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    flush(&api, 0).await;
    call(
        &api,
        Request::post("/stock/_flush").body(Body::empty()).unwrap(),
        404,
    )
    .await;
    put(&api, "/stock/_doc/a", json!({"n":1}), 201).await;
    put(&api, "/stock/_alias/products", Value::Null, 200).await;
    flush(&api, 1).await;
    call(
        &api,
        Request::get("/products/_flush")
            .body(Body::empty())
            .unwrap(),
        400,
    )
    .await;
    let before = get(&api, "/stock/_doc/a").await;
    for method in ["GET", "POST"] {
        let response = call(
            &api,
            Request::builder()
                .method(method)
                .uri("/stock/_flush")
                .body(Body::empty())
                .unwrap(),
            200,
        )
        .await;
        assert_eq!(response["_shards"]["successful"], 1);
    }
    assert_eq!(before, get(&api, "/stock/_doc/a").await);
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
    flush(&api, 2).await;
    let uuid =
        get(&api, "/_data_stream/events").await["data_streams"][0]["indices"][0]["index_uuid"]
            .to_string();
    let req = Request::post("/events/_rollover")
        .header("if-match", uuid)
        .header("x-rustsearch-stream-rollover", "true")
        .body(Body::empty())
        .unwrap();
    call(&api, req, 200).await;
    flush(&api, 3).await;
    assert_eq!(
        get(&api, "/events/_flush").await["_shards"]["successful"],
        2
    );
    assert_eq!(get(&api, "/events/_count").await["count"], 1);
    assert_eq!(get(&api, "/products/_count").await["count"], 1);
    drop(api);
    let api = app(dir.path()).unwrap();
    flush(&api, 3).await;
    assert_eq!(
        get(&api, "/stock/_doc/a").await["_source"],
        before["_source"]
    );
}

#[tokio::test]
async fn unsupported_flush_inputs_never_report_success() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for req in [
        Request::get("/_flush?ignore_unavailable=true")
            .body(Body::empty())
            .unwrap(),
        Request::post("/_flush").body(Body::from("{}")).unwrap(),
        Request::get("/_flush")
            .header("origin", "http://localhost")
            .body(Body::empty())
            .unwrap(),
        Request::head("/_flush").body(Body::empty()).unwrap(),
    ] {
        assert!(call(&api, req, 400).await.get("_shards").is_none());
    }
}

#[tokio::test]
async fn follower_and_scoped_users_cannot_flush() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let feed = dir.path().join("feed");
    let api = app(&source).unwrap();
    put(&api, "/stock/_doc/a", json!({"n":1}), 201).await;
    drop(api);
    let primary = rustsearch_server::replicated_app(&source, Some(feed.clone()), None).unwrap();
    let follower =
        rustsearch_server::replicated_app(&dir.path().join("follower"), None, Some(feed)).unwrap();
    flush(&primary, 1).await;
    for path in ["/_flush", "/stock/_flush"] {
        call(
            &follower,
            Request::post(path).body(Body::empty()).unwrap(),
            403,
        )
        .await;
        call(
            &primary,
            Request::post(path)
                .extension(rustsearch_server::ScopedGrant)
                .body(Body::empty())
                .unwrap(),
            403,
        )
        .await;
    }
}

#[tokio::test]
async fn concurrent_flush_and_generation_switch_keep_each_acknowledged_revision() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    put(&api, "/stock/_doc/a", json!({"n":1}), 201).await;
    tokio::join!(
        async {
            for n in 2..6 {
                put(&api, "/stock/_doc/a", json!({"n":n,"new_field":true}), 200).await;
            }
        },
        async {
            for _ in 0..8 {
                flush(&api, 1).await;
            }
        }
    );
    let current = get(&api, "/stock/_doc/a").await;
    assert_eq!(current["_version"], 5);
    assert_eq!(current["_source"]["n"], 5);
    drop(api);
    let reopened = app(dir.path()).unwrap();
    assert_eq!(get(&reopened, "/stock/_doc/a").await, current);
}
