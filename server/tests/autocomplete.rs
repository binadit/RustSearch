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

fn prefix(text: &str) -> Value {
    json!({"match_bool_prefix":{"title":{"query":text,"operator":"and"}}})
}
#[tokio::test]
async fn autocomplete_keeps_exact_terms_separate_and_marks_candidates() {
    let (_dir, api) = index().await;
    let q = json!({"query":prefix("BOOT bla")});
    let result = request(&api, "/items/_search", q.to_string(), 200).await;
    assert_eq!(result["_rustsearch"]["approximate"], true);
    assert_eq!(result["hits"]["total"]["value"], 2);
    for (id, matched) in [("a", true), ("b", false)] {
        let res = request(&api, &format!("/items/_explain/{id}"), q.to_string(), 200).await;
        assert_eq!(res["matched"], matched);
        assert_eq!(res["_rustsearch"]["approximate"], true);
    }
    let quoted = json!({"query":{"term":{"ean.keyword":"00011"}}});
    let res = request(
        &api,
        "/items/_msearch",
        format!("{{}}\n{q}\n{{}}\n{quoted}\n"),
        200,
    )
    .await;
    assert_eq!(res["responses"][0]["_rustsearch"]["approximate"], true);
    assert!(res["responses"][1].get("_rustsearch").is_none());
    assert_eq!(res["responses"][1]["hits"]["hits"][0]["_id"], "a");
    for (text, n) in [
        ("black bo", 3),
        ("black bo ", 0),
        ("black boat ", 2),
        ("boot bla ", 0),
        ("bla bo", 0),
        ("...", 0),
    ] {
        let row = request(
            &api,
            "/items/_count",
            json!({"query":prefix(text)}).to_string(),
            200,
        )
        .await;
        assert_eq!(row["count"], n, "{text}");
    }
}
#[tokio::test]
async fn unsupported_shapes_and_broad_prefixes_fail_without_partial_results() {
    let (_dir, api) = index().await;
    for clause in [
        prefix("a"),
        prefix("abc b"),
        prefix("  "),
        prefix(&"abc ".repeat(17)),
        prefix(&"x".repeat(40)),
        prefix(&" ".repeat(257)),
        json!({"match_bool_prefix":{"title":{"query":"boot","fuzziness":1}}}),
        json!({"match_bool_prefix":{"title":{"query":"boot","operator":"xor"}}}),
        json!({"match_bool_prefix":{"price":"42"}}),
        json!({"bool":{"should":[prefix("ab"),prefix("cd")]}}),
    ] {
        request(
            &api,
            "/items/_search",
            json!({"query":clause}).to_string(),
            400,
        )
        .await;
    }
    let terms: Vec<_> = (0..129).map(|i| format!("expansion{i}")).collect();
    let bulk = format!(
        "{{\"index\":{{\"_id\":\"wide\"}}}}\n{}\n",
        json!({"title":terms})
    );
    request(&api, "/items/_bulk", bulk, 200).await;
    request(
        &api,
        "/items/_search",
        json!({"query":prefix("expansion")}).to_string(),
        400,
    )
    .await;
    request(
        &api,
        "/items/_search",
        json!({"query":prefix("expansion10")}).to_string(),
        200,
    )
    .await;
}
