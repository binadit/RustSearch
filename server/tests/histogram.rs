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

#[tokio::test]
async fn histogram_counts_each_matching_document_once_per_bucket() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (id, source) in [
        (
            "a",
            json!({"group":"x","cents":[0,-1,-11,-10,null,-1,20],"v":[-1.25,1.25,-1.251]}),
        ),
        ("b", json!({"group":"x","cents":-10,"v":[-1.249,-1.25]})),
        ("c", json!({"group":"y","cents":100,"v":15.5})),
        ("d", json!({"group":"x","cents":null})),
    ] {
        call(&api, "PUT", &format!("_doc/{id}"), source, 201).await;
    }
    let body = json!({"from":1,"size":1,"query":{"term":{"group.keyword":"x"}},"aggs":{
        "all":{"histogram":{"field":"cents","interval":10}},
        "dense":{"histogram":{"field":"cents","interval":10,"min_doc_count":2}},
        "sensor":{"histogram":{"field":"v","interval":1.25}},
        "n":{"value_count":{"field":"cents"}}
    }});
    let result = call(&api, "POST", "_search?typed_keys=true", body, 200).await;
    assert_eq!(result["hits"]["total"]["value"], 3);
    let agg = &result["aggregations"];
    assert_eq!(agg["value_count#n"]["value"], 7);
    let buckets = |values: &[(f64, u64)]| {
        Value::Array(
            values
                .iter()
                .map(|(key, n)| json!({"key":key,"doc_count":n}))
                .collect(),
        )
    };
    assert_eq!(
        agg["histogram#all"]["buckets"],
        buckets(&[(-20., 1), (-10., 2), (0., 1), (10., 0), (20., 1)])
    );
    assert_eq!(agg["histogram#dense"]["buckets"], buckets(&[(-10., 2)]));
    assert_eq!(
        agg["histogram#sensor"]["buckets"],
        buckets(&[(-2.5, 1), (-1.25, 2), (0., 0), (1.25, 1)])
    );
}

#[tokio::test]
async fn bounded_empty_histogram_and_overflow_protection() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "PUT",
        "_doc/a",
        json!({"n":1,"wide":[0,1024],"huge":9007199254740993_i64,"low":-1.7e308,"label":"x"}),
        201,
    )
    .await;
    let empty = |max| {
        json!({"query":{"term":{"n":0}},"aggs":{"a":{"histogram":{
            "field":"n","interval":1,"extended_bounds":{"min":-1,"max":max}
        }}}})
    };
    let result = call(&api, "POST", "_search", empty(1022), 200).await;
    let buckets = result["aggregations"]["a"]["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 1024);
    assert_eq!(buckets[0], json!({"key":-1.0,"doc_count":0}));
    call(&api, "POST", "_search", empty(1023), 400).await;
    for opts in [
        json!({"field":"n","interval":0}),
        json!({"field":"n","interval":-1}),
        json!({"field":"n","interval":1e-300}),
        json!({"field":"n","interval":1,"min_doc_count":-1}),
        json!({"field":"n","interval":1,"extended_bounds":{"min":2,"max":1}}),
        json!({"field":"n","interval":1,"extended_bounds":{"min":0}}),
        json!({"field":"n","interval":1,"extended_bounds":{"min":0,"max":1},"min_doc_count":1}),
        json!({"field":"n","interval":1,"offset":1}),
        json!({"field":"label.keyword","interval":1}),
        json!({"field":"missing","interval":1}),
        json!({"field":"wide","interval":1,"min_doc_count":1}),
        json!({"field":"huge","interval":1e16}),
        json!({"field":"low","interval":1e308}),
    ] {
        call(
            &api,
            "POST",
            "_search",
            json!({"aggs":{"bands":{"histogram":opts}}}),
            400,
        )
        .await;
    }
}
