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
        .uri(format!("/sales/{path}").trim_end_matches('/'))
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

#[tokio::test]
async fn source_projection_preserves_query_and_original() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let doc = json!({"name":"blue boat","rank":1,"private":"hidden"});
    call(&api, "PUT", "_doc/a", doc.clone(), 201).await;
    let out = call(
        &api,
        "POST",
        "_search",
        json!({"_source":false,"query":{"match":{"name":"boat"}}}),
        200,
    )
    .await;
    let hit = &out["hits"]["hits"][0];
    assert_eq!(hit["_id"], "a");
    assert!(hit.get("_source").is_none());
    let marked=call(&api,"POST","_search",json!({"_source":false,"query":{"match":{"name":"boat"}},"highlight":{"fields":{"name":{}},"encoder":"html","number_of_fragments":0}}),200).await;
    assert_eq!(
        marked["hits"]["hits"][0]["highlight"]["name"][0],
        "blue <em>boat</em>"
    );
    assert!(marked["hits"]["hits"][0].get("_source").is_none());
    for bad in [
        json!({"includes":"rank","excludes":["rank"]}),
        json!(null),
        json!([]),
        json!("*"),
        json!("name.part"),
        json!({"include":"name"}),
        json!(["name", false]),
        json!({}),
        json!({"excludes":[]}),
    ] {
        call(&api, "POST", "_search", json!({"_source":bad}), 400).await;
    }
    call(&api, "POST", "_count", json!({"_source":false}), 400).await;
    assert_eq!(
        call(&api, "GET", "_doc/a", Value::Null, 200).await["_source"],
        doc
    );
}
