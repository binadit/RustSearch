use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn request(api: &Router, method: &str, uri: &str, body: &Value, expected: u16) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let result = api.clone().oneshot(req).await.unwrap();
    let status = result.status();
    let data: Value =
        serde_json::from_slice(&to_bytes(result.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(status, expected, "{uri}: {data}");
    data
}

#[tokio::test]
async fn typed_keys_keep_names_and_values_across_metrics_and_buckets() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (id, minutes) in [(1, 15), (2, 45)] {
        request(
            &api,
            "PUT",
            &format!("/tickets/_doc/{id}"),
            &json!({"team":"West","owner":"A","minutes":minutes}),
            201,
        )
        .await;
    }
    let body = json!({"size":0,"aggs":{
        "owners":{"terms":{"field":"team.keyword"},"aggs":{"people":{"cardinality":{"field":"owner.keyword"}}}},
        "times":{"stats":{"field":"minutes"}},
        "samples":{"value_count":{"field":"minutes"}},
        "total":{"sum":{"field":"minutes"}},
        "avg#total":{"avg":{"field":"minutes"}},
        "fast":{"min":{"field":"minutes"}},
        "slow":{"max":{"field":"minutes"}}
    }});
    let result = request(&api, "POST", "/tickets/_search?typed_keys=true", &body, 200).await;
    let aggs = &result["aggregations"];
    assert_eq!(aggs.as_object().unwrap().len(), 7);
    assert_eq!(
        aggs["sterms#owners"]["buckets"],
        json!([{"key":"West","doc_count":2,"cardinality#people":{"value":1}}])
    );
    assert_eq!(aggs["stats#times"]["count"], 2);
    assert_eq!(aggs["value_count#samples"]["value"], 2);
    assert_eq!(aggs["sum#total"]["value"], 60);
    assert_eq!(aggs["avg#avg#total"]["value"], 30.0);
    assert_eq!(aggs["min#fast"]["value"], 15);
    assert_eq!(aggs["max#slow"]["value"], 45);
    for suffix in ["", "?typed_keys=false"] {
        let response = request(
            &api,
            "GET",
            &format!("/tickets/_search{suffix}"),
            &body,
            200,
        )
        .await;
        assert_eq!(
            response["aggregations"]["owners"]["buckets"][0]["people"]["value"],
            1
        );
        assert_eq!(response["aggregations"]["total"]["value"], 60);
    }
}

#[tokio::test]
async fn typed_terms_never_label_numeric_buckets_as_strings() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    request(&api, "PUT", "/tickets/_doc/1", &json!({"minutes":15}), 201).await;
    let body = json!({"aggs":{"times":{"terms":{"field":"minutes"}}}});
    request(&api, "POST", "/tickets/_search?typed_keys=true", &body, 400).await;
    request(&api, "POST", "/tickets/_search", &body, 200).await;
}
