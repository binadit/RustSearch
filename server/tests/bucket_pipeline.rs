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

fn series() -> Value {
    json!({"size":0,"aggs":{"bands":{
 "histogram":{"field":"price","interval":10},
 "aggs":{"running":{"cumulative_sum":{"buckets_path":"_count"}},"change":{"derivative":{"buckets_path":"_count"}}}
 },"total":{"sum_bucket":{"buckets_path":"bands>_count"}}}})
}

#[tokio::test]
async fn local_series_counts_previous_bucket_including_zero_and_preserves_siblings() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "_doc/a", json!({"price":[-10,-9,10,30]}), 201).await;
    call(&api, "PUT", "_doc/b", json!({"price":10}), 201).await;
    let result = call(&api, "POST", "_search?typed_keys=true", series(), 200).await;
    let values = &result["aggregations"];
    assert_eq!(values["simple_value#total"]["value"], 4.);
    let rows = values["histogram#bands"]["buckets"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    for (row, (total, change)) in rows.iter().zip([
        (1., None),
        (1., Some(-1.)),
        (3., Some(2.)),
        (3., Some(-2.)),
        (4., Some(1.)),
    ]) {
        assert_eq!(row["simple_value#running"], json!({"value":total}));
        assert_eq!(
            row.get("derivative#change").cloned(),
            change.map(|n| json!({"value":n}))
        );
    }
}

#[tokio::test]
async fn series_bounded_independently_of_hits_and_shares_filter_budget() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "_doc/a", json!({"price":0,"kind":"a"}), 201).await;
    let mut body = series();
    body["aggs"]["bands"]["histogram"]["extended_bounds"] = json!({"min":0,"max":10230});
    body["aggs"]["bands"]["aggregations"] =
        json!({"change":{"derivative":{"buckets_path":"_count"}}});
    call(&api, "POST", "_search", body.clone(), 400).await;
    body["aggs"]["bands"]
        .as_object_mut()
        .unwrap()
        .remove("aggs");
    let response = call(&api, "GET", "_search", body, 200).await;
    let rows = response["aggregations"]["bands"]["buckets"]
        .as_array()
        .unwrap();
    assert_eq!(rows.len(), 1024);
    assert!(rows[0].get("change").is_none());
    assert_eq!(rows[1]["change"]["value"], -1.);
    assert_eq!(rows[1023]["change"]["value"], 0.);
    let mut body = series();
    for i in 1..8 {
        body["aggs"][format!("more{i}")] = series()["aggs"]["bands"].take();
    }
    call(&api, "POST", "_search", body.clone(), 200).await;
    body["aggs"]["filtered"] =
        json!({"filter":{"term":{"kind.keyword":"a"}},"aggs":{"x":{"sum":{"field":"price"}}}});
    call(&api, "POST", "_search", body, 400).await;
}

#[tokio::test]
async fn series_rejects_bad_names_paths_options_and_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "_doc/a", json!({"price":0}), 201).await;
    let running = json!({"cumulative_sum":{"buckets_path":"_count"}});
    for children in [
        json!({}),
        json!({"x":running,"y":running}),
        json!({"key":running}),
        json!({"key_as_string":running}),
        json!({"doc_count":running}),
        json!({("x".repeat(129)):running}),
        json!({"a.b":running}),
        json!({"x":{"derivative":{"buckets_path":"other"}}}),
        json!({"x":{"derivative":{"buckets_path":"_count","unit":"1h"}}}),
        json!({"x":{"cumulative_sum":{"buckets_path":"_count","script":"x"}}}),
        json!({"x":{"sum":{"field":"price"}},"y":running}),
    ] {
        let mut body = series();
        body["aggs"]["bands"]["aggs"] = children;
        call(&api, "POST", "_search", body, 400).await;
    }
    let mut body = series();
    body["aggs"]["bands"]["histogram"]["min_doc_count"] = json!(1);
    call(&api, "POST", "_search", body, 400).await;
}

#[tokio::test]
async fn stats_count_emitted_buckets_including_empty_intervals() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "_doc/a", json!({"price":[-10,-9,10,30]}), 201).await;
    let mut body = request();
    body["aggs"]["summary"] = json!({"stats_bucket":{"buckets_path":"bands>_count"}});
    let result = call(&api, "POST", "_search", body.clone(), 200).await;
    assert_eq!(
        result["aggregations"]["summary"],
        json!({"count":5,"min":0.0,"max":1.0,"avg":0.6,"sum":3.0})
    );
    body["query"] = json!({"term":{"price":999}});
    let empty = call(&api, "POST", "_search?typed_keys=true", body.clone(), 200).await;
    assert_eq!(
        empty["aggregations"]["stats_bucket#summary"],
        json!({"count":0,"min":null,"max":null,"avg":null,"sum":0.0})
    );
    body["aggs"]["summary"]["stats_bucket"]["buckets_path"] = json!("sum>_count");
    call(&api, "POST", "_search", body, 400).await;
}
