use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{app, replicated_app};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: &str) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let data = to_bytes(res.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
}

fn condition(row: &Value) -> String {
    format!(
        "?if_seq_no={}&if_primary_term={}",
        row["_seq_no"].as_u64().unwrap(),
        row["_primary_term"].as_u64().unwrap()
    )
}

#[tokio::test]
async fn stale_updates_never_overwrite_a_committed_revision() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let path = "/jobs/_doc/a";
    let body = r#"{"n":1}"#;
    let (status, first) = call(&api, "PUT", path, body).await;
    assert_eq!(status, 201);
    let first_guard = condition(&first);
    assert_eq!(condition(&call(&api, "GET", path, "").await.1), first_guard);
    let guarded = format!("{path}{first_guard}&refresh=wait_for");
    let (one, two) = tokio::join!(
        call(&api, "PUT", &guarded, body),
        call(&api, "PUT", &guarded, body)
    );
    let mut codes = [one.0, two.0];
    codes.sort();
    assert_eq!(codes, [200, 409]);
    let latest = condition(&call(&api, "GET", path, "").await.1);
    assert_ne!(latest, first_guard);
    assert_eq!(
        call(&api, "PUT", "/jobs/_doc/b", r#"{"n":2,"extra":false}"#)
            .await
            .0,
        201
    );
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(condition(&call(&api, "GET", path, "").await.1), latest);
    assert_eq!(call(&api, "DELETE", &guarded, "").await.0, 409);
    let patch = format!("/jobs/_update/a{latest}");
    assert_eq!(
        call(&api, "POST", &patch, r#"{"doc":{"n":3}}"#).await.0,
        200
    );
    assert_eq!(
        call(&api, "POST", &patch, r#"{"doc":{"n":4}}"#).await.0,
        409
    );
    let before = condition(&call(&api, "GET", path, "").await.1);
    assert_eq!(
        call(
            &api,
            "POST",
            "/jobs/_bulk",
            "{\"index\":{\"_id\":\"a\"}}\n{\"n\":4}\n"
        )
        .await
        .0,
        200
    );
    assert_eq!(
        call(&api, "DELETE", &format!("{path}{before}"), "").await.0,
        409
    );
    let current = condition(&call(&api, "GET", path, "").await.1);
    assert_eq!(
        call(&api, "DELETE", &format!("{path}{current}"), "")
            .await
            .0,
        200
    );
    assert_eq!(
        call(&api, "PUT", &format!("{path}{current}"), body).await.0,
        409
    );
    let fresh = call(&api, "PUT", path, body).await.1;
    assert_ne!(condition(&fresh), current);
    assert_eq!(
        call(&api, "GET", "/jobs/_source/a", "").await.1,
        json!({"n":1})
    );
}

#[tokio::test]
async fn invalid_preconditions_cannot_create_an_index() {
    let dir = tempfile::tempdir().unwrap();
    let api = replicated_app(dir.path(), None, None).unwrap();
    for (suffix, status) in [
        ("if_seq_no=0", 400),
        ("if_primary_term=1", 400),
        ("if_primary_term=0&if_seq_no=0", 400),
        ("if_primary_term=1&if_seq_no=0&if_seq_no=1", 400),
        ("if_primary_term=1&if_seq_no=0", 409),
    ] {
        assert_eq!(
            call(
                &api,
                "PUT",
                &format!("/items/_doc/a?{suffix}"),
                r#"{"n":1}"#
            )
            .await
            .0,
            status
        );
        assert_eq!(call(&api, "GET", "/items", "").await.0, 404);
    }
}
