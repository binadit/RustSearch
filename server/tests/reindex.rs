use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{app, replicated_app};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(api: &Router, method: &str, path: &str, body: impl ToString, status: u16) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let actual = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(
        actual,
        status,
        "{method} {path}: {}",
        String::from_utf8_lossy(&bytes)
    );
    serde_json::from_slice(&bytes).unwrap()
}

fn copy() -> Value {
    json!({"source":{"index":"old"},"dest":{"index":"new"}})
}

#[tokio::test]
async fn copies_live_documents_in_batches_with_fresh_revisions_and_dynamic_schema() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mut batch = String::new();
    for i in 0..516 {
        batch.push_str(&format!(
            "{}\n{}\n",
            json!({"index":{"_id":i.to_string()}}),
            json!({"amount":i,"team":{"name":"East"}})
        ));
    }
    send(&api, "POST", "/old/_bulk", batch, 200).await;
    send(&api, "DELETE", "/old/_doc/0", "", 200).await;
    let original = send(&api, "PUT", "/old/_doc/1", json!({"amount":99}), 200).await;
    let res = send(
        &api,
        "POST",
        "/_reindex?refresh=true&wait_for_completion=true",
        copy(),
        200,
    )
    .await;
    assert_eq!(res["total"], 515);
    assert_eq!(res["created"], 515);
    assert_eq!(res["batches"], 2);
    assert_eq!(res["failures"], json!([]));
    send(&api, "PUT", "/old/_doc/1", json!({"amount":888}), 200).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    let doc = send(&api, "GET", "/new/_doc/1", "", 200).await;
    assert_eq!(doc["_source"], json!({"amount":99}));
    assert_ne!(doc["_primary_term"], original["_primary_term"]);
    send(&api, "GET", "/new/_doc/0", "", 404).await;
    assert_eq!(
        send(&api, "GET", "/new/_mapping", "", 200).await["new"],
        send(&api, "GET", "/old/_mapping", "", 200).await["old"]
    );
    send(&api, "PUT", "/new/_doc/x", json!({"new_field":true}), 201).await;
}

#[tokio::test]
async fn rejects_scope_changes_and_never_overwrites_a_destination() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    send(&api, "POST", "/_reindex", copy(), 404).await;
    send(
        &api,
        "PUT",
        "/old",
        json!({"mappings":{"properties":{"amount":{"type":"long"}}}}),
        200,
    )
    .await;
    for key in ["remote", "query", "size", "_source"] {
        let mut body = copy();
        body["source"][key] = json!({});
        send(&api, "POST", "/_reindex", body, 400).await;
    }
    for key in ["script", "conflicts", "max_docs"] {
        let mut body = copy();
        body[key] = json!({});
        send(&api, "POST", "/_reindex", body, 400).await;
    }
    for target in [
        "old",
        "../evil",
        "http://localhost/test",
        "new*",
        "old,new",
        "a%2fb",
    ] {
        let mut body = copy();
        body["dest"]["index"] = json!(target);
        send(&api, "POST", "/_reindex", body, 400).await;
    }
    for option in [
        "wait_for_completion=false",
        "refresh=true&refresh=true",
        "slices=2",
        "timeout=1s",
    ] {
        send(&api, "POST", &format!("/_reindex?{option}"), copy(), 400).await;
    }
    send(&api, "GET", "/new", "", 404).await;
    let output = send(&api, "POST", "/_reindex", copy(), 200).await;
    assert_eq!(output["created"], 0);
    send(&api, "PUT", "/new/_doc/a", json!({"extra":true}), 400).await;
    send(&api, "PUT", "/new/_doc/a", json!({"amount":7}), 201).await;
    let conflict = send(&api, "POST", "/_reindex", copy(), 400).await;
    assert_eq!(
        conflict["error"]["type"],
        "resource_already_exists_exception"
    );
    assert_eq!(
        send(&api, "GET", "/new/_source/a", "", 200).await,
        json!({"amount":7})
    );
    assert!(!std::fs::read_dir(dir.path()).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".reindex-")
    }));
}

#[tokio::test]
async fn rejects_follower_even_with_valid_source() {
    let primary = tempfile::tempdir().unwrap();
    let feed = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let api = app(primary.path()).unwrap();
    send(&api, "PUT", "/old/_doc/a", json!({"id":true}), 201).await;
    drop(api);
    let _writer = replicated_app(primary.path(), Some(feed.path().to_owned()), None).unwrap();
    let api = replicated_app(data.path(), None, Some(feed.path().to_owned())).unwrap();
    let error = send(&api, "POST", "/_reindex", copy(), 403).await;
    assert_eq!(error["error"]["reason"], "read-only replica");
    send(&api, "GET", "/new", "", 404).await;
}
