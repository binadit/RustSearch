use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, data: Value, expected: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(format!("/items/{path}").trim_end_matches('/'))
        .header("content-type", "application/json")
        .body(Body::from(data.to_string()))
        .unwrap();
    let result = api.clone().oneshot(request).await.unwrap();
    let status = result.status();
    let body = to_bytes(result.into_body(), 1024 * 1024).await.unwrap();
    let data: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status, expected, "{data}");
    data
}

fn query() -> Value {
    json!({"query":{"match":{"name":"café boat"}},"highlight":{"encoder":"html","number_of_fragments":0,"fields":{"name":{}}}})
}

#[tokio::test]
async fn source_offsets_preserve_html_and_unicode_without_echoing_markup() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let doc = json!({"name":["🚤 <b>Café</b> & BOAT","boats",null,"'Boat' \"boat\""]});
    call(&api, "PUT", "_doc/a", doc.clone(), 201).await;
    for method in ["GET", "POST"] {
        let response = call(&api, method, "_search", query(), 200).await;
        let row = &response["hits"]["hits"][0];
        assert_eq!(row["_source"], doc);
        assert_eq!(
            row["highlight"],
            json!({"name":[
                "🚤 &lt;b&gt;<em>Café</em>&lt;&#x2F;b&gt; &amp; <em>BOAT</em>",
                "&#x27;<em>Boat</em>&#x27; &quot;<em>boat</em>&quot;"
            ]})
        );
    }
}

#[tokio::test]
async fn reject_unsafe_tags_mismatched_fields_and_unsupported_queries() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "PUT",
        "_doc/a",
        json!({"name":"boat","other":"boat"}),
        201,
    )
    .await;
    for spec in [
        json!({"fields":{"name":{}},"number_of_fragments":0}),
        json!({"fields":{"name":{}},"encoder":"html"}),
        json!({"fields":{"other":{}},"encoder":"html","number_of_fragments":0}),
        json!({"fields":{"name":{},"other":{}},"encoder":"html","number_of_fragments":0}),
        json!({"fields":{"name":{"type":"plain"}},"encoder":"html","number_of_fragments":0}),
        json!({"fields":{"name":{}},"encoder":"html","number_of_fragments":0,"pre_tags":["<b>"]}),
    ] {
        let mut req = query();
        req["highlight"] = spec;
        call(&api, "POST", "_search", req, 400).await;
    }
    for clause in [
        json!({"match_all":{}}),
        json!({"match_phrase":{"name":"boat"}}),
        json!({"match":{"name.keyword":"boat"}}),
    ] {
        let mut req = query();
        req["query"] = clause;
        call(&api, "POST", "_search", req, 400).await;
    }
    call(&api, "POST", "_count", query(), 400).await;
}

#[tokio::test]
async fn page_budgets_include_nonmatching_values_and_html_expansion() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mut status = 201;
    for (mut values, reason) in [
        (vec!["x".repeat(16385)], "16 KiB"),
        (vec!["x ".repeat(4097)], "4096 tokens"),
        (vec!["x".to_string(); 4096], "4096 values"),
        (vec![" ".repeat(16384); 128], "2 MiB"),
        (vec![format!("boat {}", "&".repeat(16370)); 13], "1 MiB"),
    ] {
        values.insert(0, "café boat".into());
        call(&api, "PUT", "_doc/a", json!({"name":values}), status).await;
        status = 200;
        let err = call(&api, "POST", "_search", query(), 400).await;
        assert!(
            err["error"]["reason"].as_str().unwrap().contains(reason),
            "{err}"
        );
    }
}
