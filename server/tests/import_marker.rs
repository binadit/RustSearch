use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;
async fn call(api: &Router, method: &str, path: &str, data: Value, status: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(data.to_string()))
        .unwrap();
    let result = api.clone().oneshot(request).await.unwrap();
    let code = result.status().as_u16();
    let body: Value =
        serde_json::from_slice(&to_bytes(result.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(code, status, "{body}");
    body
}

#[tokio::test]
async fn marker_is_persistent_immutable_and_not_copied() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let marker = "a".repeat(64);
    let mapping = |id: &str| json!({"mappings":{"_meta":{"rustsearch_import_id":id},"properties":{"name":{"type":"keyword"}}}});
    call(&api, "PUT", "/items", mapping("bad"), 400).await;
    call(&api, "PUT", "/items", mapping(&marker), 200).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "/items", mapping(&"b".repeat(64)), 400).await;
    let read = call(&api, "GET", "/items/_mapping", json!({}), 200).await;
    assert_eq!(
        read["items"]["mappings"]["_meta"]["rustsearch_import_id"],
        marker
    );
    call(
        &api,
        "POST",
        "/_reindex",
        json!({"source":{"index":"items"},"dest":{"index":"duplicate"}}),
        200,
    )
    .await;
    let copy = call(&api, "GET", "/duplicate/_mapping", json!({}), 200).await;
    assert!(copy["duplicate"]["mappings"].get("_meta").is_none());
}

#[tokio::test]
async fn import_guard_prevents_recreation_and_substitution_between_requests() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let marker = "a".repeat(64);
    let send = |id: &str| {
        let request = Request::builder()
            .method("POST")
            .uri("/jobs/_bulk")
            .header("X-RustSearch-Import-Id", id)
            .body(Body::from(
                "{\"index\":{\"_id\":\"1\"}}\n{\"name\":\"new\"}\n",
            ))
            .unwrap();
        api.clone().oneshot(request)
    };
    assert_eq!(send(&marker).await.unwrap().status(), 409);
    call(&api, "GET", "/jobs", json!({}), 404).await;
    call(&api,"PUT","/jobs",json!({"mappings":{"_meta":{"rustsearch_import_id":marker},"properties":{"name":{"type":"keyword"}}}}),200).await;
    assert_eq!(send(&"b".repeat(64)).await.unwrap().status(), 409);
    assert_eq!(send(&marker).await.unwrap().status(), 200);
    call(&api, "DELETE", "/jobs", json!({}), 200).await;
    call(&api, "PUT", "/jobs/_doc/1", json!({"name":"original"}), 201).await;
    assert_eq!(send(&marker).await.unwrap().status(), 409);
    assert_eq!(
        call(&api, "GET", "/jobs/_source/1", json!({}), 200).await,
        json!({"name":"original"})
    );
}
