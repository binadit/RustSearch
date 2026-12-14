use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: Value, code: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(format!("/sales/{path}"))
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(status, code, "{}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn metrics_use_all_matching_values_before_pagination() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (id, doc) in [
        (
            "a",
            json!({"region":"NW","lines":[{"cents":[-4,null,2,2]},{"cents":12}],"score":2.5}),
        ),
        (
            "b",
            json!({"region":"NW","lines":{"cents":3},"score":[null,-1.25,2.5]}),
        ),
        ("c", json!({"region":"NW","lines":{"cents":null}})),
        ("d", json!({"region":"NW","score":[]})),
        (
            "e",
            json!({"region":"SE","lines":{"cents":100},"score":99.5}),
        ),
    ] {
        call(&api, "PUT", &format!("_doc/{id}"), doc, 201).await;
    }
    let mut body = json!({"size":1,"from":1,"query":{"term":{"region.keyword":"NW"}},"aggs":{
        "all":{"stats":{"field":"lines.cents"}},
        "scores":{"stats":{"field":"score"}},
        "average":{"avg":{"field":"score"}},
        "total":{"sum":{"field":"lines.cents"}},
        "low":{"min":{"field":"score"}},
        "high":{"max":{"field":"lines.cents"}},
        "n":{"value_count":{"field":"lines.cents"}},
        "area":{"terms":{"field":"region.keyword"}}
    }});
    let result = call(&api, "POST", "_search", body.clone(), 200).await;
    assert_eq!(result["hits"]["total"]["value"], 4);
    assert_eq!(result["hits"]["hits"].as_array().unwrap().len(), 1);
    let agg = &result["aggregations"];
    assert_eq!(
        agg["all"],
        json!({"count":5,"min":-4,"max":12,"sum":15,"avg":3.0})
    );
    assert_eq!(
        agg["scores"],
        json!({"count":3,"min":-1.25,"max":2.5,"sum":3.75,"avg":1.25})
    );
    assert_eq!(agg["average"], json!({"value":1.25}));
    assert_eq!(agg["total"], json!({"value":15}));
    assert_eq!(agg["low"], json!({"value":-1.25}));
    assert_eq!(agg["high"], json!({"value":12}));
    assert_eq!(agg["n"], json!({"value":5}));
    assert_eq!(agg["area"]["buckets"][0]["doc_count"], 4);
    body["size"] = json!(0);
    for ids in [json!(["c", "d"]), json!(["missing"])] {
        body["query"] = json!({"ids":{"values":ids}});
        let result = call(&api, "POST", "_search", body.clone(), 200).await;
        let agg = &result["aggregations"];
        assert_eq!(
            agg["all"],
            json!({"count":0,"min":null,"max":null,"sum":0,"avg":null})
        );
        for key in ["high", "low", "average"] {
            assert_eq!(agg[key], json!({"value":null}));
        }
        assert_eq!(agg["n"], json!({"value":0}));
        assert_eq!(agg["total"], json!({"value":0}));
    }
}

#[tokio::test]
async fn invalid_metrics_fail_and_integer_totals_keep_precision() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api,"PUT","_doc/a",json!({"label":"a","big":[9007199254740993_i64,1,-1],"overflow":[i64::MAX,1],"float":[1e308,1e308]}),201).await;
    for bad in [
        json!({"avg":{"field":"label.keyword"}}),
        json!({"sum":{"field":"missing"}}),
        json!({"sum":{"field":"overflow"}}),
        json!({"stats":{"field":"float"}}),
        json!({"max":{"field":"big","missing":0}}),
        json!({"min":{"field":"big"},"avg":{"field":"big"}}),
    ] {
        call(&api, "POST", "_search", json!({"aggs":{"x":bad}}), 400).await;
    }
    let result=call(&api,"POST","_search",json!({"size":0,"aggregations":{"x":{"sum":{"field":"big"}},"y":{"max":{"field":"overflow"}},"n":{"value_count":{"field":"float"}}}}),200).await;
    assert_eq!(
        result["aggregations"],
        json!({"x":{"value":9007199254740993_i64},"y":{"value":i64::MAX},"n":{"value":2}})
    );
}

#[tokio::test]
async fn repeated_aggregation_labels_are_bounded_before_building_the_response() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let tags: Vec<_> = (0..140)
        .map(|id| format!("{id:04}{}", "x".repeat(8192 - 4)))
        .collect();
    call(&api, "PUT", "_doc/a", json!({"tags":tags}), 201).await;
    let mut aggs = json!({});
    for n in 0..16 {
        aggs[format!("terms{n}")] = json!({"terms":{"field":"tags.keyword","size":140}});
    }
    call(&api, "POST", "_search", json!({"size":0,"aggs":aggs}), 400).await;
}
