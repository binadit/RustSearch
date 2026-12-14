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

#[tokio::test]
async fn create_only_is_atomic_and_generated_ids_are_retrievable() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let a = r#"{"n":1}"#;
    let b = r#"{"n":2}"#;
    let (one, two) = tokio::join!(
        call(&api, "PUT", "/jobs/_create/a?refresh=wait_for", a),
        call(&api, "POST", "/jobs/_create/a", b)
    );
    let (created, conflict, winner) = if one.0 == 201 {
        (one, two, 1)
    } else {
        (two, one, 2)
    };
    assert_eq!(created.0, 201);
    assert_eq!(conflict.0, 409);
    assert_eq!(
        conflict.1["error"]["type"],
        "version_conflict_engine_exception"
    );
    assert_eq!(
        call(&api, "GET", "/jobs/_source/a", "").await.1,
        json!({"n":winner})
    );
    let mut previous = String::new();
    for _ in 0..2 {
        let (status, result) = call(&api, "POST", "/archive/_doc", a).await;
        assert_eq!(status, 201);
        let id = result["_id"].as_str().unwrap();
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(id, previous);
        assert_eq!(
            call(&api, "GET", &format!("/archive/_source/{id}"), "")
                .await
                .1,
            json!({"n":1})
        );
        previous = id.into();
    }
}

#[tokio::test]
async fn bulk_create_conflicts_do_not_change_documents_or_misalign_results() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let init = r#"{"create":{"_id":"a"}}
{"n":1}
{"create":{}}
{"n":2}
"#;
    let (status, first) = call(&api, "POST", "/jobs/_bulk", init).await;
    assert_eq!(status, 200);
    assert_eq!(first["items"][0]["create"]["status"], 201);
    assert_eq!(
        first["items"][1]["create"]["_id"].as_str().unwrap().len(),
        32
    );
    let req = r#"{"create":{"_id":"a"}}
{"ignored":2}
{"create":{"_id":"b"}}
{"n":"bad"}
{"create":{"_id":"c"}}
{"n":3}
{"index":{}}
{"n":4}
"#;
    let (status, bulk) = call(&api, "PUT", "/jobs/_bulk", req).await;
    assert_eq!(status, 200);
    assert_eq!(bulk["errors"], true);
    let items = &bulk["items"];
    assert_eq!(items[0]["create"]["status"], 409);
    assert_eq!(
        items[0]["create"]["error"]["type"],
        "version_conflict_engine_exception"
    );
    assert_eq!(items[1]["create"]["status"], 400);
    assert_eq!(items[2]["create"]["status"], 201);
    assert_eq!(items[3]["index"]["status"], 201);
    assert_eq!(
        call(&api, "GET", "/jobs/_source/a", "").await.1,
        json!({"n":1})
    );
    assert_eq!(call(&api, "GET", "/jobs/_count", "").await.1["count"], 4);
    assert!(
        call(&api, "GET", "/jobs/_mapping", "").await.1["jobs"]["mappings"]["properties"]
            .get("ignored")
            .is_none()
    );
}

#[tokio::test]
async fn followers_refuse_create_even_before_parsing() {
    let data = tempfile::tempdir().unwrap();
    let feed = tempfile::tempdir().unwrap();
    let primary = tempfile::tempdir().unwrap();
    let _writer = replicated_app(primary.path(), Some(feed.path().to_owned()), None).unwrap();
    let api = replicated_app(data.path(), None, Some(feed.path().to_owned())).unwrap();
    for (method, path) in [
        ("POST", "/jobs/_doc"),
        ("POST", "/jobs/_create/a"),
        ("PUT", "/jobs/_create/a"),
        ("POST", "/jobs/_bulk"),
    ] {
        let (status, error) = call(&api, method, path, "").await;
        assert_eq!(status, 403);
        assert_eq!(error["error"]["reason"], "read-only replica");
    }
}
