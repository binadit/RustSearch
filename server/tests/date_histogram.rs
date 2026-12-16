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

async fn fixture() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "PUT",
        "",
        json!({"mappings":{"properties":{"at":{"type":"date"},"tag":{"type":"keyword"}}}}),
        200,
    )
    .await;
    for (id, source) in [
        (
            "a",
            json!({"tag":"x","at":["2024-02-28","2024-02-29","2024-02-29",null,"2024-04-01"]}),
        ),
        ("b", json!({"tag":"x","at":"2024-03-01T00:15:00+01:00"})),
        ("c", json!({"tag":"y","at":"1969-12-31T23:59:59.999Z"})),
        ("d", json!({"tag":"x","at":null})),
    ] {
        call(&api, "PUT", &format!("_doc/{id}"), source, 201).await;
    }
    (dir, api)
}

#[tokio::test]
async fn utc_date_histogram_uses_all_filtered_docs_and_deduplicates_buckets() {
    let (_dir, api) = fixture().await;
    let result=call(&api,"POST","_search?typed_keys=true",json!({"size":0,"query":{"term":{"tag":"x"}},"aggs":{
        "months":{"date_histogram":{"field":"at","calendar_interval":"1M"}},
        "days":{"date_histogram":{"field":"at","calendar_interval":"day","min_doc_count":2,"time_zone":"UTC"}}
    }}),200).await;
    assert_eq!(
        result["aggregations"],
        json!({
            "date_histogram#months":{"buckets":[
                {"key":1706745600000_i64,"key_as_string":"2024-02-01T00:00:00.000Z","doc_count":2},
                {"key":1709251200000_i64,"key_as_string":"2024-03-01T00:00:00.000Z","doc_count":0},
                {"key":1711929600000_i64,"key_as_string":"2024-04-01T00:00:00.000Z","doc_count":1}
            ]},
            "date_histogram#days":{"buckets":[{"key":1709164800000_i64,"key_as_string":"2024-02-29T00:00:00.000Z","doc_count":2}]}
        })
    );
    let result=call(&api,"POST","_search",json!({"query":{"term":{"tag":"y"}},"aggs":{"before":{"date_histogram":{"field":"at","fixed_interval":"15m"}}}}),200).await;
    assert_eq!(
        result["aggregations"]["before"]["buckets"],
        json!([{"key":-900000,"key_as_string":"1969-12-31T23:45:00.000Z","doc_count":1}])
    );
}

#[tokio::test]
async fn date_histogram_rejects_unknown_options_and_excessive_spans() {
    let (_dir, api) = fixture().await;
    for options in [
        json!({"field":"tag","calendar_interval":"1y"}),
        json!({"field":"at","calendar_interval":"day","min_doc_count":2}),
        json!({"field":"at","calendar_interval":"2M"}),
        json!({"field":"at","fixed_interval":"1M"}),
        json!({"field":"at","calendar_interval":"1M","fixed_interval":"1h"}),
        json!({"field":"at","fixed_interval":"0m"}),
        json!({"field":"at","fixed_interval":"1000001d"}),
        json!({"field":"at","calendar_interval":"year","min_doc_count":-1}),
        json!({"field":"at","calendar_interval":"year","time_zone":"Europe/Amsterdam"}),
        json!({"field":"at","calendar_interval":"year","format":"yyyy"}),
    ] {
        call(
            &api,
            "POST",
            "_search",
            json!({"aggs":{"x":{"date_histogram":options}}}),
            400,
        )
        .await;
    }
}

#[tokio::test]
async fn offset_midnight_rounds_before_and_after_epoch_and_fills_local_gaps() {
    let (_dir, api) = fixture().await;
    call(&api,"PUT","_doc/w",json!({"tag":"offset","at":["1969-12-31T18:29:59.999Z","1969-12-31T18:30:00Z","1970-01-02T18:30:00Z"]}),201).await;
    let result=call(&api,"GET","_search?typed_keys=true",json!({"size":0,"query":{"term":{"tag":"offset"}},"aggs":{"local":{"date_histogram":{"field":"at","calendar_interval":"day","time_zone":"+05:30"}}}}),200).await;
    assert_eq!(
        result["aggregations"]["date_histogram#local"]["buckets"],
        json!([
        {"key":-106200000,"key_as_string":"1969-12-31T00:00:00.000+05:30","doc_count":1},
        {"key":-19800000,"key_as_string":"1970-01-01T00:00:00.000+05:30","doc_count":1},
        {"key":66600000,"key_as_string":"1970-01-02T00:00:00.000+05:30","doc_count":0},
        {"key":153000000,"key_as_string":"1970-01-03T00:00:00.000+05:30","doc_count":1}
        ])
    );
}

#[tokio::test]
async fn offsets_are_strict_and_do_not_bypass_the_span_limit() {
    let (_dir, api) = fixture().await;
    for zone in [
        json!("+18:01"),
        json!("-18:01"),
        json!("+00:60"),
        json!("-1:30"),
        json!("+0100"),
        json!("+00:0A"),
        json!("+01:00 "),
        json!("+00:01:00"),
        json!("Z"),
        json!("+１:00"),
        json!(15),
        Value::Null,
    ] {
        call(&api,"POST","_search",json!({"aggs":{"a":{"date_histogram":{"field":"at","calendar_interval":"year","time_zone":zone}}}}),400).await;
    }
    call(&api,"POST","_search",json!({"aggs":{"a":{"date_histogram":{"field":"at","calendar_interval":"day","min_doc_count":2,"time_zone":"-00:15"}}}}),400).await;
}

