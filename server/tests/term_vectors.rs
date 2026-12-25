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
    let mut body: Value = serde_json::from_slice(&data).unwrap_or(Value::Null);
    if let Some(body) = body.as_object_mut() {
        body.remove("took");
    }
    (status, body)
}

#[tokio::test]
async fn reports_terms_of_stored_and_supplied_documents() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let mapping = r#"{"mappings":{"properties":{"t":{"type":"text"},"k":{"type":"keyword"}}}}"#;
    assert_eq!(call(&api, "PUT", "/items", mapping).await.0, 200);
    assert_eq!(
        call(
            &api,
            "PUT",
            "/items/_doc/a%2Fb",
            r#"{"t":"Red bike red","k":"X"}"#
        )
        .await
        .0,
        201
    );
    assert_eq!(call(&api, "PUT", "/items/_alias/live", "").await.0, 200);
    let bike = json!({"term_freq":1,"tokens":[{"position":1,"start_offset":4,"end_offset":8}]});
    let red = json!({"term_freq":2,"tokens":[{"position":0,"start_offset":0,"end_offset":3},{"position":2,"start_offset":9,"end_offset":12}]});
    let statistics = json!({"sum_doc_freq":2,"doc_count":1,"sum_ttf":3});
    let whole = json!({"_index":"items","_id":"a/b","_version":1,"found":true,
        "term_vectors":{"t":{"field_statistics":statistics,"terms":{"bike":bike,"red":red}}}});
    for (method, path, body) in [
        ("GET", "/items/_termvectors/a%2Fb?fields=t", ""),
        ("GET", "/live/_termvectors/a%2Fb?fields=t,absent", ""),
        (
            "POST",
            "/items/_termvectors/a%2Fb",
            r#"{"fields":["t"],"payloads":false}"#,
        ),
    ] {
        assert_eq!(
            call(&api, method, path, body).await,
            (200, whole.clone()),
            "{path}"
        );
    }
    let path = "/items/_termvectors/a%2Fb?fields=t&positions=false&offsets=false&field_statistics=false&term_statistics=true";
    assert_eq!(
        call(&api, "GET", path, "").await.1["term_vectors"]["t"],
        json!({"terms":{"bike":{"doc_freq":1,"ttf":1,"term_freq":1},"red":{"doc_freq":1,"ttf":2,"term_freq":2}}})
    );
    assert_eq!(
        call(&api, "GET", "/items/_termvectors/no?fields=t", "").await,
        (
            200,
            json!({"_index":"items","_id":"no","_version":0,"found":false})
        )
    );
    let supplied = r#"{"doc":{"t":"car"},"fields":["t"],"field_statistics":false,"offsets":false}"#;
    assert_eq!(
        call(&api, "POST", "/items/_termvectors", supplied).await,
        (
            200,
            json!({"_index":"items","_version":0,"found":true,
            "term_vectors":{"t":{"terms":{"car":{"term_freq":1,"tokens":[{"position":0}]}}}}})
        )
    );
    // Nothing was stored or added to the mapping.
    assert_eq!(call(&api, "GET", "/items/_count", "").await.1["count"], 1);

    for (path, body, status) in [
        ("/items/_termvectors/1", "", 400),
        ("/items/_termvectors/1?fields=t*", "", 400),
        ("/items/_termvectors/1?fields=t,", "", 400),
        ("/items/_termvectors/1?fields=t&fields=k", "", 400),
        ("/items/_termvectors/1?fields=t", r#"{"fields":["t"]}"#, 400),
        ("/items/_termvectors/1?fields=t&offsets=1", "", 400),
        ("/items/_termvectors/1?fields=t&routing=x", "", 400),
        (
            "/items/_termvectors/1?fields=t",
            r#"{"doc":{"t":"x"}}"#,
            400,
        ),
        (
            "/items/_termvectors/1?fields=t",
            r#"{"filter":{"max_num_terms":3}}"#,
            400,
        ),
        ("/items/_termvectors?fields=t", "", 400),
        ("/items/_termvectors?fields=t", r#"{"doc":"x"}"#, 400),
        (
            "/items/_termvectors?fields=t",
            r#"{"doc":{"unknown":"x"}}"#,
            400,
        ),
        ("/none/_termvectors/1?fields=t", "", 404),
        ("/items,live/_termvectors/1?fields=t", "", 400),
    ] {
        let reply = call(&api, "POST", path, body).await;
        assert_eq!(reply.0, status, "{path} {body}: {}", reply.1);
    }
}
