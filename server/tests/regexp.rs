use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(api: &Router, path: &str, body: String, status: u16) -> Value {
    let request = Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let reply = api.clone().oneshot(request).await.unwrap();
    let code = reply.status();
    let data: Value =
        serde_json::from_slice(&to_bytes(reply.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(code, status, "{data}");
    data
}

#[tokio::test]
async fn regexp_matches_complete_keyword_values_and_rejects_unsupported_options() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let values = [
        "AB-01", "AB-2", "AB-12a", "ab-03", "AB-🐱", "AB-", "AB-234", "ZAB-01", "AB-1A1",
    ];
    let mut body = String::new();
    for (i, word) in values.iter().enumerate() {
        body.push_str(&format!(
            "{}\n{}\n",
            json!({"index":{"_id":i.to_string()}}),
            json!({"word":word})
        ));
    }
    assert_eq!(send(&api, "/items/_bulk", body, 200).await["errors"], false);
    let regexp = |pattern: &str| json!({"regexp":{"word.keyword":pattern}});
    for (pattern, expected) in [
        ("AB-01", 1),
        ("AB-0", 0),
        ("AB-[0-9]+", 3),
        ("AB-[0-9][0-9]", 1),
        ("AB-.", 2),
        ("AB-.*", 7),
        ("AB-.*[0-9]", 4),
        ("AB-.*1", 2),
        ("AB-.*[a-z]+", 1),
    ] {
        let q = json!({"query":regexp(pattern)});
        let reply = send(&api, "/items/_search", q.to_string(), 200).await;
        assert_eq!(reply["hits"]["total"]["value"], expected, "{pattern}");
    }
    let query = json!({"bool":{"filter":{"regexp":{"word.keyword":{"value":"AB-.*"}}},"must_not":{"term":{"word.keyword":"AB-01"}}}});
    assert_eq!(
        send(
            &api,
            "/items/_count",
            json!({"query":query}).to_string(),
            200
        )
        .await["count"],
        6
    );
    for query in [
        json!({"regexp":{"word":"AB.*"}}),
        json!({"regexp":{"word.keyword":{"value":"AB.*","flags":"NONE"}}}),
        json!({"regexp":{"word.keyword":{"value":"AB.*","case_insensitive":true}}}),
        json!({"bool":{"must":regexp("AB.*"),"must_not":regexp("AB-.*")}}),
    ] {
        send(
            &api,
            "/items/_search",
            json!({"query":query}).to_string(),
            400,
        )
        .await;
    }
    for pattern in [
        ".*",
        "A.*",
        "AB.+",
        "AB[A-z]",
        "AB.*.*",
        "AB\\.",
        "AB-?",
        "AB(a|b)",
        "AB[0-9]{2}",
        "AB@",
        "AB#",
        "AB[0-9]++",
        &"a".repeat(64),
        &"a".repeat(129),
    ] {
        send(
            &api,
            "/items/_search",
            json!({"query":regexp(pattern)}).to_string(),
            400,
        )
        .await;
    }
}
