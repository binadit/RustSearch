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

const NAMED: &str = "/_index_template/events";
fn definition() -> Value {
    json!({"data_stream":{},"priority":5,"index_patterns":["events-*"],"template":{"mappings":{"properties":{"@timestamp":{"type":"date"}}}}})
}

#[tokio::test]
async fn stream_marker_survives_reload_and_blocks_plain_indices() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    ok(&api, "PUT", NAMED, definition()).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        ok(&api, "GET", NAMED, "").await["index_templates"][0]["index_template"],
        definition()
    );
    assert_eq!(call(&api, "PUT", "/events-a", "").await.0, 400);
    assert_eq!(call(&api, "HEAD", "/events-a", "").await.0, 404);
}

#[tokio::test]
async fn stream_date_is_checked_on_the_effective_component_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let component = "/_component_template/clock";
    let clock = json!({"template":definition()["template"]});
    ok(&api, "PUT", component, &clock).await;
    let composed = json!({"index_patterns":["events-*"],"data_stream":{},"composed_of":["clock"]});
    ok(&api, "PUT", NAMED, &composed).await;
    let invalid_mapping =
        json!({"template":{"mappings":{"properties":{"@timestamp":{"type":"keyword"}}}}});
    assert_eq!(call(&api, "PUT", component, invalid_mapping).await.0, 400);
    let mut bad = definition();
    bad["template"]["mappings"]["properties"] = json!({"tag":{"type":"keyword"}});
    assert_eq!(call(&api, "PUT", NAMED, bad).await.0, 400);
    for marker in [Value::Null, json!(false), json!({"hidden":true}), json!([])] {
        let mut bad = definition();
        bad["data_stream"] = marker;
        assert_eq!(call(&api, "PUT", NAMED, bad).await.0, 400);
    }
    drop(api);
    let api = app(dir.path()).unwrap();
    let resolved = ok(
        &api,
        "POST",
        "/_index_template/_simulate_index/events-a",
        "",
    )
    .await;
    assert_eq!(
        resolved["template"]["mappings"]["properties"]["@timestamp"]["type"],
        "date"
    );
}

#[tokio::test]
async fn a_simulated_definition_must_keep_existing_streams_covered() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    ok(&api, "PUT", NAMED, definition()).await;
    ok(&api, "PUT", "/_data_stream/events-a", "").await;
    let mut away = definition();
    away["index_patterns"] = json!(["other-*"]);
    let mut plain = definition();
    plain.as_object_mut().unwrap().remove("data_stream");
    // The same answer as storing it, for a replacement and for a new
    // definition that would win from the template of the stream.
    let named = "/_index_template/_simulate/events";
    for body in [&away, &plain] {
        assert_eq!(call(&api, "POST", named, body).await.0, 400);
        assert_eq!(call(&api, "PUT", NAMED, body).await.0, 400);
    }
    plain["priority"] = json!(9);
    let free = "/_index_template/_simulate";
    assert_eq!(call(&api, "POST", free, &plain).await.0, 400);
    ok(&api, "POST", free, &away).await;
    ok(&api, "POST", named, definition()).await;
}
