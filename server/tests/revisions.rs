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

#[tokio::test]
async fn bulk_conflicts_cannot_create_or_extend_mappings() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let stale = "{\"index\":{\"_id\":\"a\",\"if_seq_no\":1,\"if_primary_term\":5}}\n{\"unexpected\":true}\n";
    let path = "/jobs/_bulk";
    let (status, result) = call(&api, "POST", path, stale).await;
    assert_eq!(status, 200);
    assert_eq!(result["items"][0]["index"]["status"], 409);
    assert_eq!(call(&api, "GET", "/jobs", "").await.0, 404);
    let insert = "{\"index\":{\"_id\":\"b\"}}\n{\"n\":1}\n";
    let first = call(&api, "POST", path, &format!("{stale}{insert}"))
        .await
        .1;
    assert_eq!(first["items"][0]["index"]["status"], 409);
    assert_eq!(
        condition(&first["items"][1]["index"]),
        condition(&call(&api, "GET", "/jobs/_doc/b", "").await.1)
    );
    let mixed = format!(
        "{insert}{stale}{}",
        "{\"index\":{\"_id\":\"c\"}}\n{\"n\":\"wrong\"}\n{\"index\":{\"_id\":\"d\"}}\n{\"n\":4}\n"
    );
    let result = call(&api, "POST", path, &mixed).await.1;
    assert_eq!(result["items"][2]["index"]["status"], 400);
    for (pos, id) in [(0, "b"), (3, "d")] {
        assert_eq!(
            condition(&result["items"][pos]["index"]),
            condition(&call(&api, "GET", &format!("/jobs/_doc/{id}"), "").await.1)
        );
    }
    assert!(
        !call(&api, "GET", "/jobs/_mapping", "")
            .await
            .1
            .to_string()
            .contains("unexpected")
    );
    for meta in [
        r#"{"create":{"_id":"a","if_seq_no":0,"if_primary_term":1}}"#,
        r#"{"index":{"_id":"a","if_seq_no":0}}"#,
        r#"{"index":{"if_seq_no":0,"if_primary_term":1}}"#,
    ] {
        assert_eq!(
            call(&api, "POST", path, &format!("{meta}\n{{\"n\":2}}\n"))
                .await
                .0,
            400
        );
    }
}

#[tokio::test]
async fn per_document_versions_survive_other_writes_and_schema_rebuilds() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let path = "/jobs/_doc/a";
    let body = r#"{"n":1}"#;
    assert_eq!(call(&api, "PUT", path, body).await.1["_version"], 1);
    assert_eq!(
        call(&api, "PUT", "/jobs/_doc/b", body).await.1["_version"],
        1
    );
    assert_eq!(call(&api, "PUT", path, body).await.1["_version"], 2);
    assert_eq!(
        call(&api, "PUT", "/jobs/_doc/c", r#"{"n":2,"flag":true}"#)
            .await
            .1["_version"],
        1
    );
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(call(&api, "GET", path, "").await.1["_version"], 2);
    let batch = call(
        &api,
        "POST",
        "/jobs/_bulk",
        "{\"index\":{\"_id\":\"a\"}}\n{\"n\":4}\n",
    )
    .await
    .1;
    assert_eq!(batch["items"][0]["index"]["_version"], 3);
    assert_eq!(call(&api, "DELETE", path, "").await.1["_version"], 4);
}

#[tokio::test]
async fn java_search_flags_are_checked_before_search() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    call(&api, "PUT", "/jobs/_doc/1", r#"{"n":1}"#).await;
    let path = "/jobs/_search?typed_keys=true";
    let (status, result) = call(&api, "POST", path, "{}").await;
    assert_eq!(status, 200);
    assert_eq!(result["_shards"]["successful"], 1);
    let agg = r#"{"aggs":{"total":{"sum":{"field":"n"}}}}"#;
    assert_eq!(
        call(&api, "POST", path, agg).await.1["aggregations"]["sum#total"]["value"].as_f64(),
        Some(1.0)
    );
    assert_eq!(
        call(&api, "POST", "/jobs/_search?typed_keys=false", agg)
            .await
            .0,
        200
    );
    assert_eq!(
        call(&api, "POST", "/jobs/_search?typed_keys=invalid", "{}")
            .await
            .0,
        400
    );
}

#[tokio::test]
async fn external_versions_survive_rebuild_delete_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let path = "/jobs/_doc/a";
    let write = |v| format!("{path}?version_type=external&version={v}");
    let doc = r#"{"n":1}"#;
    for args in [
        "version=9",
        "version_type=external",
        "version=5&version_type=external&if_seq_no=0&if_primary_term=1",
        "version=5&version_type=other",
        "version=9223372036854775808&version_type=external",
    ] {
        assert_eq!(
            call(&api, "PUT", &format!("{path}?{args}"), doc).await.0,
            400
        );
    }
    assert_eq!(call(&api, "GET", "/jobs", "").await.0, 404);
    assert_eq!(call(&api, "PUT", &write(0u64), doc).await.1["_version"], 0);
    assert_eq!(call(&api, "PUT", &write(0), doc).await.0, 409);
    assert_eq!(call(&api, "DELETE", &write(7), "").await.1["_version"], 7);
    assert_eq!(
        call(&api, "PUT", "/jobs/_doc/b", r#"{"n":2,"flag":true}"#)
            .await
            .0,
        201
    );
    drop(api);
    let api = app(dir.path()).unwrap();
    assert_eq!(call(&api, "GET", path, "").await.0, 404);
    let rows = concat!(
        "{\"index\":{\"_id\":\"a\",\"version\":7,\"version_type\":\"external\"}}\n{\"stale\":true}\n",
        "{\"index\":{\"_id\":\"c\",\"version\":8,\"version_type\":\"external\"}}\n{\"n\":4}\n"
    );
    let result = call(&api, "POST", "/jobs/_bulk", rows).await.1;
    assert_eq!(result["items"][0]["index"]["status"], 409);
    assert_eq!(result["items"][1]["index"]["_version"], 8);
    assert!(
        !call(&api, "GET", "/jobs/_mapping", "")
            .await
            .1
            .to_string()
            .contains("stale")
    );
    assert_eq!(call(&api, "PUT", path, doc).await.1["_version"], 8);
    assert_eq!(call(&api, "PUT", &write(i64::MAX as u64), doc).await.0, 200);
    assert_eq!(call(&api, "PUT", path, doc).await.0, 409);
    assert_eq!(call(&api, "GET", path, "").await.1["_version"], i64::MAX);
}
