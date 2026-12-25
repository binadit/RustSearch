use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{ScopedGrant, app};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: &str) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn done(total: usize) -> (u16, Value) {
    let shards = json!({"total":total,"successful":total,"failed":0});
    (200, json!({"_shards":shards}))
}

/// Segments, live documents and deleted rows of one index.
async fn shape(api: &Router, name: &str) -> (usize, u64, u64) {
    let (status, all) = call(api, "GET", &format!("/{name}/_segments"), "").await;
    assert_eq!(status, 200, "{all}");
    let shard = &all["indices"][name]["shards"]["0"][0]["segments"];
    let rows = shard.as_object().unwrap();
    let sum = |key: &str| rows.values().map(|row| row[key].as_u64().unwrap()).sum();
    (rows.len(), sum("num_docs"), sum("deleted_docs"))
}

#[tokio::test]
async fn a_merge_leaves_one_segment_per_index_and_changes_no_document() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(call(&api, "POST", "/_forcemerge", "").await, done(0));
    for name in ["one", "two"] {
        for n in 0..5 {
            let path = format!("/{name}/_doc/{n}");
            let body = json!({"n":n}).to_string();
            assert_eq!(call(&api, "PUT", &path, &body).await.0, 201);
        }
        let gone = call(&api, "DELETE", &format!("/{name}/_doc/0"), "").await;
        assert_eq!(gone.0, 200);
    }
    let before = call(&api, "GET", "/one/_doc/3", "").await;
    assert!(shape(&api, "one").await.0 > 1);
    let named = "/one/_forcemerge?max_num_segments=1";
    assert_eq!(call(&api, "POST", named, "").await, done(1));
    assert_eq!(shape(&api, "one").await, (1, 4, 0));
    assert!(shape(&api, "two").await.0 > 1, "only the named index");
    // A single segment is rewritten as well when it holds deleted rows.
    let gone = call(&api, "DELETE", "/one/_doc/4", "").await;
    assert_eq!(gone.0, 200);
    assert_eq!(shape(&api, "one").await, (1, 3, 1));
    assert_eq!(call(&api, "POST", named, "").await, done(1));
    assert_eq!(shape(&api, "one").await, (1, 3, 0));
    assert_eq!(call(&api, "POST", "/_forcemerge", "").await, done(2));
    assert_eq!(shape(&api, "two").await, (1, 4, 0));
    assert_eq!(call(&api, "GET", "/one/_doc/3", "").await, before);
    // A deleted ID keeps its version history.
    let again = call(&api, "PUT", "/one/_doc/0", r#"{"n":9}"#).await;
    assert_eq!((again.0, &again.1["_version"]), (201, &json!(3)));
    assert_eq!(call(&api, "PUT", "/one/_alias/name", "").await.0, 200);
    for (method, path, body, expected) in [
        ("GET", "/one/_forcemerge", "", 405),
        ("GET", "/_forcemerge", "", 405),
        ("POST", "/absent/_forcemerge", "", 404),
        ("POST", "/name/_forcemerge", "", 400),
        ("POST", "/one,two/_forcemerge", "", 400),
        ("POST", "/one/_forcemerge", "{}", 400),
        ("POST", "/one/_forcemerge?max_num_segments=2", "", 400),
        (
            "POST",
            "/one/_forcemerge?only_expunge_deletes=true",
            "",
            400,
        ),
        ("POST", "/one/_flush?max_num_segments=1", "", 400),
    ] {
        let reply = call(&api, method, path, body).await;
        assert_eq!(reply.0, expected, "{method} {path}: {}", reply.1);
    }
    let mut request = Request::post("/one/_forcemerge")
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(ScopedGrant);
    let refused = api.clone().oneshot(request).await.unwrap();
    assert_eq!(refused.status().as_u16(), 403);
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(shape(&api, "two").await, (1, 4, 0));
    assert_eq!(call(&api, "GET", "/one/_count", "").await.1["count"], 4);
}
