use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: &str) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let data = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_query_is_valid_exactly_when_count_runs_it() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mapping = r#"{"mappings":{"properties":{"k":{"type":"keyword"},"n":{"type":"long"},"t":{"type":"text"}}}}"#;
    assert_eq!(call(&api, "PUT", "/items", mapping).await.0, 200);
    let doc = r#"{"k":"a","n":1,"t":"red bike"}"#;
    assert!(call(&api, "PUT", "/items/_doc/1", doc).await.0 < 300);
    let (mut good, mut bad) = (0, 0);
    for body in [
        "",
        r#"{"query":{"match_all":{}}}"#,
        r#"{"query":{"term":{"k":"a"}}}"#,
        r#"{"query":{"match":{"t":"bike"}}}"#,
        r#"{"query":{"range":{"n":{"gte":1}}}}"#,
        r#"{"query":{"bool":{"filter":[{"term":{"k":"a"}}]}}}"#,
        r#"{"query":{"range":{"n":{"gte":"x"}}}}"#,
        r#"{"query":{"term":{"n":"x"}}}"#,
        r#"{"query":{"nope":{}}}"#,
        r#"{"query":{"match":{"absent":"x"}}}"#,
        r#"{"query":{"exists":{"field":"t"}}}"#,
        r#"{"query":{"term":{"k":"a"}},"size":1}"#,
        r#"{"query":"#,
        "[]",
    ] {
        let count = call(&api, "POST", "/items/_count", body).await.0;
        let (status, answer) = call(&api, "POST", "/items/_validate/query", body).await;
        assert_eq!(status, 200, "{body}: {answer}");
        assert_eq!(answer["valid"], json!(count == 200), "{body}: {answer}");
        assert!(answer.get("error").is_none() && answer.get("explanations").is_none());
        let global = call(&api, "GET", "/_validate/query", body).await;
        assert_eq!(global, (200, answer.clone()), "{body}");
        let (_, why) = call(&api, "GET", "/items/_validate/query?explain=true", body).await;
        assert_eq!(why["valid"], answer["valid"]);
        if count == 200 {
            good += 1;
            assert_eq!(why["explanations"], json!([{"index":"items","valid":true}]));
        } else {
            bad += 1;
            let reason = why.get("error").unwrap_or(&why["explanations"][0]["error"]);
            assert!(reason.is_string(), "{body}: {why}");
        }
    }
    assert!(good >= 6 && bad >= 6, "{good} {bad}");
    // An object without a query is a mistake in the request, unlike no body.
    for path in [
        "/items/_validate/query",
        "/items/_validate/query?explain=true",
        "/_validate/query",
    ] {
        let (status, answer) = call(&api, "POST", path, "{}").await;
        assert_eq!(status, 400, "{path}: {answer}");
        assert_eq!(
            answer["error"]["type"],
            "action_request_validation_exception"
        );
    }
}

#[tokio::test]
async fn aliases_check_every_target_and_bad_requests_fail() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (name, kind) in [("one", "long"), ("two", "keyword")] {
        let body = json!({"mappings":{"properties":{"f":{"type":kind}}}});
        assert_eq!(
            call(&api, "PUT", &format!("/{name}"), &body.to_string())
                .await
                .0,
            200
        );
    }
    let bind =
        r#"{"actions":[{"add":{"alias":"both","indices":["one","two"],"is_write_index":false}}]}"#;
    assert_eq!(call(&api, "POST", "/_aliases", bind).await.0, 200);
    let (status, out) = call(
        &api,
        "POST",
        "/both/_validate/query?explain=true",
        r#"{"query":{"term":{"f":"word"}}}"#,
    )
    .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["valid"], false);
    assert_eq!(out["_shards"], json!({"total":2,"successful":2,"failed":0}));
    assert_eq!(out["explanations"][0]["index"], "one");
    assert_eq!(out["explanations"][0]["valid"], false);
    assert_eq!(out["explanations"][1], json!({"index":"two","valid":true}));
    for (path, expected) in [
        ("/absent/_validate/query", 404),
        ("/one/_validate/query?explain=maybe", 400),
        ("/one/_validate/query?rewrite=true", 400),
        ("/one/_validate/query?explain=true&explain=true", 400),
        ("/one,two/_validate/query", 400),
        ("/_validate/query?explain=true", 400),
        ("/one/_validate/other", 404),
    ] {
        let (status, body) = call(&api, "GET", path, "").await;
        assert_eq!(status, expected, "{path}: {body}");
    }
    assert_eq!(call(&api, "PUT", "/one/_validate/query", "").await.0, 405);
}
