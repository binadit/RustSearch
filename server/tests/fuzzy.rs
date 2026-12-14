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

async fn index() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let bulk = r#"{"index":{"_id":"a"}}
{"title":"black boot","ean":"00011","price":3}
{"index":{"_id":"b"}}
{"title":"black boat","ean":"00012","price":4}
{"index":{"_id":"c"}}
{"title":"black boat boot","ean":"00013","price":5}
{"index":{"_id":"d"}}
{"title":"black coat","ean":"00014","price":6}
"#;
    assert_eq!(
        request(&api, "/items/_bulk", bulk.into(), 200).await["errors"],
        false
    );
    (dir, api)
}

#[tokio::test]
async fn explicit_fuzzy_uses_best_distance_and_never_weakens_exact_lookup() {
    let (_dir, api) = index().await;
    let fuzzy = json!({"query":{"fuzzy":{"title":{"value":"boat","fuzziness":2}}}});
    let response = request(&api, "/items/_search", fuzzy.to_string(), 200).await;
    assert_eq!(response["_rustsearch"]["approximate"], true);
    let hits = response["hits"]["hits"].as_array().unwrap();
    assert_eq!(
        hits.iter()
            .map(|h| h["_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["b", "c", "a", "d"]
    );
    assert_eq!(hits[1]["_score"], hits[0]["_score"]);
    assert!(hits[1]["_score"].as_f64() > hits[2]["_score"].as_f64());
    assert_eq!(
        request(&api, "/items/_explain/c", fuzzy.to_string(), 200).await["matched"],
        true
    );
    let exact = json!({"query":{"term":{"ean.keyword":"00011"}}});
    let body = format!("{{}}\n{fuzzy}\n{{}}\n{exact}\n");
    let rows = request(&api, "/items/_msearch", body, 200).await;
    assert_eq!(rows["responses"][0]["_rustsearch"]["approximate"], true);
    let result = &rows["responses"][1];
    assert!(result.get("_rustsearch").is_none());
    assert_eq!(result["hits"]["total"]["value"], 1);
    assert_eq!(result["hits"]["hits"][0]["_id"], "a");
}

#[tokio::test]
async fn fuzzy_rejects_bad_options_and_refuses_silent_truncation() {
    let (_dir, api) = index().await;
    let clause = json!({"fuzzy":{"title":{"value":"boat","fuzziness":1}}});
    for q in [
        json!({"fuzzy":{"title":"boat"}}),
        json!({"fuzzy":{"title":{"value":"boat"}}}),
        json!({"fuzzy":{"_id":{"value":"boat","fuzziness":1}}}),
        json!({"fuzzy":{"price":{"value":"boat","fuzziness":1}}}),
        json!({"bool":{"should":[clause,clause]}}),
    ] {
        request(&api, "/items/_search", json!({"query":q}).to_string(), 400).await;
    }
    for (key, bad) in [
        ("fuzziness", json!(3)),
        ("fuzziness", json!(-1)),
        ("fuzziness", json!(1.5)),
        ("fuzziness", json!("AUTO")),
        ("prefix_length", json!(5)),
        ("prefix_length", json!(-1)),
        ("max_expansions", json!(0)),
        ("max_expansions", json!(51)),
        ("max_expansions", json!(1)),
        ("transpositions", json!("no")),
        ("rewrite", json!("constant_score")),
        ("value", json!("x".repeat(65))),
        ("value", json!("🚀".repeat(33))),
    ] {
        let mut q = clause.clone();
        q["fuzzy"]["title"][key] = bad;
        request(&api, "/items/_search", json!({"query":q}).to_string(), 400).await;
    }
}
