use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: &str, status: u16) -> Value {
    let response = api
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), status, "{method} {path}");
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn physical_readers_are_counted_once_and_aliases_resolve() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let global = "/_stats/docs";
    let empty = call(&api, "GET", global, "", 200).await;
    assert_eq!(
        empty,
        json!({"_shards":{"total":0,"successful":0,"failed":0},"_all":{"primaries":{},"total":{}},"indices":{}})
    );
    let missing = call(&api, "GET", "/codes/_stats/docs", "", 404).await;
    assert_eq!(missing["error"]["type"], "index_not_found_exception");
    let bulk = concat!(
        "{\"index\":{\"_id\":\"1\"}}\n{\"n\":1}\n",
        "{\"index\":{\"_id\":\"2\"}}\n{\"n\":2}\n"
    );
    call(&api, "POST", "/codes/_bulk", bulk, 200).await;
    call(&api, "PUT", "/other/_doc/3", r#"{"n":3}"#, 201).await;
    call(
        &api,
        "POST",
        "/_aliases",
        r#"{"actions":[{"add":{"index":"codes","alias":"live"}}]}"#,
        200,
    )
    .await;
    let before = call(&api, "GET", "/codes/_stats/docs", "", 200).await;
    assert_eq!(
        before["_all"]["total"]["docs"],
        json!({"count":2,"deleted":0})
    );
    call(&api, "DELETE", "/codes/_doc/1", "", 200).await;
    let scoped = call(&api, "GET", "/codes/_stats/docs", "", 200).await;
    assert_eq!(
        scoped,
        call(&api, "GET", "/live/_stats/docs", "", 200).await
    );
    assert_eq!(
        scoped["_shards"],
        json!({"total":1,"successful":1,"failed":0})
    );
    assert_eq!(scoped["_all"], scoped["indices"]["codes"]);
    assert_eq!(scoped["indices"].as_object().unwrap().len(), 1);
    let docs = json!({"count":1,"deleted":1});
    assert_eq!(
        scoped["_all"],
        json!({"primaries":{"docs":docs},"total":{"docs":docs}})
    );
    let all = call(&api, "GET", global, "", 200).await;
    assert_eq!(all["_all"]["total"]["docs"], json!({"count":2,"deleted":1}));
    assert_eq!(all["indices"].as_object().unwrap().len(), 2);
    assert_eq!(all["_shards"], json!({"total":2,"successful":2,"failed":0}));
    assert_eq!(all["indices"]["codes"], scoped["_all"]);
    for path in [global, "/codes/_stats/docs"] {
        call(&api, "GET", path, "{}", 400).await;
        call(&api, "GET", &format!("{path}?level=shards"), "", 400).await;
    }
    call(&api, "GET", "/*/_stats/docs", "", 400).await;
}