#[tokio::test]
async fn named_days_follow_local_midnight_and_reject_other_intervals() {
    let (_dir, api) = fixture().await;
    for (tag, zone, dates, labels, hours) in [
        (
            "spring",
            "Europe/Amsterdam",
            [
                "2024-03-31T00:30:00Z",
                "2024-03-31T01:30:00Z",
                "2024-03-31T22:00:00Z",
            ],
            [
                "2024-03-31T00:00:00.000+01:00",
                "2024-04-01T00:00:00.000+02:00",
            ],
            23,
        ),
        (
            "fall",
            "America/New_York",
            [
                "2024-11-03T05:30:00Z",
                "2024-11-03T06:30:00Z",
                "2024-11-04T05:00:00Z",
            ],
            [
                "2024-11-03T00:00:00.000-04:00",
                "2024-11-04T00:00:00.000-05:00",
            ],
            25,
        ),
    ] {
        call(
            &api,
            "PUT",
            &format!("_doc/{tag}"),
            json!({"tag":tag,"at":dates}),
            201,
        )
        .await;
        let result=call(&api,"POST","_search",json!({"size":0,"query":{"term":{"tag":tag}},"aggs":{"a":{"date_histogram":{"field":"at","calendar_interval":"1d","time_zone":zone}}}}),200).await;
        let buckets = result["aggregations"]["a"]["buckets"].as_array().unwrap();
        assert_eq!(buckets.len(), 2);
        for (bucket, label) in buckets.iter().zip(labels) {
            assert_eq!(bucket["key_as_string"], label);
            assert_eq!(bucket["doc_count"], 1);
        }
        assert_eq!(
            buckets[1]["key"].as_i64().unwrap() - buckets[0]["key"].as_i64().unwrap(),
            hours * 3_600_000
        );
    }
    for options in [
        json!({"field":"at","calendar_interval":"day","time_zone":"Europe/Unknown"}),
        json!({"field":"at","calendar_interval":"day","time_zone":"europe/amsterdam"}),
        json!({"field":"at","fixed_interval":"1d","time_zone":"Europe/London"}),
        json!({"field":"at","calendar_interval":"hour","time_zone":"America/New_York"}),
    ] {
        call(
            &api,
            "POST",
            "_search",
            json!({"aggs":{"a":{"date_histogram":options}}}),
            400,
        )
        .await;
    }
    call(&api,"POST","_search",json!({"query":{"term":{"tag":"y"}},"aggs":{"a":{"date_histogram":{"field":"at","calendar_interval":"day","time_zone":"America/New_York"}}}}),400).await;
}

#[tokio::test]
async fn sibling_date_pipelines_reduce_emitted_counts_only() {
    let (_dir, api) = fixture().await;
    let mut body = json!({"size":0,"query":{"term":{"tag":"x"}},"aggs":{
        "months":{"date_histogram":{"field":"at","calendar_interval":"1M"}},
        "total":{"sum_bucket":{"buckets_path":"months>_count"}},
        "low":{"min_bucket":{"buckets_path":"months>_count"}},
        "high":{"max_bucket":{"buckets_path":"months>_count"}},
        "stats":{"stats_bucket":{"buckets_path":"months>_count"}},
        "mean":{"avg_bucket":{"buckets_path":"months>_count"}}
    }});
    let result = call(&api, "POST", "_search", body.clone(), 200).await;
    assert_eq!(result["aggregations"]["total"], json!({"value":3.0}));
    assert_eq!(result["aggregations"]["mean"], json!({"value":1.0}));

    body["aggs"]["months"]["date_histogram"]["min_doc_count"] = json!(1);
    let result = call(&api, "POST", "_search?typed_keys=true", body.clone(), 200).await;
    let values = &result["aggregations"];
    assert_eq!(values["simple_value#total"], json!({"value":3.0}));
    assert_eq!(values["simple_value#mean"], json!({"value":1.5}));
    assert_eq!(
        values["stats_bucket#stats"],
        json!({"count":2,"min":1.0,"max":2.0,"avg":1.5,"sum":3.0})
    );

    assert_eq!(
        values["bucket_metric_value#low"],
        json!({"value":1.0,"keys":["2024-04-01T00:00:00.000Z"]})
    );
    assert_eq!(
        values["bucket_metric_value#high"],
        json!({"value":2.0,"keys":["2024-02-01T00:00:00.000Z"]})
    );
    body["query"]["term"]["tag"] = json!("missing");
    let result = call(&api, "POST", "_search", body.clone(), 200).await;
    assert_eq!(result["aggregations"]["total"], json!({"value":0.0}));
    assert_eq!(result["aggregations"]["mean"], json!({"value":null}));
    assert_eq!(
        result["aggregations"]["stats"],
        json!({"count":0,"min":null,"max":null,"avg":null,"sum":0.0})
    );
    for name in ["low", "high"] {
        assert_eq!(
            result["aggregations"][name],
            json!({"value":null,"keys":[]})
        );
    }
}
