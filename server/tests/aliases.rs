use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::app;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: impl ToString) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    if method == "HEAD" {
        assert!(bytes.is_empty());
    }
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn ok(api: &Router, method: &str, path: &str, body: impl ToString) -> Value {
    let (status, result) = call(api, method, path, body).await;
    assert_eq!(status, 200, "{method} {path}: {result}");
    result
}

async fn setup(api: &Router) {
    for index in ["blue", "green"] {
        let path = format!("/{index}/_doc/a");
        assert_eq!(
            call(api, "PUT", &path, json!({"edition":index})).await.0,
            201
        );
    }
    let body = json!({"actions":[{"add":{"index":"blue","alias":"live"}}]});
    assert_eq!(
        ok(api, "POST", "/_aliases", body).await["acknowledged"],
        true
    );
}

async fn verify(api: &Router, index: &str) {
    ok(api, "HEAD", "/_alias/live", "").await;
    let metadata = ok(api, "GET", "/_alias/live", "").await;
    assert_eq!(metadata, json!({(index):{"aliases":{"live":{}}}}));
    let source = json!({"edition":index});
    let doc = ok(api, "GET", "/live/_doc/a", "").await;
    assert_eq!(doc["_index"], index);
    assert_eq!(doc["_source"], source);
    assert_eq!(ok(api, "GET", "/live/_source/a", "").await, source);
    let mapping = ok(api, "GET", "/live/_mapping", "").await;
    assert_eq!(
        mapping[index]["mappings"]["properties"]["edition"]["type"],
        "text"
    );
    let query = json!({"query":{"term":{"edition.keyword":index}}});
    assert_eq!(ok(api, "POST", "/live/_count", &query).await["count"], 1);
    let hits = ok(api, "POST", "/live/_search", query).await;
    assert_eq!(hits["hits"]["total"]["value"], 1);
    assert_eq!(hits["hits"]["hits"][0]["_index"], index);
}

#[tokio::test]
async fn switch_is_atomic_and_alias_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(call(&api, "HEAD", "/_alias/live", "").await.0, 404);
    setup(&api).await;
    verify(&api, "blue").await;
    let swap = |target: &str| {
        json!({"actions":[
            {"remove":{"index":"blue","alias":"live"}},
            {"add":{"index":target,"alias":"live"}}
        ]})
    };
    let failed = call(&api, "POST", "/_aliases", swap("missing")).await;
    assert!(matches!(failed.0, 400 | 404), "{failed:?}");
    verify(&api, "blue").await;
    drop(api);
    let api = app(dir.path()).unwrap();
    verify(&api, "blue").await;
    assert_eq!(
        ok(&api, "POST", "/_aliases", swap("green")).await["acknowledged"],
        true
    );
    verify(&api, "green").await;
    ok(&api, "DELETE", "/blue", "").await;
    drop(api);
    let api = app(dir.path()).unwrap();
    verify(&api, "green").await;
    ok(
        &api,
        "POST",
        "/_aliases",
        json!({"actions":[{"remove":{"index":"green","alias":"live"}}]}),
    )
    .await;
    drop(api);
    let api = app(dir.path()).unwrap();
    for method in ["GET", "HEAD"] {
        assert_eq!(call(&api, method, "/_alias/live", "").await.0, 404);
    }
    assert_eq!(call(&api, "GET", "/live/_doc/a", "").await.0, 404);
    ok(&api, "DELETE", "/green", "").await;
}

