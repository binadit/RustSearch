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

fn request() -> Value {
    json!({"size":0,"aggs":{
    "sum":{"sum_bucket":{"buckets_path":"bands>_count"}},
    "avg":{"avg_bucket":{"buckets_path":"bands>_count"}},
    "min":{"min_bucket":{"buckets_path":"bands>_count"}},
    "max":{"max_bucket":{"buckets_path":"bands>_count"}},
    "bands":{"histogram":{"field":"price","interval":10}}
    }})
}
#[tokio::test]
async fn reduce_filtered_buckets_including_empty_intervals_and_ties() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "_doc/a", json!({"price":[-10,-9,10,30]}), 201).await;
    call(&api, "PUT", "_doc/b", json!({"price":90}), 201).await;
    let mut body = request();
    body["query"] = json!({"ids":{"values":["a"]}});
    let result = call(&api, "POST", "_search", body, 200).await;
    let values = &result["aggregations"];
    assert_eq!(values["sum"]["value"], 3.);
    assert_eq!(values["avg"]["value"], 0.6);
    assert_eq!(values["min"], json!({"value":0.0,"keys":["0.0","20.0"]}));
    assert_eq!(
        values["max"],
        json!({"value":1.0,"keys":["-10.0","10.0","30.0"]})
    );
}

#[tokio::test]
async fn typed_output_handles_empty_inputs_and_the_full_span_without_clipping() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "_doc/a", json!({"price":1}), 201).await;
    let mut body = request();
    body["query"] = json!({"term":{"price":2}});
    let result = call(&api, "GET", "_search?typed_keys=true", body.clone(), 200).await;
    let values = &result["aggregations"];
    assert_eq!(values["simple_value#sum"], json!({"value":0.0}));
    assert_eq!(values["simple_value#avg"], json!({"value":null}));
    for name in ["bucket_metric_value#min", "bucket_metric_value#max"] {
        assert_eq!(values[name], json!({"keys":[],"value":null}));
    }
    body["aggs"]["bands"]["histogram"]["extended_bounds"] = json!({"min":0,"max":10230});
    let result = call(&api, "POST", "_search", body.clone(), 200).await;
    let keys = result["aggregations"]["max"]["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 1024);
    assert_eq!(keys[1023], "10230.0");
    body["aggs"]["bands"]["histogram"]["extended_bounds"]["max"] = json!(10240);
    call(&api, "POST", "_search", body, 400).await;
}

#[tokio::test]
async fn reject_chains_paths_options_and_excess_aggregations() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "_doc/a", json!({"price":1}), 201).await;
    for path in [
        json!("bands"),
        json!("bands>value"),
        json!("bands>_count>_count"),
        json!("missing>_count"),
        json!("max>_count"),
        json!("sum>_count"),
        json!(["bands>_count"]),
        Value::Null,
    ] {
        let mut body = request();
        body["aggs"]["sum"]["sum_bucket"]["buckets_path"] = path;
        call(&api, "POST", "_search", body, 400).await;
    }
    for option in ["gap_policy", "format", "script"] {
        let mut body = request();
        body["aggs"]["max"]["max_bucket"][option] = json!("unsupported");
        call(&api, "POST", "_search", body, 400).await;
    }
    let mut body = request();
    body["aggs"]["bands"] = json!({"sum":{"field":"price"}});
    call(&api, "POST", "_search", body, 400).await;
    let mut body = request();
    for i in 0..12 {
        body["aggs"][format!("more{i}")] = json!({"sum_bucket":{"buckets_path":"bands>_count"}});
    }
    call(&api, "POST", "_search", body, 400).await;
}
