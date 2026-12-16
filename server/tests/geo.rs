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

fn radius() -> Value {
    json!({"geo_distance":{"distance":"30km","location":{"lat":0,"lon":179.9}}})
}

async fn shops() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(
        &api,
        "PUT",
        "",
        json!({"mappings":{"properties":{
            "location":{"type":"keyword"},"price":{"type":"long"},"open":{"type":"boolean"}
        }}}),
        200,
    )
    .await;
    (dir, api)
}

#[tokio::test]
async fn cross_dateline_before_paging_and_counting() {
    let (_dir, api) = shops().await;
    for (id, location, price, open) in [
        ("a", json!("0,0"), 1, true),
        ("b", json!("0,-179.9"), 3, true),
        ("c", json!(["0,179.91", "0,179.92"]), 2, true),
        ("d", json!("0,179.9"), 4, false),
        ("e", Value::Null, 5, true),
    ] {
        call(
            &api,
            "PUT",
            &format!("_doc/{id}"),
            json!({"location":location,"price":price,"open":open}),
            201,
        )
        .await;
    }
    let query = json!({"bool":{"filter":[radius(),{"term":{"open":true}}]}});
    let result = call(
        &api,
        "POST",
        "_search",
        json!({"query":query,"sort":[{"price":"asc"}],"size":1,"from":1}),
        200,
    )
    .await;
    assert_eq!(result["hits"]["total"]["value"], 2);
    assert_eq!(result["hits"]["hits"][0]["_id"], "b");
    let count = call(&api, "POST", "_count", json!({"query":radius()}), 200).await;
    assert_eq!(count["count"], 3);
}

#[tokio::test]
async fn rejected_options_and_invalid_live_data() {
    let (_dir, api) = shops().await;
    for bad in [
        json!({"distance":"2mi","location":{"lat":0,"lon":0}}),
        json!({"distance":"0m","location":{"lat":0,"lon":0}}),
        json!({"distance":"10m","location":{"lat":91,"lon":0}}),
        json!({"distance":"10m","location":{"lat":0,"lon":181}}),
        json!({"distance":"10m","location":{"lat":0,"lon":0},"distance_type":"plane"}),
        json!({"distance":"10m","price":{"lat":0,"lon":0}}),
        json!({"distance":"10m","location":[0,0]}),
    ] {
        call(
            &api,
            "POST",
            "_search",
            json!({"query":{"geo_distance":bad}}),
            400,
        )
        .await;
    }
    call(
        &api,
        "POST",
        "_search",
        json!({"query":{"bool":{"filter":[radius(),radius()]}}}),
        400,
    )
    .await;
    call(&api, "PUT", "_doc/a", json!({"location":"91,0"}), 201).await;
    call(
        &api,
        "POST",
        "_search",
        json!({"query":radius(),"size":0}),
        400,
    )
    .await;
    call(&api, "PUT", "_doc/a", json!({"location":"0,179.9"}), 200).await;
    let count = call(&api, "POST", "_count", json!({"query":radius()}), 200).await;
    assert_eq!(count["count"], 1);
}

#[tokio::test]
async fn radius_boundaries_and_budget() {
    let (_dir, api) = shops().await;
    let query = |lat, lon, distance| json!({"query":{"geo_distance":{"distance":distance,"location":{"lat":lat,"lon":lon}}}});
    call(
        &api,
        "PUT",
        "_doc/a",
        json!({"location":["90,90","0,-180","0,0.01"]}),
        201,
    )
    .await;
    for (lat, lon, distance, count) in [
        (0, 0, "1111m", 0),
        (0, 0, "1.112km", 1),
        (90, 0, "0.00000000001m", 1),
        (0, 180, "0.00000000001m", 1),
    ] {
        let result = call(&api, "POST", "_count", query(lat, lon, distance), 200).await;
        assert_eq!(result["count"], count);
    }
    let many: Vec<String> = (0..4097).map(|i| format!("0,0.{i:06}")).collect();
    call(&api, "PUT", "_doc/a", json!({"location":many}), 200).await;
    call(&api, "POST", "_count", query(0, 0, "1km"), 400).await;
    let far = call(&api, "POST", "_count", query(0, 180, "1km"), 200).await;
    assert_eq!(far["count"], 0);
}
