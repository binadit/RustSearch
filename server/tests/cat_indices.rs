use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, req: Request<Body>, status: u16) -> Value {
    let response = api.clone().oneshot(req).await.unwrap();
    assert_eq!(response.status(), status);
    if status == 200 {
        assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
    }
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

async fn get(api: &Router, path: &str, status: u16) -> Value {
    call(api, Request::get(path).body(Body::empty()).unwrap(), status).await
}

async fn put(api: &Router, path: &str, text: &str, status: u16) {
    let res = api
        .clone()
        .oneshot(
            Request::put(path)
                .body(Body::from(text.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), status);
}

#[tokio::test]
async fn physical_and_alias_rows_match_default_and_column_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    put(&api, "/stock/_doc/a", r#"{"n":1}"#, 201).await;
    put(&api, "/stock/_alias/current", "", 200).await;
    for target in ["", "/stock", "/current"] {
        let path = format!("/_cat/indices{target}");
        let expected = json!([{"index":"stock","health":"green","status":"open","docs.count":"1"}]);
        assert_eq!(get(&api, &path, 200).await, expected);
        assert_eq!(
            get(&api, &format!("{path}?format=json"), 200).await,
            expected
        );
        assert_eq!(
            get(
                &api,
                &format!("{path}?format=json&h=h,s,i,idx,dc,docsCount"),
                200
            )
            .await,
            json!([{"h":"green","s":"open","i":"stock","idx":"stock","dc":"1","docsCount":"1"}])
        );
    }
    assert_eq!(
        get(&api, "/_cat/indices/missing?format=json", 404).await["error"]["type"],
        "index_not_found_exception"
    );
}

#[tokio::test]
async fn strict_names_columns_and_local_middleware() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for suffix in [
        "/a,b",
        "/a%2Cb",
        "/*",
        "/.ds-events-000001",
        "?h=index",
        "?format=json&h=dc,dc",
        "/x?format=json&h=store.size",
        "?format=json&h=x",
        "?format=json&h=index&h=docs.count",
        "?format=json&ts=false",
        "/x?format=txt",
        "?format=json&format=json",
        "?format=json&h=",
    ] {
        get(&api, &format!("/_cat/indices{suffix}"), 400).await;
    }
    call(
        &api,
        Request::get("/_cat/indices/a")
            .header("host", "example.com")
            .body(Body::empty())
            .unwrap(),
        403,
    )
    .await;
    call(
        &api,
        Request::get("/_cat/indices/a")
            .body(Body::from("{}"))
            .unwrap(),
        400,
    )
    .await;
}
