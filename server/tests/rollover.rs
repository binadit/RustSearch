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
        .header("x-rustsearch-single-target", "true")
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

fn mapping() -> Value {
    json!({"mappings":{"properties":{"tag":{"type":"keyword"}}}})
}
async fn setup(api: &Router) {
    ok(api, "PUT", "/blue", mapping()).await;
    ok(
        api,
        "POST",
        "/_aliases",
        json!({"actions":[{"add":{"index":"blue","alias":"live","is_write_index":true}}]}),
    )
    .await;
    assert_eq!(
        call(
            api,
            "PUT",
            "/live/_doc/a?require_alias=true",
            json!({"tag":"one"})
        )
        .await
        .0,
        201
    );
}
#[tokio::test]
async fn dry_run_threshold_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let path = "/live/_rollover/green";
    for (max, dry, rolled) in [(2, false, false), (1, true, false), (1, false, true)] {
        let mut body = mapping();
        body["conditions"] = json!({"max_docs":max});
        let v = ok(&api, "POST", &format!("{path}?dry_run={dry}"), body).await;
        assert_eq!(
            v,
            json!({"old_index":"blue","new_index":"green","rolled_over":rolled,"acknowledged":rolled,"shards_acknowledged":rolled,"dry_run":dry,"conditions":{format!("[max_docs: {max}]"):max==1}})
        );
        assert_eq!(dir.path().join("index-green").exists(), rolled);
    }
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(
        ok(&api, "GET", "/_alias/live", "").await,
        json!({"green":{"aliases":{"live":{"is_write_index":true}}}})
    );
    assert_eq!(call(&api, "GET", "/live/_doc/a", "").await.0, 404);
    assert_eq!(
        ok(&api, "GET", "/blue/_doc/a", "").await["_source"]["tag"],
        "one"
    );
}
#[tokio::test]
async fn requires_opt_in_and_fresh_name_even_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let path = "/live/_rollover/green";
    for (flags, expected) in [
        (vec![], 400),
        (vec!["false"], 400),
        (vec!["true", "true"], 400),
    ] {
        let mut req = Request::post(path);
        for value in flags {
            req = req.header("x-rustsearch-single-target", value);
        }
        assert_eq!(
            api.clone()
                .oneshot(req.body(Body::from(mapping().to_string())).unwrap())
                .await
                .unwrap()
                .status(),
            expected
        );
    }
    for body in [
        json!({}),
        json!({"conditions":{"max_docs":-1},"mappings":mapping()["mappings"]}),
        json!({"aliases":{},"mappings":mapping()["mappings"]}),
        json!({"mappings":{"_meta":{"rustsearch_import_id":"a".repeat(64)},"properties":{"tag":{"type":"keyword"}}}}),
    ] {
        assert_eq!(call(&api, "POST", path, body).await.0, 400);
    }
    for p in [
        "/blue/_rollover/green",
        "/live/_rollover/live",
        "/live/_rollover/blue",
        "/live/_rollover/green?dry_run=true&dry_run=false",
        "/live/_rollover/green?max_docs=2",
    ] {
        assert_eq!(call(&api, "POST", p, mapping()).await.0, 400);
    }
    ok(
        &api,
        "POST",
        "/_aliases",
        json!({"actions":[{"add":{"index":"blue","alias":"read"}}]}),
    )
    .await;
    assert_eq!(
        call(&api, "POST", "/read/_rollover/green", mapping())
            .await
            .0,
        400
    );
    assert!(!dir.path().join("index-green").exists());
    // Simulate the durable state between directory publication and alias commit.
    ok(&api, "PUT", "/green", mapping()).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    for suffix in ["", "?dry_run=true"] {
        let (status, error) = call(&api, "POST", &format!("{path}{suffix}"), mapping()).await;
        assert_eq!(status, 400);
        assert_eq!(error["error"]["type"], "resource_already_exists_exception");
    }
    ok(&api, "GET", "/green/_mapping", "").await;
    assert_eq!(ok(&api, "GET", "/live/_doc/a", "").await["_index"], "blue");
}
#[tokio::test]
async fn commit_failure_keeps_old_target_and_preserves_new_directory() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    let manifest = dir.path().join(".aliases.json");
    let backup = dir.path().join("backup");
    std::fs::rename(&manifest, &backup).unwrap();
    std::fs::create_dir(&manifest).unwrap();
    assert_eq!(
        call(&api, "POST", "/live/_rollover/green", mapping())
            .await
            .0,
        500
    );
    ok(&api, "GET", "/green/_mapping", "").await;
    assert_eq!(ok(&api, "GET", "/live/_doc/a", "").await["_index"], "blue");
    drop(api);
    std::fs::remove_dir(&manifest).unwrap();
    std::fs::rename(&backup, &manifest).unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(
        call(&api, "POST", "/live/_rollover/green", mapping())
            .await
            .0,
        400
    );
    assert_eq!(ok(&api, "GET", "/live/_doc/a", "").await["_index"], "blue");
}

