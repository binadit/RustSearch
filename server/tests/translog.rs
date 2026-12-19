#![cfg(unix)]
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use rustsearch_server::{app, translog_app};
use serde_json::{Value, json};
use std::{fs, path::Path};
use tower::ServiceExt;

async fn call(api: &Router, method: &str, path: &str, body: &str) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("x-rustsearch-single-target", "true")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let data = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
}

fn at_rest(root: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(root.join("translog"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn logged_writes_survive_restart_and_pin_the_mode() {
    let dir = tempfile::tempdir().unwrap();
    let api = translog_app(dir.path()).unwrap();
    // Dynamic mapping uses generations. An explicit mapping writes in place.
    let (status, first) = call(&api, "PUT", "/items/_doc/a", r#"{"n":1}"#).await;
    assert_eq!(status, 201);
    let mapping = r#"{"mappings":{"properties":{"code":{"type":"keyword"}}}}"#;
    assert_eq!(call(&api, "PUT", "/fixed", mapping).await.0, 200);
    for root in ["index-items", "index-fixed"] {
        assert_eq!(at_rest(&dir.path().join(root)), ["applied"]);
    }
    let state = dir.path().join("index-items/translog/applied");
    let genesis = fs::read(&state).unwrap();
    assert_eq!(genesis.len(), 60);
    // A new field rebuilds the generation behind the same log.
    let (status, grown) = call(&api, "PUT", "/items/_doc/b", r#"{"n":2,"flag":true}"#).await;
    assert_eq!(status, 201);
    assert_ne!(fs::read(&state).unwrap(), genesis);
    let bulk = concat!(
        "{\"index\":{\"_id\":\"a\"}}\n{\"n\":3}\n",
        "{\"index\":{\"_id\":\"bad\"}}\n{\"n\":\"text\"}\n",
        "{\"delete\":{\"_id\":\"b\"}}\n",
        "{\"create\":{\"_id\":\"c\"}}\n{\"n\":4}\n"
    );
    let (status, reply) = call(&api, "POST", "/items/_bulk", bulk).await;
    assert_eq!(status, 200);
    let codes: Vec<_> = reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_object().unwrap().values().next().unwrap()["status"].clone())
        .collect();
    assert_eq!(codes, [json!(200), json!(400), json!(200), json!(201)]);
    // A rejected request leaves no pending record behind.
    assert_eq!(
        call(&api, "PUT", "/fixed/_doc/x", r#"{"code":7}"#).await.0,
        400
    );
    assert_eq!(
        call(&api, "PUT", "/fixed/_doc/x", r#"{"code":"7"}"#)
            .await
            .0,
        201
    );
    assert_eq!(call(&api, "DELETE", "/fixed/_doc/x", "").await.0, 200);
    assert_eq!(call(&api, "DELETE", "/fixed/_doc/x", "").await.0, 404);
    let (_, a) = call(&api, "GET", "/items/_doc/a", "").await;
    assert_eq!(a["_version"], 2);
    assert_ne!(a["_seq_no"], first["_seq_no"]);
    assert!(grown["_seq_no"].is_u64());
    for root in ["index-items", "index-fixed"] {
        assert_eq!(at_rest(&dir.path().join(root)), ["applied"]);
    }
    drop(api);
    // An unlogged writer would leave the saved position behind the index.
    assert!(app(dir.path()).is_err());
    for _ in 0..2 {
        let api = translog_app(dir.path()).unwrap();
        assert_eq!(call(&api, "GET", "/items/_doc/a", "").await.1, a);
        assert_eq!(call(&api, "GET", "/items/_doc/b", "").await.0, 404);
        assert_eq!(call(&api, "GET", "/items/_count", "").await.1["count"], 2);
        assert_eq!(call(&api, "GET", "/fixed/_count", "").await.1["count"], 0);
    }
}

#[tokio::test]
async fn adopt_existing_indexes_and_follow_delete_reindex_and_rollover() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    assert_eq!(call(&api, "PUT", "/old/_doc/a", r#"{"n":1}"#).await.0, 201);
    drop(api);
    assert!(!dir.path().join("index-old/translog").exists());
    let api = translog_app(dir.path()).unwrap();
    assert_eq!(at_rest(&dir.path().join("index-old")), ["applied"]);
    assert_eq!(call(&api, "PUT", "/old/_doc/b", r#"{"n":2}"#).await.0, 201);
    let copy = r#"{"source":{"index":"old"},"dest":{"index":"copy"}}"#;
    assert_eq!(call(&api, "POST", "/_reindex", copy).await.0, 200);
    assert_eq!(at_rest(&dir.path().join("index-copy")), ["applied"]);
    assert_eq!(call(&api, "PUT", "/copy/_doc/c", r#"{"n":3}"#).await.0, 201);
    assert_eq!(call(&api, "DELETE", "/old", "").await.0, 200);
    assert!(!dir.path().join("index-old").exists());
    assert_eq!(call(&api, "PUT", "/old/_doc/z", r#"{"n":9}"#).await.0, 201);
    assert_eq!(at_rest(&dir.path().join("index-old")), ["applied"]);
    let mapping = r#"{"mappings":{"properties":{"tag":{"type":"keyword"}}}}"#;
    assert_eq!(call(&api, "PUT", "/blue", mapping).await.0, 200);
    let bind = r#"{"actions":[{"add":{"index":"blue","alias":"live","is_write_index":true}}]}"#;
    assert_eq!(call(&api, "POST", "/_aliases", bind).await.0, 200);
    let write = "/live/_doc/a?require_alias=true";
    assert_eq!(call(&api, "PUT", write, r#"{"tag":"one"}"#).await.0, 201);
    let (status, rolled) = call(&api, "POST", "/live/_rollover/green", mapping).await;
    assert_eq!((status, &rolled["rolled_over"]), (200, &json!(true)));
    assert_eq!(at_rest(&dir.path().join("index-green")), ["applied"]);
    assert_eq!(call(&api, "PUT", write, r#"{"tag":"two"}"#).await.0, 201);
    drop(api);
    let api = translog_app(dir.path()).unwrap();
    assert_eq!(call(&api, "GET", "/green/_count", "").await.1["count"], 1);
    assert_eq!(call(&api, "GET", "/blue/_count", "").await.1["count"], 1);
    assert_eq!(call(&api, "GET", "/copy/_count", "").await.1["count"], 3);
    assert_eq!(call(&api, "GET", "/old/_count", "").await.1["count"], 1);
}

#[tokio::test]
async fn refuse_a_position_that_does_not_match_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let api = translog_app(dir.path()).unwrap();
    assert_eq!(
        call(&api, "PUT", "/items/_doc/a", r#"{"n":1}"#).await.0,
        201
    );
    let state = dir.path().join("index-items/translog/applied");
    let stale = fs::read(&state).unwrap();
    assert_eq!(
        call(&api, "PUT", "/items/_doc/a", r#"{"n":2}"#).await.0,
        200
    );
    let current = fs::read(&state).unwrap();
    drop(api);
    fs::write(&state, &stale).unwrap();
    assert!(translog_app(dir.path()).is_err());
    for i in 0..current.len() {
        let mut damaged = current.clone();
        damaged[i] ^= 1;
        fs::write(&state, damaged).unwrap();
        assert!(translog_app(dir.path()).is_err(), "byte {i}");
    }
    fs::write(&state, &current).unwrap();
    fs::write(state.with_file_name("00000000000000000009.rsj"), b"gap").unwrap();
    assert!(translog_app(dir.path()).is_err());
    fs::remove_file(state.with_file_name("00000000000000000009.rsj")).unwrap();
    let api = translog_app(dir.path()).unwrap();
    assert_eq!(
        call(&api, "GET", "/items/_doc/a", "").await.1["_source"],
        json!({"n":2})
    );
}
