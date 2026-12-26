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
        json!({"query":"blue","boost":101}),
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

#[tokio::test]
async fn bm25_explicit_single_field() {
    let (_temp, api) = data().await;
    let query = json!({"match":{"title":{"query":"blue","rustsearch_bm25":{"k1":2,"b":0.0}}}});
    check(&api, query, &["a", "b"]).await;
}

#[tokio::test]
async fn bm25_matches_formula_and_explains_frequency_and_length() {
    let (_temp, api) = data().await;
    // 4 titles of lengths 4, 2, 1, 2. Only a and b contain the term.
    for (k1, b) in [(0., 1.), (1.2, 0.75), (2., 0.), (10., 1.)] {
        let query =
            json!({"query":{"match":{"title":{"query":"blue","rustsearch_bm25":{"k1":k1,"b":b}}}}});
        let reply = request(&api, "/boats/_search", query.to_string(), 200).await;
        let hits = reply["hits"]["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 2);
        for (id, tf, dl) in [("a", 3., 4.), ("b", 1., 2.)] {
            let expected = 2f64.ln() * (1. + k1) * tf / (tf + k1 * (1. - b + b * dl / 2.25));
            let hit = hits.iter().find(|h| h["_id"] == id).unwrap();
            let score = hit["_score"].as_f64().unwrap();
            assert!((score - expected).abs() < 1e-6, "{hit} vs {expected}");
            let why = request(
                &api,
                &format!("/boats/_explain/{id}"),
                query.to_string(),
                200,
            )
            .await;
            assert_eq!(why["matched"], true);
            assert_eq!(why["explanation"]["value"], hit["_score"]);
            assert!(why["explanation"].to_string().contains("RustSearch BM25"));
        }
        let no = request(&api, "/boats/_explain/c", query.to_string(), 200).await;
        assert_eq!(no["matched"], false);
    }
    let tuning = json!({"k1":2,"b":1});
    check(
        &api,
        json!({"match":{"title":{"query":"boat blue","rustsearch_bm25":tuning,"operator":"and"}}}),
        &["b"],
    )
    .await;
    check(&api,json!({"match":{"title":{"query":"boat blue","rustsearch_bm25":tuning,"minimum_should_match":"100%"}}}),&["b"]).await;
    check(
        &api,
        json!({"match":{"title":{"query":"missing","rustsearch_bm25":tuning}}}),
        &[],
    )
    .await;
    check(
        &api,
        json!({"bool":{"filter":{"match":{"title":{"query":"blue","rustsearch_bm25":tuning}}}}}),
        &["a", "b"],
    )
    .await;
}

#[tokio::test]
async fn bm25_rejects_bad_options_and_non_text_fields() {
    let (_temp, api) = data().await;
    for tuning in [
        Value::Null,
        json!([]),
        json!([1, 0]),
        json!({}),
        json!({"k1":1}),
        json!({"b":1}),
        json!({"b":-0.1,"k1":2}),
        json!({"b":1.00000001,"k1":2}),
        json!({"b":0,"k1":-1}),
        json!({"b":1,"k1":10.0000001}),
        json!({"k1":"1","b":0}),
        json!({"k1":1,"b":true}),
        json!({"k1":1,"b":0,"x":1}),
    ] {
        let body = json!({"query":{"match":{"title":{"query":"blue","rustsearch_bm25":tuning}}}});
        request(&api, "/boats/_search", body.to_string(), 400).await;
    }
    let opts = json!({"query":"blue","rustsearch_bm25":{"k1":1,"b":0}});
    for query in [
        json!({"match":{"title.keyword":opts}}),
        json!({"match":{"live":opts}}),
        json!({"match_bool_prefix":{"title":opts}}),
        json!({"multi_match":{"fields":["title"],"query":"blue","rustsearch_bm25":{"k1":1,"b":0}}}),
    ] {
        request(
            &api,
            "/boats/_search",
            json!({"query":query}).to_string(),
            400,
        )
        .await;
    }
}