#[tokio::test]
async fn template_rollover_is_explicit_and_handles_concurrent_retries() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    ok(
        &api,
        "PUT",
        "/_index_template/fresh",
        json!({"index_patterns":["green"],"template":mapping()}),
    )
    .await;
    let path = "/live/_rollover/green";
    let req = Request::post(format!("{path}?dry_run=true"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(api.clone().oneshot(req).await.unwrap().status(), 200);
    let (a, b) = tokio::join!(call(&api, "POST", path, ""), call(&api, "POST", path, ""));
    let mut codes = [a.0, b.0];
    codes.sort();
    assert!(matches!(codes, [200, 400 | 429]));
    let (status, result) = call(
        &api,
        "PUT",
        "/live/_doc/b?require_alias=true",
        json!({"tag":"two"}),
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(result["_index"], "green");
    assert_eq!(
        ok(&api, "GET", "/blue/_doc/a", "").await["_source"]["tag"],
        "one"
    );
}

#[tokio::test]
async fn read_only_follower_refuses_rollover() {
    use rustsearch_server::replicated_app;
    let data = tempfile::tempdir().unwrap();
    let feed = tempfile::tempdir().unwrap();
    let primary = tempfile::tempdir().unwrap();
    let _writer = replicated_app(primary.path(), Some(feed.path().to_owned()), None).unwrap();
    let api = replicated_app(data.path(), None, Some(feed.path().to_owned())).unwrap();
    let (status, error) = call(&api, "POST", "/live/_rollover/green", mapping()).await;
    assert_eq!(status, 403, "{error}");
    assert!(!data.path().join("index-green").exists());
}

async fn numbered(api: &Router, name: &str) {
    ok(api, "PUT", &format!("/{name}"), mapping()).await;
    ok(
        api,
        "PUT",
        &format!("/{name}/_alias/live"),
        json!({"is_write_index":true}),
    )
    .await;
}

#[tokio::test]
async fn automatic_rollover_uses_locked_target_and_does_not_replay_conditions() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    numbered(&api, "logs-009").await;
    let path = "/live/_rollover";
    let mut body = mapping();
    body["conditions"] = json!({"max_docs":1});
    let preview = Request::post("/live/_rollover?dry_run=true")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = api.clone().oneshot(preview).await.unwrap();
    assert_eq!(response.status(), 200);
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
    assert_eq!(result["new_index"], "logs-000010");
    assert_eq!(result["rolled_over"], false);
    assert_eq!(ok(&api, "POST", path, &body).await["rolled_over"], false);
    assert_eq!(
        call(
            &api,
            "PUT",
            "/live/_doc/a?require_alias=true",
            json!({"tag":"one"})
        )
        .await
        .0,
        201
    );
    let request = Request::post(path)
        .body(Body::from(body.to_string()))
        .unwrap();
    assert_eq!(api.clone().oneshot(request).await.unwrap().status(), 400);
    assert!(!dir.path().join("index-logs-000010").exists());
    let result = ok(&api, "POST", path, &body).await;
    assert_eq!(result["rolled_over"], true);
    assert_eq!(result["new_index"], "logs-000010");
    drop(api);
    let api = app(dir.path()).unwrap();
    let retry = ok(&api, "POST", path, &body).await;
    assert_eq!(retry["old_index"], "logs-000010");
    assert_eq!(retry["new_index"], "logs-000011");
    assert_eq!(retry["rolled_over"], false);
    assert!(!dir.path().join("index-logs-000011").exists());
    assert_eq!(
        ok(&api, "GET", "/logs-009/_doc/a", "").await["_source"]["tag"],
        "one"
    );
}

#[tokio::test]
async fn numbered_rollover_never_skips_an_occupied_name() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    numbered(&api, "logs-999999").await;
    ok(&api, "PUT", "/logs-999999/_alias/logs-1000000", "").await;
    for dry in [true, false] {
        let path = format!("/live/_rollover?dry_run={dry}");
        let (status, error) = call(&api, "POST", &path, mapping()).await;
        assert_eq!(status, 400);
        assert_eq!(error["error"]["type"], "resource_already_exists_exception");
    }
    ok(&api, "DELETE", "/logs-999999/_alias/logs-1000000", "").await;
    ok(&api, "PUT", "/logs-1000000", mapping()).await;
    assert_eq!(
        call(&api, "POST", "/live/_rollover", mapping()).await.0,
        400
    );
    assert_eq!(
        ok(&api, "GET", "/_alias/live", "").await,
        json!({"logs-999999":{"aliases":{"live":{"is_write_index":true}}}})
    );
    assert!(!dir.path().join("index-logs-1000001").exists());
}

#[tokio::test]
async fn invalid_suffix_requires_explicit_target() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    setup(&api).await;
    assert_eq!(
        call(&api, "POST", "/live/_rollover", mapping()).await.0,
        400
    );
    assert_eq!(
        ok(&api, "POST", "/live/_rollover/green", mapping()).await["new_index"],
        "green"
    );
}
