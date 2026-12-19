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
{"title":"The blue boat","code":"A.é2","live":true}
{"index":{"_id":"b"}}
{"title":"Boat blue","code":"AB12","live":false}
{"index":{"_id":"c"}}
{"title":"Blue speed boat","code":"A.34","live":true}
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
async fn phrase_and_term_patterns() {
    let (_dir, api) = data().await;
    check(&api, json!({"match_phrase":{"title":"BLUE boat"}}), &["a"]).await;
    check(
        &api,
        json!({"match_phrase":{"title":{"query":"Boat"}}}),
        &["a", "b", "c"],
    )
    .await;
    check(
        &api,
        json!({"match_phrase":{"title.keyword":"Boat blue"}}),
        &["b"],
    )
    .await;
    check(
        &api,
        json!({"prefix":{"code.keyword":{"value":"A."}}}),
        &["a", "c"],
    )
    .await;
    check(&api, json!({"prefix":{"title":"bo"}}), &["a", "b", "c"]).await;
    check(&api, json!({"wildcard":{"code.keyword":"A.?2"}}), &["a"]).await;
    check(
        &api,
        json!({"wildcard":{"code.keyword":{"value":"A*2"}}}),
        &["a", "b"],
    )
    .await;
    check(&api, json!({"wildcard":{"code.keyword":"a*"}}), &[]).await;
    check(&api, json!({"wildcard":{"code.keyword":"A[BC]*"}}), &[]).await;
}

#[tokio::test]
async fn optional_and_negative_clauses() {
    let (_dir, api) = data().await;
    let live = json!({"term":{"live":true}});
    let boat = json!({"match":{"title":"boat"}});
    let blue = json!({"match_phrase":{"title":"blue boat"}});
    let ship = json!({"prefix":{"title":"shi"}});
    check(&api, json!({"bool":{"must_not":live}}), &["b"]).await;
    check(
        &api,
        json!({"bool":{"must":[boat,live],"must_not":[blue]}}),
        &["c"],
    )
    .await;
    check(&api, json!({"bool":{"should":[ship,blue]}}), &["a", "d"]).await;
    check(
        &api,
        json!({"bool":{"should":[ship,blue],"must_not":ship}}),
        &["a"],
    )
    .await;
    check(
        &api,
        json!({"bool":{"filter":live,"should":blue}}),
        &["a", "c", "d"],
    )
    .await;
    check(
        &api,
        json!({"bool":{"filter":live,"should":[boat,blue,ship],"minimum_should_match":2}}),
        &["a"],
    )
    .await;
    check(
        &api,
        json!({"bool":{"should":[boat,live,ship],"minimum_should_match":2}}),
        &["a", "c", "d"],
    )
    .await;
}

