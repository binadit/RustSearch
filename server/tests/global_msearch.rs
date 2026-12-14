use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};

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

const GLOBAL: &str = "/_msearch";

#[tokio::test]
async fn global_returns_ordered_hits_aliases_and_isolated_errors() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "/jobs/_doc/1", r#"{"code":"001"}"#, 201).await;
    call(&api, "PUT", "/items/_doc/2", r#"{"cost":4}"#, 201).await;
    call(
        &api,
        "POST",
        "/_aliases",
        r#"{"actions":[{"add":{"index":"items","alias":"live"}}]}"#,
        200,
    )
    .await;
    let body = r#"{"index":"jobs"}
{"query":{"term":{"code.keyword":"001"}}}
{"index":"absent"}
{}
{"index":"live"}
{"aggs":{"total":{"sum":{"field":"cost"}}}}
{"index":"jobs"}
{"sort":[{"unknown":"asc"}]}
{"index":"items"}
{}
"#;
    for method in ["GET", "POST"] {
        let response = call(&api, method, GLOBAL, body, 200).await;
        assert!(response["took"].is_number());
        let rows = response["responses"].as_array().unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0]["hits"]["hits"][0]["_index"], "jobs");
        assert_eq!(
            rows[1],
            json!({"status":404,"error":{"type":"index_not_found_exception","reason":"unknown index"}})
        );
        assert_eq!(rows[2]["hits"]["hits"][0]["_index"], "items");
        assert_eq!(rows[2]["aggregations"]["total"]["value"].as_f64(), Some(4.));
        assert_eq!(rows[3]["status"], 400);
        assert_eq!(rows[4]["hits"]["hits"][0]["_id"], "2");
    }
    call(
        &api,
        "POST",
        "/live/_msearch",
        "{\"index\":\"items\"}\n{}\n",
        403,
    )
    .await;
    call(&api, "POST", "/jobs/_msearch", body, 403).await;
}

#[tokio::test]
async fn global_requires_exact_headers_and_limits_the_whole_batch() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let pair = "{\"index\":\"jobs\"}\n{}\n";
    for bad in [
        r#"{}"#,
        r#"{"index":null}"#,
        r#"{"index":["jobs"]}"#,
        r#"{"index":"*"}"#,
        r#"{"index":"jobs,items"}"#,
        r#"{"index":"jobs%2Fother"}"#,
        r#"{"index":"_all"}"#,
        r#"{"index":"jobs","routing":"x"}"#,
        r#"{"index":"first","index":"jobs"}"#,
    ] {
        let failure = call(&api, "POST", GLOBAL, &format!("{pair}{bad}\n{{}}\n"), 400).await;
        assert!(failure.get("responses").is_none());
    }
    call(
        &api,
        "POST",
        GLOBAL,
        &format!("{pair}{{\"index\":\"jobs\"}}\n{{\"query\":{{\"unsupported\":{{}}}}}}\n"),
        400,
    )
    .await;
    call(&api, "GET", GLOBAL, pair.trim_end(), 400).await;
    call(&api, "GET", "/_msearch?size=1", pair, 400).await;
    let result = call(&api, "POST", GLOBAL, &pair.repeat(32), 200).await;
    assert_eq!(result["responses"].as_array().unwrap().len(), 32);
    call(&api, "POST", GLOBAL, &pair.repeat(33), 400).await;
    call(&api, "POST", GLOBAL, &" ".repeat(1_048_577), 413).await;
}

#[tokio::test]
async fn response_budget_is_shared_across_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let source = json!({"payload":"a".repeat(512 * 1024)}).to_string();
    for index in ["one", "two"] {
        call(&api, "PUT", &format!("/{index}/_doc/1"), &source, 201).await;
    }
    let body = "{\"index\":\"one\"}\n{}\n{\"index\":\"two\"}\n{}\n".repeat(16);
    let response = call(&api, "POST", GLOBAL, &body, 413).await;
    assert_eq!(response["error"]["type"], "content_too_long_exception");
}
