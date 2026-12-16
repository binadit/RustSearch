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
async fn physical_relations_are_exact_and_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api,"PUT","",json!({"mappings":{"properties":{
   "relation":{"type":"keyword"},"parent_id":{"type":"keyword"},"state":{"type":"keyword"},"rank":{"type":"long"}
 }}}),200).await;
    for (id, row) in [
        ("p", json!({"relation":"parent","state":"ok"})),
        (
            "a",
            json!({"relation":"child","parent_id":"p","state":"yes","rank":2}),
        ),
        (
            "b",
            json!({"relation":"child","parent_id":"p","state":"no","rank":1}),
        ),
        (
            "z",
            json!({"relation":"child","parent_id":"absent","state":"yes","rank":0}),
        ),
    ] {
        call(&api, "PUT", &format!("_doc/{id}"), row, 201).await;
    }
    let parent = json!({"has_parent":{"parent_type":"parent","query":{"term":{"state":"ok"}}}});
    let child = json!({"has_child":{"type":"child","query":{"term":{"state":"yes"}}}});
    let result = call(
        &api,
        "POST",
        "_search",
        json!({"query":parent,"size":1,"sort":[{"rank":"asc"},{"_id":"asc"}]}),
        200,
    )
    .await;
    assert_eq!(result["hits"]["total"]["value"], 2);
    assert_eq!(result["hits"]["hits"][0]["_id"], "b");
    let count = call(&api, "POST", "_count", json!({"query":child}), 200).await;
    assert_eq!(count["count"], 1);
    for bad in [
        json!({"bool":{"filter":[parent,child]}}),
        json!({"has_parent":{"parent_type":"other","query":{"term":{"state":"ok"}}}}),
        json!({"has_child":{"type":"child","score_mode":"sum","query":{"term":{"state":"yes"}}}}),
        json!({"has_child":{"type":"child","query":{"term":{"rank":"1"}}}}),
        json!({"has_child":{"type":"child","query":{"match_all":{}}}}),
    ] {
        call(&api, "POST", "_search", json!({"query":bad}), 400).await;
    }
    for row in [
        json!({"relation":"other"}),
        json!({"relation":"parent","parent_id":"p"}),
        json!({"relation":"child"}),
        json!({"relation":"child","parent_id":["p","q"]}),
        json!({"relation":"child","parent_id":"p","state":["yes","no"]}),
    ] {
        call(&api, "PUT", "_doc/bad", row, 201).await;
        call(&api, "POST", "_search", json!({"query":child}), 400).await;
        call(&api, "DELETE", "_doc/bad", Value::Null, 200).await;
    }
}