#[tokio::test]
async fn reject_unsupported_or_expensive_queries() {
    let (_dir, api) = data().await;
    for query in [
        json!({"prefix":{"title":"a".repeat(129)}}),
        json!({"wildcard":{"code.keyword":"*foo"}}),
        json!({"wildcard":{"code.keyword":"a????"}}),
        json!({"wildcard":{"title":"a\\*"}}),
        json!({"prefix":{"live":"tru"}}),
        json!({"match_phrase":{"title":{"query":"blue","slop":1}}}),
        json!({"match_phrase":{"title":{"query":"blue boat","slop":9}}}),
        json!({"match_phrase":{"title":{"query":"blue boat","slop":-1}}}),
        json!({"match_phrase":{"title":{"query":"blue boat","slop":"1"}}}),
        json!({"match_phrase":{"title":{"query":"blue boat","slop":1.5}}}),
        json!({"match_phrase":{"title":{"query":"blue fast boat","slop":1}}}),
        json!({"match_phrase":{"title.keyword":{"query":"blue boat","slop":1}}}),
        json!({"bool":{"should":vec![json!({"match_phrase":{"title":{"query":"blue boat","slop":1}}});2]}}),
        json!({"bool":{"should":[]}}),
        json!({"bool":{"should":vec![json!({"prefix":{"title":"bo"}});5]}}),
        json!({"bool":{"filter":vec![json!({"match_all":{}});33]}}),
        json!({"bool":{"should":{"match_all":{}},"minimum_should_match":"25%%"}}),
        // A bool inside a bool is accepted since nesting exists. Six levels are not.
        json!({"bool":{"must":{"bool":{"must":{"bool":{"must":{"bool":{"must":{"bool":{"must":{"bool":{"must":{"match_all":{}}}}}}}}}}}}}}),
        json!({"bool":{"must_not":{"bool":{"must":{"prefix":{"title":"bo"}}}}}}),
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

#[tokio::test]
async fn minimum_should_match_uses_analyzed_tokens_or_optional_clauses() {
    let (_dir, api) = data().await;
    let should =
        ["blue", "boat", "speed", "ship", "car"].map(|term| json!({"match":{"title":term}}));
    for (rule, expected) in [
        (json!("75%"), vec!["c"]),
        (json!("-25%"), vec![]),
        (json!("2<-60% 9<-3"), vec!["a", "b", "c"]),
        (json!(-2), vec!["c"]),
        (json!("2"), vec!["a", "b", "c"]),
        (json!("0%"), vec!["a", "b", "c", "d"]),
    ] {
        check(
            &api,
            json!({"bool":{"should":should,"minimum_should_match":rule}}),
            &expected,
        )
        .await;
        check(&api,json!({"match":{"title":{"query":"BLUE, boat speed ship car","minimum_should_match":rule}}}),&expected).await;
    }
    check(&api,json!({"bool":{"filter":{"term":{"live":true}},"should":[{"match":{"title":"car"}}],"minimum_should_match":"0%"}}),&["a","c","d"]).await;
    check(
        &api,
        json!({"match":{"title":{"query":"blue ship","minimum_should_match":"100%"}}}),
        &[],
    )
    .await;
    check(
        &api,
        json!({"match":{"title":{"query":"...","minimum_should_match":"50%"}}}),
        &[],
    )
    .await;
}

#[tokio::test]
async fn reject_unsafe_or_malformed_minimums() {
    let (_dir, api) = data().await;
    for rule in [
        json!(false),
        json!(null),
        json!(0.5),
        json!(""),
        json!("3.2%"),
        json!("3%3"),
        json!("101%"),
        json!("-101%"),
        json!("1<50% 1<90%"),
        json!("2<75% 1<-1"),
        json!("1<2<3"),
        json!("2<75% 3<bad"),
        json!("1".repeat(129)),
    ] {
        for query in [
            json!({"bool":{"should":{"match_all":{}},"minimum_should_match":rule}}),
            json!({"match":{"title":{"query":"a","minimum_should_match":rule}}}),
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
}

#[tokio::test]
async fn impossible_thresholds_follow_boolean_and_single_token_behavior() {
    let (_dir, api) = data().await;
    check(
        &api,
        json!({"bool":{"should":{"match_all":{}},"minimum_should_match":2}}),
        &[],
    )
    .await;
    check(
        &api,
        json!({"bool":{"filter":{"match_all":{}},"minimum_should_match":1}}),
        &[],
    )
    .await;
    check(
        &api,
        json!({"bool":{"minimum_should_match":2}}),
        &["a", "b", "c", "d"],
    )
    .await;
    check(
        &api,
        json!({"match":{"title":{"query":"blue boat","minimum_should_match":3}}}),
        &[],
    )
    .await;
    check(
        &api,
        json!({"match":{"title":{"query":"blue","minimum_should_match":2}}}),
        &["a", "b", "c"],
    )
    .await;
    for (id, matched) in [("a", false), ("c", true)] {
        let body = json!({"query":{"match":{"title":{"query":"blue speed boat","minimum_should_match":"100%"}}}});
        assert_eq!(
            request(
                &api,
                &format!("/boats/_explain/{id}"),
                body.to_string(),
                200
            )
            .await["matched"],
            matched
        );
    }
}

#[tokio::test]
async fn proximity_respects_gaps_reversals_and_value_boundaries() {
    let (_dir, api) = data().await;
    let bulk = r#"{"index":{"_id":"e"}}
{"title":["blue","boat"]}
{"index":{"_id":"f"}}
{"title":"blue sky blue"}
{"index":{"_id":"g"}}
{"title":"boat sky blue"}
"#;
    assert_eq!(
        request(&api, "/boats/_bulk", bulk.into(), 200).await["errors"],
        false
    );
    let phrase =
        |query: &str, slop: u8| json!({"match_phrase":{"title":{"query":query,"slop":slop}}});
    check(&api, phrase("BLUE boat", 0), &["a"]).await;
    check(&api, phrase("blue boat", 1), &["a", "c"]).await;
    check(&api, phrase("blue boat", 2), &["a", "b", "c"]).await;
    check(&api, phrase("blue boat", 3), &["a", "b", "c", "g"]).await;
    check(&api, phrase("blue blue", 1), &["f"]).await;
    let ranked = request(
        &api,
        "/boats/_search",
        json!({"query":phrase("blue boat",3)}).to_string(),
        200,
    )
    .await;
    let rows = ranked["hits"]["hits"].as_array().unwrap();
    for (cost, id) in ["a", "c", "b", "g"].iter().enumerate() {
        assert_eq!(rows[cost]["_id"], *id);
        assert!((rows[cost]["_score"].as_f64().unwrap() - 1.0 / (cost + 1) as f64).abs() < 1e-6);
    }
    check(
        &api,
        json!({"bool":{"filter":phrase("blue boat",8)}}),
        &["a", "b", "c", "g"],
    )
    .await;
}
