use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: Value, code: u16) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let result = api.clone().oneshot(req).await.unwrap();
    let status = result.status();
    let data: Value =
        serde_json::from_slice(&to_bytes(result.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(status, code, "{data}");
    data
}

#[tokio::test]
async fn stable_cursor_across_segments_absent_id_arrays_and_missing_extremes() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "PUT",
        "/items",
        json!({"mappings":{"properties":{"n":{"type":"long"}}}}),
        200,
    )
    .await;
    for (id, source) in [
        ("c", json!({"n":0})),
        ("e", json!({})),
        ("a", json!({"n":i64::MAX})),
        ("b", json!({"n":[1,-1,0]})),
        ("d", json!({"n":0})),
        ("f", json!({"n":i64::MIN})),
        ("old", json!({"n":17})),
    ] {
        call(&api, "PUT", &format!("/items/_doc/{id}"), source, 201).await;
    }
    call(&api, "DELETE", "/items/_doc/old", json!({}), 200).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    for (order, expected) in [
        (
            "asc",
            [
                ("f", i64::MIN),
                ("b", -1),
                ("c", 0),
                ("d", 0),
                ("a", i64::MAX),
                ("e", i64::MAX),
            ],
        ),
        (
            "desc",
            [
                ("a", i64::MAX),
                ("b", 1),
                ("c", 0),
                ("d", 0),
                ("e", i64::MIN),
                ("f", i64::MIN),
            ],
        ),
    ] {
        for from in [0, 2, 5, 6] {
            let plain = call(
                &api,
                "POST",
                "/items/_search",
                json!({"sort":[{"n":order}],"from":from,"size":2,"_source":false}),
                200,
            )
            .await;
            let hits = plain["hits"]["hits"].as_array().unwrap();
            assert_eq!(hits.len(), 2.min(expected.len() - from));
            for (hit, (id, key)) in hits.iter().zip(expected.iter().skip(from)) {
                assert_eq!(hit["_id"], *id);
                assert_eq!(hit["sort"], json!([key]));
                assert_eq!(hit["_score"], Value::Null);
                assert!(hit.get("_source").is_none());
            }
        }
        let mut query = json!({"sort":[{"n":{"order":order}},{"_id":"asc"}],"size":1,"aggs":{"n":{"value_count":{"field":"n"}}}});
        for (id, value) in expected {
            let result = call(&api, "POST", "/items/_search", query.clone(), 200).await;
            assert_eq!(result["aggregations"]["n"]["value"], 7);
            assert_eq!(result["hits"]["total"]["value"], 6);
            let hit = &result["hits"]["hits"][0];
            assert_eq!(hit["_id"], id);
            assert_eq!(hit["sort"], json!([value, id]));
            assert_eq!(hit["_score"], Value::Null);
            query["search_after"] = hit["sort"].clone();
        }
        let last = call(&api, "POST", "/items/_search", query.clone(), 200).await;
        assert_eq!(last["hits"]["hits"], json!([]));
        assert_eq!(last["hits"]["total"]["value"], 6);
        query["search_after"] = json!([0, "c0"]);
        let next = call(&api, "POST", "/items/_search", query, 200).await;
        assert_eq!(next["hits"]["hits"][0]["_id"], "d");
    }
}

#[tokio::test]
async fn reject_ambiguous_cursor_and_unsupported_sort() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "PUT",
        "/items/_doc/a",
        json!({"n":1,"tag":"a","d":1.5}),
        201,
    )
    .await;
    let valid = json!([{"n":"asc"},{"_id":{"order":"asc"}}]);
    for sort in [
        json!([{"n":"asc"}]),
        json!([{"n":"asc"},{"_id":"desc"}]),
        json!([{"n":"asc"},{"tag.keyword":"asc"}]),
        json!([{"d":"desc"},{"_id":"asc"}]),
        json!([{"tag.keyword":"asc"},{"_id":"asc"}]),
        json!([{"n":"asc"},{"_id":"asc"},{"d":"asc"}]),
    ] {
        call(
            &api,
            "POST",
            "/items/_search",
            json!({"sort":sort,"search_after":[1,"a"]}),
            400,
        )
        .await;
    }
    for key in [
        json!(null),
        json!([]),
        json!([1]),
        json!([1, "a", 1]),
        json!(["1", "a"]),
        json!([1.5, "a"]),
        json!([1, null]),
        json!([1, ""]),
        json!([1, "x".repeat(513)]),
        json!([u64::MAX, "a"]),
    ] {
        call(
            &api,
            "POST",
            "/items/_search",
            json!({"sort":valid,"search_after":key}),
            400,
        )
        .await;
    }
    for body in [
        json!({"search_after":[1,"a"]}),
        json!({"sort":valid,"from":1}),
        json!({"sort":valid,"size":10001}),
    ] {
        call(&api, "POST", "/items/_search", body, 400).await;
    }
    let result = call(
        &api,
        "POST",
        "/items/_search",
        json!({"sort":valid,"size":0}),
        200,
    )
    .await;
    assert_eq!(result["hits"]["hits"], json!([]));
    let normal = call(
        &api,
        "POST",
        "/items/_search",
        json!({"sort":[{"n":"asc"}]}),
        200,
    )
    .await;
    assert_eq!(normal["hits"]["hits"][0]["sort"], json!([1]));
}
