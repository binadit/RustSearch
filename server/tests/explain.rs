use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{app, replicated_app};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: impl ToString, status: u16) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let actual = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(actual, status, "{method} {path}");
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn explains_actual_relevance_without_a_source_and_distinguishes_absence() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "PUT",
        "/jobs/_doc/alpha",
        json!({"subject":"printer offline","open":true,"private":"secret-info"}),
        201,
    )
    .await;
    call(
        &api,
        "PUT",
        "/jobs/_doc/beta",
        json!({"subject":"storage full","open":false}),
        201,
    )
    .await;
    let query = json!({"query":{"match":{"subject":"printer"}}});
    let hits = call(&api, "POST", "/jobs/_search", &query, 200).await;
    let score = &hits["hits"]["hits"][0]["_score"];
    assert!(score.as_f64().unwrap() > 0.0);
    for method in ["GET", "POST"] {
        let yes = call(&api, method, "/jobs/_explain/alpha", &query, 200).await;
        assert_eq!(yes["_id"], "alpha");
        assert_eq!(yes["_index"], "jobs");
        assert_eq!(yes["matched"], true);
        assert_eq!(yes["explanation"]["value"], *score);
        assert!(yes["explanation"]["description"].is_string());
        assert!(!yes.to_string().contains("secret-info"));
        let no = call(&api, method, "/jobs/_explain/beta", &query, 200).await;
        assert_eq!(no["matched"], false);
        assert_eq!(no["explanation"]["value"], 0.0);
        let missing = call(&api, method, "/jobs/_explain/absent", &query, 404).await;
        assert_eq!(missing["_id"], "absent");
        assert_eq!(missing["matched"], false);
        assert!(missing.get("explanation").is_none());
    }
    let filter = json!({"query":{"bool":{"filter":{"term":{"open":true}}}}});
    let filtered = call(&api, "POST", "/jobs/_explain/alpha", filter, 200).await;
    assert_eq!(filtered["matched"], true);
    assert_eq!(filtered["explanation"]["value"], 0.0);
    call(&api, "DELETE", "/jobs/_doc/alpha", "", 200).await;
    call(&api, "POST", "/jobs/_explain/alpha", &query, 404).await;
}

#[tokio::test]
async fn rejects_non_query_options_and_unknown_fields() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "/jobs/_doc/a", json!({"team":"west"}), 201).await;
    for body in [
        json!({}),
        json!({"query":null}),
        json!({"query":{"term":{"unknown":"x"}}}),
        json!({"query":{"match_all":{}},"size":1}),
        json!({"query":{"match_all":{}},"aggs":{}}),
    ] {
        call(&api, "POST", "/jobs/_explain/a", body, 400).await;
    }
    call(
        &api,
        "POST",
        "/jobs/_explain/a?pretty=true",
        json!({"query":{"match_all":{}}}),
        400,
    )
    .await;
}

#[tokio::test]
async fn post_explain_is_a_read_on_replica() {
    let primary = tempfile::tempdir().unwrap();
    let feed = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let api = app(primary.path()).unwrap();
    call(&api, "PUT", "/jobs/_doc/a", json!({"id":true}), 201).await;
    drop(api);
    let _writer = replicated_app(primary.path(), Some(feed.path().to_owned()), None).unwrap();
    let api = replicated_app(data.path(), None, Some(feed.path().to_owned())).unwrap();
    let response = call(
        &api,
        "POST",
        "/jobs/_explain/a",
        json!({"query":{"match_all":{}}}),
        200,
    )
    .await;
    assert_eq!(response["matched"], true);
}
