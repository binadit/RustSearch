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
async fn collapse_pages_groups_after_query() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "PUT",
        "",
        json!({"mappings":{"properties":{"brand":{"type":"keyword"},"rank":{"type":"long"}}}}),
        200,
    )
    .await;
    for (id, brand, rank) in [
        ("a", Some("x"), 1),
        ("b", Some("x"), 1),
        ("c", None, 2),
        ("d", None, 3),
        ("e", Some(""), 4),
        ("f", Some("x"), 5),
    ] {
        call(
            &api,
            "PUT",
            &format!("_doc/{id}"),
            json!({"brand":brand,"rank":rank}),
            201,
        )
        .await;
    }
    let body = json!({"collapse":{"field":"brand"},"sort":[{"rank":"asc"},{"_id":"asc"}]});
    let result = call(&api, "POST", "_search", body.clone(), 200).await;
    assert_eq!(result["hits"]["total"]["value"], 6);
    assert_eq!(result["hits"]["hits"][0]["fields"]["brand"], json!(["x"]));
    assert_eq!(
        result["hits"]["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["a", "c", "e"]
    );
    for (offset, expected) in [(0, "f"), (1, "e"), (2, "d")] {
        let mut q = body.clone();
        q["sort"][0]["rank"] = json!("desc");
        q["from"] = json!(offset);
        q["size"] = json!(1);
        let result = call(&api, "POST", "_search", q, 200).await;
        assert_eq!(result["hits"]["hits"][0]["_id"], expected);
    }
    for change in [
        json!({"collapse":{"field":"rank"}}),
        json!({"collapse":{"field":"brand","inner_hits":{}}}),
        json!({"search_after":[0,"a"]}),
        json!({"sort":[{"rank":"asc"}]}),
        json!({"from":991}),
        json!({"aggs":{}}),
        json!({"distinct_by":"brand"}),
        json!({"collapse":{"field":"brand","missing":"all"}}),
    ] {
        let mut q = body.clone();
        q.as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        call(&api, "POST", "_search", q, 400).await;
    }
    call(
        &api,
        "PUT",
        "_doc/w",
        json!({"brand":["x","y"],"rank":10}),
        201,
    )
    .await;
    let mut q = body.clone();
    q["size"] = json!(1);
    call(&api, "POST", "_search", q.clone(), 400).await;
    q["query"] = json!({"range":{"rank":{"lt":10}}});
    call(&api, "POST", "_search", q, 200).await;
}
