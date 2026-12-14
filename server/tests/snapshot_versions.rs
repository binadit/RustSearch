use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{app, replicated_app, restore_snapshot};
use serde_json::{Value, json};
use std::fs;
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, status: u16) -> Value {
    let body = if method == "PUT" { r#"{"n":1}"# } else { "" };
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let reply = api.clone().oneshot(request).await.unwrap();
    let code = reply.status();
    let bytes = to_bytes(reply.into_body(), 65536).await.unwrap();
    assert_eq!(
        code,
        status,
        "{method} {path}: {}",
        String::from_utf8_lossy(&bytes)
    );
    serde_json::from_slice(&bytes).unwrap()
}

fn external(id: &str, version: u64) -> String {
    format!("/orders/_doc/{id}?version_type=external&version={version}")
}

#[tokio::test]
async fn follower_preserves_live_versions_including_zero_and_large_integers() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("primary");
    let feed = tmp.path().join("feed");
    let api = app(&source).unwrap();
    let items = [("zero", 0u64), ("large", i64::MAX as u64)];
    for (id, version) in items {
        assert_eq!(
            call(&api, "PUT", &external(id, version), 201).await["_version"],
            version
        );
    }
    call(&api, "PUT", "/orders/_doc/replaced", 201).await;
    call(&api, "PUT", "/orders/_doc/replaced", 200).await;
    drop(api);
    // Initial publication is synchronous. No timer or sleep is needed.
    let _writer = replicated_app(&source, Some(feed.clone()), None).unwrap();
    let follower = replicated_app(&tmp.path().join("reader"), None, Some(feed)).unwrap();
    let mut versions = Vec::new();
    for id in ["zero", "large", "replaced"] {
        let row = call(&follower, "GET", &format!("/orders/_doc/{id}"), 200).await;
        assert_eq!(row["_source"], json!({"n":1}));
        versions.push(row["_version"].as_u64().unwrap());
    }
    assert_eq!(versions, [0, i64::MAX as u64, 2]);
    call(&follower, "PUT", &external("zero", 1), 403).await;
}

#[tokio::test]
async fn restored_writer_rejects_stale_events_after_delete_and_old_revision_tokens() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("primary");
    let feed = tmp.path().join("feed");
    let restored = tmp.path().join("restored");
    let api = app(&source).unwrap();
    let before = call(&api, "PUT", &external("kept", 42), 201).await;
    call(&api, "PUT", &external("gone", 5), 201).await;
    call(&api, "DELETE", &external("gone", 9), 200).await;
    drop(api);
    let _writer = replicated_app(&source, Some(feed.clone()), None).unwrap();
    restore_snapshot(&feed.join("current.rsnap"), &restored).unwrap();
    let api = app(&restored).unwrap();
    let after = call(&api, "GET", "/orders/_doc/kept", 200).await;
    assert!(after["_primary_term"].as_u64().is_some_and(|term| term > 0));
    assert_ne!(before["_primary_term"], after["_primary_term"]);
    let stale = format!(
        "/orders/_doc/kept?if_seq_no={}&if_primary_term={}",
        before["_seq_no"], before["_primary_term"]
    );
    call(&api, "PUT", &stale, 409).await;
    call(&api, "GET", "/orders/_doc/gone", 404).await;
    for version in [8, 9] {
        let failed = call(&api, "PUT", &external("gone", version), 409).await;
        assert_eq!(failed["error"]["type"], "version_conflict_engine_exception");
    }
    assert_eq!(after["_version"], 42);
    call(&api, "PUT", &external("kept", 42), 409).await;
    assert_eq!(call(&api, "GET", "/orders/_count", 200).await["count"], 1);
    drop(api);
    let api = app(&restored).unwrap();
    call(&api, "PUT", &external("gone", 9), 409).await;
    assert_eq!(
        call(&api, "PUT", &external("gone", 10), 201).await["_version"],
        10
    );
}

#[tokio::test]
async fn legacy_rs1_fixture_is_readable_as_follower_and_restored_writer() {
    // Frozen rs1 bytes including the original CRC32. Never construct this
    // fixture with the current exporter: it must outlive a format change.
    const LEGACY: &str = concat!(
        "[\"rs1-0123456789abcdefghij\"]\n",
        "[\"orders\",{\"n\":\"long\"},false]\n",
        "[null,\"old\",{\"n\":1}]\n",
        "2647104767\n"
    );
    let tmp = tempfile::tempdir().unwrap();
    let feed = tmp.path().join("feed");
    fs::create_dir(&feed).unwrap();
    let file = feed.join("current.rsnap");
    fs::write(&file, LEGACY).unwrap();
    let follower = replicated_app(&tmp.path().join("reader"), None, Some(feed)).unwrap();
    let restored = tmp.path().join("restored");
    restore_snapshot(&file, &restored).unwrap();
    let writer = app(&restored).unwrap();
    for api in [&follower, &writer] {
        let row = call(api, "GET", "/orders/_doc/old", 200).await;
        assert_eq!(row["_source"], json!({"n":1}));
        assert_eq!(row["_version"], 1);
    }
    assert_eq!(
        call(&writer, "PUT", "/orders/_doc/old", 200).await["_version"],
        2
    );
}
