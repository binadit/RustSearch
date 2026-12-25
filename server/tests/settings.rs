use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: Value) -> (u16, Value) {
    let body = if body.is_null() {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(body)
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let data = to_bytes(res.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
}

fn mappings() -> Value {
    json!({"properties":{"kind":{"type":"keyword"}}})
}

fn reported(name: &str) -> Value {
    json!({(name):{"settings":{"index":{
        "number_of_shards":"1","number_of_replicas":"0","provided_name":name
    }}}})
}

#[tokio::test]
async fn creation_accepts_one_shard_without_replicas_in_every_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let forms = [
        (
            "plain",
            json!({"number_of_shards":1,"number_of_replicas":0}),
        ),
        (
            "strings",
            json!({"number_of_shards":"1","number_of_replicas":"0"}),
        ),
        (
            "nested",
            json!({"index":{"number_of_shards":1,"number_of_replicas":0}}),
        ),
        (
            "dotted",
            json!({"index.number_of_shards":1,"index.number_of_replicas":"0"}),
        ),
        ("shards", json!({"number_of_shards":1})),
        ("empty", json!({})),
    ];
    for (name, settings) in forms {
        let body = json!({"settings":settings,"mappings":mappings()});
        let (status, data) = call(&api, "PUT", &format!("/{name}"), body).await;
        assert_eq!(status, 200, "{name}: {data}");
        assert_eq!(
            call(&api, "GET", &format!("/{name}/_settings"), Value::Null).await,
            (200, reported(name))
        );
    }
    // An index created without settings reports the same values.
    assert_eq!(
        call(&api, "PUT", "/bare", json!({"mappings":mappings()}))
            .await
            .0,
        200
    );
    assert_eq!(
        call(&api, "GET", "/bare/_settings", Value::Null).await,
        (200, reported("bare"))
    );
}

#[tokio::test]
async fn creation_refuses_settings_it_cannot_honor() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let refused = [
        json!({"number_of_shards":2}),
        json!({"number_of_shards":0}),
        json!({"number_of_replicas":1}),
        json!({"number_of_replicas":-1}),
        json!({"number_of_shards":1.0}),
        json!({"number_of_shards":"one"}),
        json!({"refresh_interval":"1s"}),
        json!({"analysis":{}}),
        json!({"index":{"number_of_shards":1},"number_of_shards":1}),
        json!({"index.number_of_shards":1,"number_of_shards":1}),
        json!({"index":{"refresh_interval":"1s"}}),
        json!({"index":1}),
        json!([]),
    ];
    for settings in refused {
        let body = json!({"settings":settings,"mappings":mappings()});
        let (status, data) = call(&api, "PUT", "/refused", body).await;
        assert_eq!(status, 400, "{settings}: {data}");
        assert_eq!(data["error"]["type"], "illegal_argument_exception");
        assert_eq!(
            call(&api, "GET", "/refused/_mapping", Value::Null).await.0,
            404
        );
    }
    let (status, data) = call(&api, "GET", "/absent/_settings", Value::Null).await;
    assert_eq!(status, 404);
    assert_eq!(data["error"]["type"], "index_not_found_exception");
    assert_eq!(
        call(&api, "PUT", "/body", json!({"mappings":mappings()}))
            .await
            .0,
        200
    );
    assert_eq!(call(&api, "GET", "/body/_settings", json!({})).await.0, 400);
}

#[tokio::test]
async fn named_and_global_settings_select_by_full_name() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for name in ["one", "two"] {
        let body = json!({"mappings":mappings()});
        assert_eq!(call(&api, "PUT", &format!("/{name}"), body).await.0, 200);
    }
    let shards = json!({"settings":{"index":{"number_of_shards":"1"}}});
    let both = json!({"settings":{"index":{"number_of_shards":"1","number_of_replicas":"0"}}});
    let all = json!({"one":reported("one")["one"],"two":reported("two")["two"]});
    for (path, expected) in [
        ("/_settings", all.clone()),
        ("/_settings/_all", all.clone()),
        ("/_settings/index.*", all),
        (
            "/_settings/index.number_of_shards",
            json!({"one":shards,"two":shards}),
        ),
        (
            "/one/_settings/index.number_of_shards",
            json!({"one":shards}),
        ),
        (
            "/one/_setting/index.number_of_shards",
            json!({"one":shards}),
        ),
        ("/one/_settings/index.number_*", json!({"one":both})),
        (
            "/one/_settings/index.number_of_shards,index.*replicas",
            json!({"one":both}),
        ),
        ("/one/_settings/_all", reported("one")),
        // A name without its prefix, or an unknown one, selects nothing.
        ("/one/_settings/number_of_shards", json!({})),
        ("/_settings/index.refresh_interval", json!({})),
    ] {
        assert_eq!(
            call(&api, "GET", path, Value::Null).await,
            (200, expected),
            "{path}"
        );
    }
    let (status, data) = call(&api, "GET", "/absent/_settings/_all", Value::Null).await;
    assert_eq!(
        (status, &data["error"]["type"]),
        (404, &json!("index_not_found_exception"))
    );
    let long = format!("/_settings/{}", "a,".repeat(65));
    for path in [
        "/_settings?flat_settings=true",
        "/_settings/a,,b",
        "/one/_settings/a%2Fb",
        long.as_str(),
    ] {
        assert_eq!(call(&api, "GET", path, Value::Null).await.0, 400, "{path}");
    }
}
