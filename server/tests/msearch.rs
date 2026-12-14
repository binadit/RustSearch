use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{app, replicated_app};
use serde_json::{Value, json};
use std::path::Path;

async fn call(api: &Router, method: &str, path: &str, body: &str, status: u16) -> Value {
    use tower::ServiceExt;
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/x-ndjson")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let actual = res.status();
    let data = to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    assert_eq!(
        actual,
        status,
        "{method} {path}: {}",
        String::from_utf8_lossy(&data)
    );
    serde_json::from_slice(&data).unwrap_or(Value::Null)
}

async fn seed(dir: &Path) {
    let api = app(dir).unwrap();
    call(
        &api,
        "PUT",
        "/jobs/_doc/a",
        r#"{"team":"support","amount":42}"#,
        201,
    )
    .await;
    call(
        &api,
        "PUT",
        "/jobs/_doc/b",
        r#"{"team":"sales","amount":8}"#,
        201,
    )
    .await;
}

#[tokio::test]
async fn ordered_responses_include_failures_without_aborting_the_batch() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path()).await;
    let api = app(dir.path()).unwrap();
    let body = r#"{}
{"query":{"match":{"team":"support"}}}
{"index":"jobs"}
{"sort":[{"unknown":"asc"}]}
{}
{"query":{"term":{"unknown":"x"}}}
{}
{"size":0,"aggs":{"teams":{"terms":{"field":"team.keyword"}}}}
"#;
    let result = call(&api, "POST", "/jobs/_msearch", body, 200).await;
    assert!(result["took"].is_number());
    let rows = result["responses"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["status"], 200);
    assert_eq!(rows[0]["hits"]["hits"][0]["_id"], "a");
    for row in &rows[1..3] {
        assert_eq!(row["status"], 400);
        assert!(row["error"]["reason"].is_string());
    }
    assert_eq!(rows[3]["hits"]["total"]["value"], 2);
    assert_eq!(
        rows[3]["aggregations"]["teams"]["buckets"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let response = call(&api, "GET", "/jobs/_msearch", "{}\r\n{}\r\n", 200).await;
    assert_eq!(response["responses"][0]["hits"]["total"]["value"], 2);
    let response = call(&api, "GET", "/absent/_msearch", "{}\n{}\n", 200).await;
    assert_eq!(response["responses"][0]["status"], 404);
}

#[tokio::test]
async fn reject_bad_frames_cross_index_headers_and_oversize_requests() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for bad in [
        "",
        "{}\n",
        "{}\n{}",
        "{}\n{}\n{}\n",
        "{}\n{bad}\n",
        "{bad}\n{}\n",
        "{\"routing\":\"x\"}\n{}\n",
        "\n{}\n",
    ] {
        call(&api, "POST", "/jobs/_msearch", bad, 400).await;
    }
    call(
        &api,
        "POST",
        "/jobs/_msearch",
        "{}\n{\"query\":{\"unsupported\":{}}}\n",
        400,
    )
    .await;
    for header in [
        json!({"index":"other"}),
        json!({"index":"jobs,*"}),
        json!({"index":"jobs%2Fother"}),
    ] {
        call(
            &api,
            "POST",
            "/jobs/_msearch",
            &format!("{{}}\n{{}}\n{header}\n{{}}\n"),
            403,
        )
        .await;
    }
    call(&api, "POST", "/jobs/_msearch?size=2", "{}\n{}\n", 400).await;
    call(&api, "POST", "/jobs/_msearch", &"{}\n{}\n".repeat(32), 200).await;
    call(&api, "POST", "/jobs/_msearch", &"{}\n{}\n".repeat(33), 400).await;
    call(&api, "POST", "/jobs/_msearch", &" ".repeat(1_048_577), 413).await;
}

#[tokio::test]
async fn post_msearch_reads_replica() {
    let primary = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let feed = tempfile::tempdir().unwrap();
    seed(primary.path()).await;
    let _writer = replicated_app(primary.path(), Some(feed.path().to_owned()), None).unwrap();
    let api = replicated_app(data.path(), None, Some(feed.path().to_owned())).unwrap();
    let response = call(&api, "POST", "/jobs/_msearch", "{}\n{}\n", 200).await;
    assert_eq!(response["responses"][0]["hits"]["total"]["value"], 2);
}
