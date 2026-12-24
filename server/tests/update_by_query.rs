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
    let data = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
}

async fn source(api: &Router, id: &str) -> Value {
    call(api, "GET", &format!("/items/_doc/{id}"), Value::Null)
        .await
        .1
}

fn add(delta: i64) -> Value {
    json!({"source":"ctx._source.n += params.delta","lang":"painless","params":{"delta":delta}})
}

async fn fixture() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let create = json!({"mappings":{"properties":{"kind":{"type":"keyword"},"n":{"type":"long"},"label":{"type":"keyword"}}}});
    assert_eq!(call(&api, "PUT", "/items", create).await.0, 200);
    for i in 1..=6 {
        let kind = if i % 2 == 1 { "odd" } else { "even" };
        let doc = json!({"kind": kind, "n": i});
        assert_eq!(
            call(&api, "PUT", &format!("/items/_doc/{i}"), doc).await.0,
            201
        );
    }
    assert_eq!(
        call(&api, "POST", "/items/_refresh", Value::Null).await.0,
        200
    );
    (dir, api)
}

#[tokio::test]
async fn increments_matching_documents_and_reports_counts() {
    let (_dir, api) = fixture().await;
    let before = source(&api, "1").await;
    let (status, result) = call(
        &api,
        "POST",
        "/items/_update_by_query?refresh=true",
        json!({"query":{"term":{"kind":"odd"}},"script":add(10)}),
    )
    .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["total"], 3);
    assert_eq!(result["updated"], 3);
    assert_eq!(result["deleted"], 0);
    assert_eq!(result["batches"], 1);
    assert_eq!(result["version_conflicts"], 0);
    assert_eq!(result["noops"], 0);
    assert_eq!(result["failures"], json!([]));
    let after = source(&api, "1").await;
    assert_eq!(after["_source"], json!({"kind":"odd","n":11}));
    assert_eq!(after["_version"], before["_version"].as_u64().unwrap() + 1);
    assert!(after["_seq_no"].as_u64() > before["_seq_no"].as_u64());
    assert_eq!(
        source(&api, "2").await["_source"],
        json!({"kind":"even","n":2})
    );
    let (_, found) = call(
        &api,
        "POST",
        "/items/_count",
        json!({"query":{"range":{"n":{"gte":11}}}}),
    )
    .await;
    assert_eq!(found["count"], 3);

    // Without a script every match is written again unchanged.
    let even = source(&api, "2").await;
    let (status, result) = call(
        &api,
        "POST",
        "/items/_update_by_query?refresh=true",
        json!({"query":{"term":{"kind":"even"}}}),
    )
    .await;
    assert_eq!((status, result["updated"].clone()), (200, json!(3)));
    let again = source(&api, "2").await;
    assert_eq!(again["_source"], even["_source"]);
    assert_eq!(again["_version"], even["_version"].as_u64().unwrap() + 1);

    // No body means every document; max_docs limits the total.
    let (status, result) = call(&api, "POST", "/items/_update_by_query", Value::Null).await;
    assert_eq!((status, result["total"].clone()), (200, json!(6)));
    let (_, result) = call(
        &api,
        "POST",
        "/items/_update_by_query?max_docs=2",
        json!({"script":add(1)}),
    )
    .await;
    assert_eq!(
        (result["total"].clone(), result["updated"].clone()),
        (json!(2), json!(2))
    );
    let (_, result) = call(
        &api,
        "POST",
        "/items/_update_by_query",
        json!({"max_docs":1,"query":{"match_all":{}},"script":add(1)}),
    )
    .await;
    assert_eq!(result["updated"], 1);
    // scroll_size sets the batch size.
    let (_, result) = call(
        &api,
        "POST",
        "/items/_update_by_query?scroll_size=2",
        json!({"query":{"match_all":{}}}),
    )
    .await;
    assert_eq!(
        (result["updated"].clone(), result["batches"].clone()),
        (json!(6), json!(3))
    );
    // Nothing matches.
    let (_, result) = call(
        &api,
        "POST",
        "/items/_update_by_query",
        json!({"query":{"term":{"kind":"none"}},"script":add(1)}),
    )
    .await;
    assert_eq!(
        (
            result["total"].clone(),
            result["updated"].clone(),
            result["batches"].clone()
        ),
        (json!(0), json!(0), json!(0))
    );
}

