use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: impl ToString) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    if method == "HEAD" {
        assert!(bytes.is_empty());
    }
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn ok(api: &Router, method: &str, path: &str, body: impl ToString) -> Value {
    let (status, result) = call(api, method, path, body).await;
    assert_eq!(status, 200, "{method} {path}: {result}");
    result
}

async fn fixture(api: &Router) {
    for name in ["jan", "feb"] {
        ok(
            api,
            "PUT",
            &format!("/{name}"),
            json!({"mappings":{"properties":{"sku":{"type":"keyword"}}}}),
        )
        .await;
        for (id, sku) in [("1", "blue"), ("2", name)] {
            assert_eq!(
                call(
                    api,
                    "PUT",
                    &format!("/{name}/_doc/{id}"),
                    json!({"sku":sku})
                )
                .await
                .0,
                201
            );
        }
    }
}

#[tokio::test]
async fn count_across_two_indices_preserves_document_identity() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    let result = ok(&api, "GET", "/jan,feb/_count", "").await;
    assert_eq!(
        result,
        json!({"count":4,"_shards":{"total":2,"successful":2,"failed":0}})
    );
    let filtered = json!({"query":{"term":{"sku":"blue"}}});
    for method in ["GET", "POST"] {
        assert_eq!(
            ok(&api, method, "/feb%2Cjan/_count", &filtered).await["count"],
            2
        );
    }
}

#[tokio::test]
async fn validation_checks_every_target_and_never_returns_a_partial_count() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    fixture(&api).await;
    ok(&api, "PUT", "/jan/_alias/current", "").await;
    ok(&api,"PUT","/_index_template/feed",json!({"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"}}}}})).await;
    ok(&api, "PUT", "/_data_stream/events", "").await;
    ok(
        &api,
        "PUT",
        "/march",
        json!({"mappings":{"properties":{"sku":{"type":"long"}}}}),
    )
    .await;
    let filtered = json!({"query":{"term":{"sku":"blue"}}});
    for name in ["missing", "current", "events"] {
        let path = format!("/march,{name}/_count");
        let (status, response) = call(&api, "POST", &path, &filtered).await;
        assert_eq!(status, 404, "{path} {response}");
        assert_eq!(response["error"]["type"], "index_not_found_exception");
        assert!(response.get("count").is_none());
    }
    let (status, result) = call(&api, "POST", "/jan,march/_count", &filtered).await;
    assert_eq!(status, 400);
    assert!(result.get("count").is_none());
    for path in [
        "/jan,jan/_count",
        "/jan%2Cjan/_count",
        "/jan,/_count",
        "/,jan/_count",
        "/jan,,feb/_count",
        "/jan,*/_count",
        "/jan,feb/_search",
        "/jan,feb/_count?ignore_unavailable=true",
        "/jan,feb/_count?search_pipeline=x",
    ] {
        assert_eq!(call(&api, "POST", path, "").await.0, 400, "{path}");
    }
    assert_eq!(
        call(&api, "POST", "/jan,feb/_count", json!({"size":1}))
            .await
            .0,
        400
    );
    let names = (0..17).map(|id| format!("i{id}")).collect::<Vec<_>>();
    for (n, status) in [(16, 404), (17, 400)] {
        assert_eq!(
            call(
                &api,
                "GET",
                &format!("/{}/_count", names[..n].join(",")),
                ""
            )
            .await
            .0,
            status
        );
    }
}

#[tokio::test]
async fn explicit_scoped_extension_blocks_multi_count_even_without_cli_middleware() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for path in ["/jan,feb/_count", "/jan%2Cfeb/_count"] {
        let req = Request::get(path)
            .extension(rustsearch_server::ScopedGrant)
            .body(Body::empty())
            .unwrap();
        assert_eq!(api.clone().oneshot(req).await.unwrap().status(), 403);
    }
}
