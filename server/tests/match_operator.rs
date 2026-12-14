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

async fn data() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let bulk = r#"{"index":{"_id":"a"}}
{"title":"Blueberry blue-blue blue.","code":"A.é2","live":true}
{"index":{"_id":"b"}}
{"title":"BOAT BLUE","code":"AB12","live":false}
{"index":{"_id":"c"}}
{"title":"Boat","code":"A.34","live":true}
{"index":{"_id":"d"}}
{"title":"A ship","code":"BX","live":true}
"#;
    assert_eq!(
        request(&api, "/boats/_bulk", bulk.into(), 200).await["errors"],
        false
    );
    (dir, api)
}

async fn check(api: &Router, query: Value, ids: &[&str]) {
    let body = json!({"query":query}).to_string();
    let result = request(api, "/boats/_search", body.clone(), 200).await;
    let mut actual = result["hits"]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["_id"].as_str().unwrap())
        .collect::<Vec<_>>();
    actual.sort_unstable();
    assert_eq!(actual, ids, "{query}");
    assert_eq!(
        request(api, "/boats/_count", body, 200).await["count"],
        ids.len(),
        "{query}"
    );
}

#[tokio::test]
async fn match_defaults_to_or_and_respects_required_filters() {
    let (_temp, api) = data().await;
    let q = json!({"match":{"title":"boat blue"}});
    check(&api, q.clone(), &["a", "b", "c"]).await;
    check(
        &api,
        json!({"match":{"title":{"query":"boat blue"}}}),
        &["a", "b", "c"],
    )
    .await;
    check(
        &api,
        json!({"match":{"title":{"query":"boat blue","operator":"aNd"}}}),
        &["b"],
    )
    .await;
    check(
        &api,
        json!({"match":{"title":{"query":"boat blue","operator":"OR"}}}),
        &["a", "b", "c"],
    )
    .await;
    check(&api,json!({"bool":{"must":q,"filter":{"term":{"live":true}},"must_not":{"term":{"code.keyword":"A.34"}}}}),&["a"]).await;
    check(
        &api,
        json!({"bool":{"filter":[q,{"term":{"live":false}}]}}),
        &["b"],
    )
    .await;
    check(
        &api,
        json!({"bool":{"must":q,"filter":{"term":{"code.keyword":"BX"}}}}),
        &[],
    )
    .await;
    check(
        &api,
        json!({"multi_match":{"fields":["title"],"query":"boat blue"}}),
        &["b"],
    )
    .await;
    for (keyword, ids) in [
        ("BOAT BLUE", vec!["b"]),
        (" BOAT BLUE ", vec![]),
        ("boat blue", vec![]),
    ] {
        check(&api, json!({"match":{"title.keyword":keyword}}), &ids).await;
        check(&api,json!({"match":{"title.keyword":{"query":keyword,"operator":"and","minimum_should_match":2}}}),&ids).await;
    }
    let explain = request(
        &api,
        "/boats/_explain/a",
        json!({"query":q}).to_string(),
        200,
    )
    .await;
    assert_eq!(explain["matched"], true);
    let body = format!(
        "{{}}\n{}\n{{}}\n{}\n",
        json!({"query":q}),
        json!({"query":{"match":{"title":{"query":"boat blue","operator":"and"}}}})
    );
    let rows = request(&api, "/boats/_msearch", body, 200).await;
    assert_eq!(rows["responses"][0]["hits"]["total"]["value"], 3);
    assert_eq!(rows["responses"][1]["hits"]["total"]["value"], 1);
}

#[tokio::test]
async fn operator_minimum_and_invalid_queries() {
    let (_temp, api) = data().await;
    for (operator, rule, ids) in [
        ("and", json!(1), vec![]),
        ("and", json!("100%"), vec!["b"]),
        ("and", json!(0), vec!["b"]),
        ("or", json!(2), vec!["b"]),
        ("or", json!("50%"), vec!["a", "b", "c"]),
    ] {
        check(&api,json!({"match":{"title":{"query":"boat blue","operator":operator,"minimum_should_match":rule}}}),&ids).await;
    }
    check(
        &api,
        json!({"match":{"title":{"query":"blue","operator":"and","minimum_should_match":10}}}),
        &["a", "b"],
    )
    .await;
    for value in [
        json!(""),
        json!("  "),
        json!({}),
        json!({"query":"  "}),
        json!({"query":2}),
        json!({"query":"blue","operator":"x"}),
        json!({"query":"blue","operator":true}),
        json!({"query":"blue","minimum_should_match":null}),
        json!({"query":"blue","boost":2}),
    ] {
        request(
            &api,
            "/boats/_search",
            json!({"query":{"match":{"title":value}}}).to_string(),
            400,
        )
        .await;
    }
    check(&api, json!({"match":{"title":"..."}}), &[]).await;
}