#[tokio::test]
async fn refuses_unsupported_requests_without_writing() {
    let (_dir, api) = fixture().await;
    // One document without the field: nothing is written.
    assert_eq!(
        call(
            &api,
            "PUT",
            "/items/_doc/7?refresh=true",
            json!({"kind":"odd","label":"x"})
        )
        .await
        .0,
        201
    );
    let snapshot = |api: Router| async move {
        let mut all = Vec::new();
        for id in 1..=7 {
            all.push(source(&api, &id.to_string()).await);
        }
        all
    };
    let before = snapshot(api.clone()).await;
    for body in [
        json!({"query":{"term":{"kind":"odd"}},"script":add(1)}),
        json!({"script":{"source":"ctx._source.label += params.delta","params":{"delta":1}}}),
        json!({"script":{"source":"ctx._source.n = 5","params":{"delta":1}}}),
        json!({"script":{"source":"ctx._source.n += params.delta","params":{"delta":1},"lang":"expression"}}),
        json!({"script":{"source":"ctx._source.n += params.delta","params":{"delta":1,"x":2}}}),
        json!({"script":["ctx._source.n += params.delta",{"delta":1}]}),
        json!({"script":"ctx._source.n += 1"}),
        json!({"query":{"term":{"kind":"odd"}},"conflicts":"proceed","slice":{"id":0,"max":2}}),
        json!({"query":{"term":{"kind":"odd"}},"size":2}),
        json!({"query":{"term":{"kind":"odd"}},"max_docs":0}),
        json!({"query":{"term":{"kind":"odd"}},"max_docs":10001}),
        json!([]),
    ] {
        let (status, error) = call(&api, "POST", "/items/_update_by_query", body.clone()).await;
        assert_eq!(status, 400, "{body}: {error}");
    }
    let (status, _) = call(
        &api,
        "POST",
        "/items/_update_by_query?max_docs=1",
        json!({"max_docs":1}),
    )
    .await;
    assert_eq!(status, 400);
    let (status, _) = call(
        &api,
        "POST",
        "/items/_update_by_query?pipeline=x",
        json!({}),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(snapshot(api.clone()).await, before);
    let (status, error) = call(&api, "POST", "/absent/_update_by_query", json!({})).await;
    assert_eq!(
        (status, error["error"]["type"].clone()),
        (404, json!("index_not_found_exception"))
    );
    assert_eq!(
        call(&api, "GET", "/items/_update_by_query", Value::Null)
            .await
            .0,
        405
    );
}

#[tokio::test]
async fn refuses_more_than_ten_thousand_matches_without_max_docs() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let create = json!({"mappings":{"properties":{"n":{"type":"long"}}}});
    assert_eq!(call(&api, "PUT", "/items", create).await.0, 200);
    for part in [0..5_000, 5_000..10_001] {
        let mut bulk = String::new();
        for i in part {
            bulk.push_str(&format!(
                "{{\"index\":{{\"_id\":\"{i}\"}}}}\n{{\"n\":{i}}}\n"
            ));
        }
        let req = Request::builder()
            .method("POST")
            .uri("/items/_bulk?refresh=true")
            .header("content-type", "application/x-ndjson")
            .body(Body::from(bulk))
            .unwrap();
        assert_eq!(
            api.clone().oneshot(req).await.unwrap().status().as_u16(),
            200
        );
    }
    let (status, _) = call(
        &api,
        "POST",
        "/items/_update_by_query",
        json!({"script":add(1)}),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(source(&api, "5").await["_source"]["n"], 5);
    let (status, result) = call(
        &api,
        "POST",
        "/items/_update_by_query?refresh=true",
        json!({"max_docs":10000,"script":add(1)}),
    )
    .await;
    assert_eq!(
        (status, result["updated"].clone(), result["batches"].clone()),
        (200, json!(10000), json!(10))
    );
    // Exactly 10000 of the 10001 documents moved up by one.
    let (_, found) = call(
        &api,
        "POST",
        "/items/_search",
        json!({"size":0,"aggs":{"total":{"sum":{"field":"n"}}}}),
    )
    .await;
    assert_eq!(
        found["aggregations"]["total"]["value"].as_f64(),
        Some(50_015_000.0)
    );
}
