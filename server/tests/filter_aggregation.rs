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
        .uri(format!("/sales/{path}"))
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

async fn fixture() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (id, source) in [
        (
            "a",
            json!({"tag":["A","A","B"],"price":[2,2,8],"live":true}),
        ),
        ("b", json!({"tag":"A","price":150,"live":false})),
        ("c", json!({"tag":"a","price":100,"live":true})),
        ("d", json!({"tag":"A","price":null,"live":true})),
        ("e", json!({"tag":"A","price":-4,"live":true})),
    ] {
        call(&api, "PUT", &format!("_doc/{id}"), source, 201).await;
    }
    (dir, api)
}

#[tokio::test]
async fn filtered_metric_uses_complete_outer_selection_and_counts_each_document_once() {
    let (_dir, api) = fixture().await;
    let request = json!({"query":{"term":{"live":true}},"size":1,"from":1,
    "aggs":{
        "all":{"sum":{"field":"price"}},
        "some":{"filter":{"term":{"tag.keyword":"A"}},"aggs":{
            "stats":{"stats":{"field":"price"}},"n":{"value_count":{"field":"price"}}
        }},
        "none":{"filter":{"term":{"tag.keyword":"absent"}},"aggregations":{"mean":{"avg":{"field":"price"}}}},
        "other":{"filter":{"term":{"tag.keyword":"B"}}}
    }});
    let result = call(&api, "POST", "_search?typed_keys=true", request, 200).await;
    assert_eq!(result["hits"]["total"]["value"], 4);
    assert_eq!(result["hits"]["hits"].as_array().unwrap().len(), 1);
    assert_eq!(
        result["aggregations"],
        json!({
            "sum#all":{"value":108},
            "filter#some":{"doc_count":3,"stats#stats":{"count":4,"sum":8,"avg":2.0,"min":-4,"max":8},"value_count#n":{"value":4}},
            "filter#none":{"doc_count":0,"avg#mean":{"value":null}},
            "filter#other":{"doc_count":1}
        })
    );
}

#[tokio::test]
async fn reject_unsupported_fields_predicates_names_and_children_even_without_hits() {
    let (_dir, api) = fixture().await;
    let valid = json!({"term":{"tag.keyword":"A"}});
    for spec in [
        json!({"filter":{"term":{"tag":"A"}}}),
        json!({"filter":{"term":{"absent":1}}}),
        json!({"filter":{"term":{"tag.keyword":1}}}),
        json!({"filter":{"term":{"tag.keyword":""}}}),
        json!({"filter":{"term":{"tag.keyword":"x".repeat(8193)}}}),
        json!({"filter":{"term":{"tag.keyword":"A","live":true}}}),
        json!({"filter":{"fuzzy":{"tag.keyword":{"value":"A","fuzziness":1}}}}),
        json!({"filter":valid,"missing":{"field":"price"}}),
        json!({"filter":valid,"aggs":{"x":{"avg":{"field":"tag.keyword"}}}}),
        json!({"filter":valid,"aggs":{"x":{"filter":valid}}}),
        json!({"filter":valid,"aggs":{"x":{"histogram":{"field":"price","interval":1}}}}),
        json!({"filter":valid,"aggs":{"doc_count":{"sum":{"field":"price"}}}}),
        json!({"filter":valid,"aggs":{},"aggregations":{}}),
        json!({"filter":valid,"aggs":{"x":{"max":{"field":"price","missing":0}}}}),
    ] {
        call(
            &api,
            "POST",
            "_search",
            json!({"query":{"term":{"tag.keyword":"absent"}},"aggs":{"bad":spec}}),
            400,
        )
        .await;
    }
    let metrics: serde_json::Map<String, Value> = (0..9)
        .map(|i| (format!("n{i}"), json!({"stats":{"field":"price"}})))
        .collect();
    let spec = json!({"filter":valid,"aggs":metrics});
    call(
        &api,
        "POST",
        "_search",
        json!({"aggs":{"one":spec,"two":spec}}),
        400,
    )
    .await;
}