#[tokio::test]
async fn writes_and_invalid_alias_operations_cannot_change_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    for (method, path, body) in [
        ("PUT", "/live/_doc/a", r#"{"edition":"bad"}"#),
        ("POST", "/live/_update/a", r#"{"doc":{"edition":"bad"}}"#),
        ("POST", "/live/_doc", r#"{"edition":"bad"}"#),
        ("PUT", "/live/_create/b", r#"{"edition":"bad"}"#),
        ("POST", "/live/_bulk", "{\"delete\":{\"_id\":\"a\"}}\n"),
        ("DELETE", "/live/_doc/a", ""),
        (
            "PUT",
            "/live",
            r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#,
        ),
        ("DELETE", "/live", ""),
        ("DELETE", "/blue", ""),
    ] {
        let (code, result) = call(&api, method, path, body).await;
        assert!(
            matches!(code, 400 | 403 | 409),
            "{method} {path}: {code} {result}"
        );
    }
    for body in [
        json!({"actions":[]}),
        json!({"actions":[{"add":{"index":"blue","alias":"green"}}]}),
        json!({"actions":[{"add":{"index":"green","alias":"live"}}]}),
        json!({"actions":[{"add":{"index":"blue","alias":"../bad"}}]}),
        json!({"actions":[{"add":{"index":"blue","alias":"other","filter":{"term":{"n":2}}}}]}),
        json!({"actions":[{"add":{"index":"blue","alias":"other","is_write_index":true}}]}),
        json!({"actions":[{"remove_index":{"index":"blue"}}]}),
        json!({"actions":[{"remove":{"index":"blue","alias":"live"}},{"add":{"index":"green","alias":"live","routing":"unknown"}}]}),
    ] {
        let (code, result) = call(&api, "POST", "/_aliases", &body).await;
        assert!(matches!(code, 400 | 409), "{body}: {code} {result}");
    }
    verify(&api, "blue").await;
    assert_eq!(ok(&api, "POST", "/blue/_count", "{}").await["count"], 1);
    assert_eq!(call(&api, "GET", "/_alias/other", "").await.0, 404);
}

#[tokio::test]
async fn invalid_persisted_aliases_fail_closed_without_rewriting_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(
        call(&api, "PUT", "/blue/_doc/a", json!({"edition":"blue"}))
            .await
            .0,
        201
    );
    drop(api);
    let path = dir.path().join(".aliases.json");
    for metadata in [
        "{",
        r#"{"live":"missing"}"#,
        r#"{"blue":"blue"}"#,
        r#"{"live":"blue","nested":"live"}"#,
        r#"{"../outside":"blue"}"#,
        r#"{"live":["blue"]}"#,
    ] {
        std::fs::write(&path, metadata).unwrap();
        assert!(app(dir.path()).is_err(), "accepted {metadata}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), metadata);
    }
    std::fs::write(&path, r#"{"live":"blue"}"#).unwrap();
    let api = app(dir.path()).unwrap();
    verify(&api, "blue").await;
}

#[tokio::test]
async fn read_only_follower_refuses_alias_changes_before_target_lookup() {
    use rustsearch_server::replicated_app;
    let data = tempfile::tempdir().unwrap();
    let feed = tempfile::tempdir().unwrap();
    let primary = tempfile::tempdir().unwrap();
    let _writer = replicated_app(primary.path(), Some(feed.path().to_owned()), None).unwrap();
    let api = replicated_app(data.path(), None, Some(feed.path().to_owned())).unwrap();
    let body = json!({"actions":[{"add":{"index":"absent","alias":"live"}}]});
    let (status, error) = call(&api, "POST", "/_aliases", body).await;
    assert_eq!(status, 403, "{error}");
    assert_eq!(error["error"]["reason"], "read-only replica");
    assert!(!data.path().join(".aliases.json").exists());
}

#[tokio::test]
async fn reindex_cannot_create_a_physical_index_over_an_alias() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let body = json!({"source":{"index":"green"},"dest":{"index":"live"}});
    let (status, error) = call(&api, "POST", "/_reindex", body).await;
    assert_eq!(status, 400, "{error}");
    assert_eq!(error["error"]["type"], "resource_already_exists_exception");
    assert!(!dir.path().join("index-live").exists());
    verify(&api, "blue").await;
}

#[tokio::test]
async fn analyze_and_multi_search_share_the_logical_read_name() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let token = ok(
        &api,
        "POST",
        "/live/_analyze",
        json!({"field":"edition","text":"BLUE"}),
    )
    .await;
    assert_eq!(token["tokens"][0]["token"], "blue");
    let result = ok(
        &api,
        "POST",
        "/live/_msearch",
        "{}\n{}\n{\"index\":\"live\"}\n{}\n",
    )
    .await;
    for hit in result["responses"].as_array().unwrap() {
        assert_eq!(hit["hits"]["hits"][0]["_index"], "blue");
    }
    assert_eq!(
        call(
            &api,
            "POST",
            "/live/_msearch",
            "{\"index\":\"green\"}\n{}\n"
        )
        .await
        .0,
        403
    );
}
