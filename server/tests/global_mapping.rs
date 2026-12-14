use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, req: Request<Body>, code: u16) -> Value {
    let res = api.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), code);
    let bytes = to_bytes(res.into_body(), 65536).await.unwrap();
    if bytes.is_empty() || code == 413 {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

async fn get(api: &Router, url: &str) -> Value {
    call(api, Request::get(url).body(Body::empty()).unwrap(), 200).await
}

async fn put(api: &Router, url: &str, body: Value, code: u16) {
    let text = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    call(api, Request::put(url).body(Body::from(text)).unwrap(), code).await;
}

async fn check(api: &Router, expected: &Value) {
    for path in ["/_mapping", "/_mappings"] {
        assert_eq!(&get(api, path).await, expected);
    }
}
#[tokio::test]
async fn mappings_pin_live_physical_names_and_preserve_meta() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    check(&api, &json!({})).await;
    let mapping = json!({"mappings":{"_meta":{"rustsearch_import_id":"a".repeat(64)},"properties":{"name":{"type":"text","fields":{"keyword":{"type":"keyword"}}},"item":{"properties":{"sku":{"type":"keyword"}}}}}});
    put(&api, "/stock", mapping.clone(), 200).await;
    put(&api, "/stock/_alias/products", Value::Null, 200).await;
    let ordinary = json!({"stock":mapping});
    check(&api, &ordinary).await;
    for name in ["stock", "products"] {
        assert_eq!(get(&api, &format!("/{name}/_mappings")).await, ordinary);
    }
    let template = json!({"index_patterns":["events*"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"},"rank":{"type":"long"}}}}});
    put(&api, "/_index_template/t", template.clone(), 200).await;
    put(&api, "/_data_stream/events", Value::Null, 200).await;
    let uuid =
        get(&api, "/_data_stream/events").await["data_streams"][0]["indices"][0]["index_uuid"]
            .to_string();
    let req = Request::post("/events/_rollover")
        .header("if-match", uuid)
        .header("x-rustsearch-stream-rollover", "true")
        .body(Body::empty())
        .unwrap();
    call(&api, req, 200).await;
    let mut expected =
        json!({".ds-events-000001":template["template"],".ds-events-000002":template["template"]});
    assert_eq!(get(&api, "/events/_mappings").await, expected);
    expected["stock"] = mapping;
    check(&api, &expected).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    check(&api, &expected).await;
    let uuid =
        get(&api, "/_data_stream/events").await["data_streams"][0]["indices"][1]["index_uuid"]
            .to_string();
    call(
        &api,
        Request::delete("/_data_stream/events")
            .header("if-match", uuid)
            .body(Body::empty())
            .unwrap(),
        200,
    )
    .await;
    check(&api, &ordinary).await;
}
#[tokio::test]
async fn scoped_admin_and_limits() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    put(&api, "/stock/_doc/a", json!({"n":1}), 201).await;
    for path in ["/_mapping", "/_mappings"] {
        for req in [
            Request::get(format!("{path}?pretty=true"))
                .body(Body::empty())
                .unwrap(),
            Request::get(path).body(Body::from("{}")).unwrap(),
            Request::get(path)
                .header("origin", "http://localhost")
                .body(Body::empty())
                .unwrap(),
            Request::head(path).body(Body::empty()).unwrap(),
        ] {
            assert!(call(&api, req, 400).await.get("stock").is_none());
        }
        call(
            &api,
            Request::get(path)
                .body(Body::from(" ".repeat(1025)))
                .unwrap(),
            413,
        )
        .await;
        call(
            &api,
            Request::get(path)
                .extension(rustsearch_server::ScopedGrant)
                .body(Body::empty())
                .unwrap(),
            403,
        )
        .await;
        call(
            &api,
            Request::get(path)
                .header("x-rustsearch-physical-read", "v1")
                .body(Body::empty())
                .unwrap(),
            403,
        )
        .await;
        call(&api, Request::post(path).body(Body::empty()).unwrap(), 405).await;
    }
    call(
        &api,
        Request::get("/absent/_mappings")
            .body(Body::empty())
            .unwrap(),
        404,
    )
    .await;
}
