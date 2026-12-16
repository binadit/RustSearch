use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn request(api: &Router, route: &str, body: String, status: u16) -> Value {
    let request = Request::post(route)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let code = response.status();
    let data: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(code, status, "{route}: {data}");
    data
}
async fn fixture() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let bulk = r#"{"index":{"_id":"a"}}
{"title":"harbor","body":"boat","live":true,"price":1}
{"index":{"_id":"b"}}
{"title":"boat","body":"harbor","live":false,"price":2}
{"index":{"_id":"c"}}
{"title":"wharf","body":"wharf","live":true,"price":3}
"#;
    assert_eq!(
        request(&api, "/boats/_bulk", bulk.into(), 200).await["errors"],
        false
    );
    (dir, api)
}
fn query(fields: Value, text: &str) -> Value {
    json!({"multi_match":{"fields":fields,"query":text}})
}
async fn hits(api: &Router, query: Value) -> Value {
    let body = json!({"query":query}).to_string();
    let result = request(api, "/boats/_search", body.clone(), 200).await;
    let count = request(api, "/boats/_count", body, 200).await;
    assert_eq!(result["hits"]["total"]["value"], count["count"]);
    result["hits"]["hits"].clone()
}

#[tokio::test]
async fn boost_changes_score_order_and_explanation_without_changing_matches() {
    let (_dir, api) = fixture().await;
    let before = hits(&api, query(json!(["title", "body"]), "boat")).await;
    assert_eq!(before[0]["_id"], "a");
    assert_eq!(before[1]["_id"], "b");
    let neutral = hits(&api, query(json!(["title^1", "body^1.000"]), "boat")).await;
    assert_eq!(before, neutral);
    let weighted = query(json!(["title^3", "body"]), "boat");
    let after = hits(&api, weighted.clone()).await;
    assert_eq!(after.as_array().unwrap().len(), 2);
    assert_eq!(after[0]["_id"], "b");
    assert_eq!(after[1], before[0]);
    let score = after[0]["_score"].as_f64().unwrap();
    assert!((score - before[1]["_score"].as_f64().unwrap() * 3.).abs() < 1e-5);
    let why = request(
        &api,
        "/boats/_explain/b",
        json!({"query":weighted}).to_string(),
        200,
    )
    .await;
    assert_eq!(why["matched"], true);
    assert!((why["explanation"]["value"].as_f64().unwrap() - score).abs() < 1e-5);
    assert!(why["explanation"].to_string().contains("Boost"));
    let discounted = hits(&api, query(json!(["title", "body^0.5"]), "boat")).await;
    assert_eq!(discounted[0]["_id"], "b");
    let filtered = hits(
        &api,
        json!({"bool":{"must":weighted,"filter":{"term":{"live":true}}}}),
    )
    .await;
    assert_eq!(filtered.as_array().unwrap().len(), 1);
    assert_eq!(filtered[0]["_id"], "a");
}

#[tokio::test]
async fn exact_keywords_and_multi_token_eligibility_are_preserved() {
    let (_dir, api) = fixture().await;
    let keywords = hits(
        &api,
        query(json!(["title.keyword^3", "body.keyword"]), "boat"),
    )
    .await;
    assert_eq!(keywords[0]["_id"], "b");
    assert_eq!(keywords[1]["_id"], "a");
    assert_eq!(
        hits(&api, query(json!(["title.keyword^3"]), "BOAT")).await,
        json!([])
    );
    let unweighted = hits(&api, query(json!(["title", "body"]), "boat harbor")).await;
    let weighted = hits(&api, query(json!(["title^2", "body^0.5"]), "boat harbor")).await;
    assert_eq!(weighted.as_array().unwrap().len(), 2);
    for (a, b) in unweighted
        .as_array()
        .unwrap()
        .iter()
        .zip(weighted.as_array().unwrap())
    {
        assert_eq!(a["_id"], b["_id"]);
        assert!(
            (b["_score"].as_f64().unwrap() - a["_score"].as_f64().unwrap() * 1.25).abs() < 1e-5
        );
    }
    assert_eq!(
        hits(&api, query(json!(["title^2", "body"]), "boat inland")).await,
        json!([])
    );
    let extremes = hits(&api, query(json!(["title^0.001", "body^100"]), "boat")).await;
    assert_eq!(extremes[0]["_id"], "a");
    assert!(extremes[1]["_score"].as_f64().unwrap() > 0.);
}

#[tokio::test]
async fn reject_ambiguous_unbounded_and_non_numeric_weights() {
    let (_dir, api) = fixture().await;
    for field in [
        "title^",
        "^2",
        "title^-1",
        "title^+1",
        "title^0",
        "title^0.000",
        "title^100.001",
        "title^101",
        "title^1e2",
        "title^NaN",
        "title^inf",
        "title^2^3",
        "title^ 1",
        "title^.5",
        "title^1.",
        "title^0.0001",
        "title^1.1234",
        "title^9999999999999999999999999",
        "price^2",
        "unknown^1",
    ] {
        request(
            &api,
            "/boats/_search",
            json!({"query":query(json!([field]),"boat")}).to_string(),
            400,
        )
        .await;
    }
    for fields in [
        json!(["title^3", "title"]),
        json!(["body", "body", "title^1"]),
        json!(["title^1", "title^1"]),
    ] {
        request(
            &api,
            "/boats/_search",
            json!({"query":query(fields,"boat")}).to_string(),
            400,
        )
        .await;
    }
}

#[tokio::test]
async fn replace_weight_ranks_only_exact_term_matches() {
    let (_dir, api) = fixture().await;
    let fixed = json!({"function_score":{"query":{"term":{"live":true}},"weight":2,"boost_mode":"replace"}});
    let other =
        json!({"function_score":{"query":{"term":{"price":1}},"weight":5,"boost_mode":"replace"}});
    let result = hits(&api, json!({"bool":{"should":[fixed,other]}})).await;
    assert_eq!(result[0]["_id"], "a");
    assert_eq!(result[0]["_score"], 7.0);
    assert_eq!(result[1]["_id"], "c");
    assert_eq!(result[1]["_score"], 2.0);
    for (field, bad) in [
        ("weight", json!(0)),
        ("weight", json!(100.01)),
        ("weight", json!("1")),
        ("boost_mode", json!("sum")),
        ("min_score", json!(2)),
        ("query", json!({"term":{"live":[true]}})),
        ("query", fixed.clone()),
        ("query", json!({"term":{"live":true,"price":1}})),
    ] {
        let mut q = fixed.clone();
        q["function_score"][field] = bad;
        request(&api, "/boats/_search", json!({"query":q}).to_string(), 400).await;
    }
}
