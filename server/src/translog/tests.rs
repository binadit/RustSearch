use crate::{publication::tests::Fault, translog_app};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tower::ServiceExt;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    /// The batch is durable in the log and the index has not seen it.
    Logged,
    /// The index committed the batch and the log position is not saved.
    Committed,
}

static STOPS: Mutex<BTreeMap<PathBuf, Stage>> = Mutex::new(BTreeMap::new());

// Return from the write exactly where a lost process would have stopped.
pub(crate) fn interrupted(dir: &Path, stage: Stage) -> bool {
    let mut stops = STOPS.lock().unwrap();
    if stops.get(dir) == Some(&stage) {
        stops.remove(dir);
        return true;
    }
    false
}

fn stop(data: &Path, index: &str, stage: Stage) {
    let dir = data.join(format!("index-{index}")).join(super::DIR);
    assert!(STOPS.lock().unwrap().insert(dir, stage).is_none());
}

async fn send(api: &Router, method: &str, path: &str, body: &str, status: u16) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let code = res.status();
    let payload: Value = serde_json::from_slice(&to_bytes(res.into_body(), 1 << 20).await.unwrap())
        .unwrap_or(Value::Null);
    assert_eq!(code, status, "{method} {path}: {payload}");
    payload
}

fn files(data: &Path, index: &str) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(data.join(format!("index-{index}")).join(super::DIR))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

const FIRST: &str = "00000000000000000001.rsj";
const RECORD: &str = "00000000000000000002.rsj";

#[tokio::test]
async fn a_batch_lost_before_the_commit_is_applied_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let api = translog_app(dir.path()).unwrap();
    send(&api, "PUT", "/items/_doc/a", r#"{"n":1}"#, 201).await;
    let a = send(&api, "GET", "/items/_doc/a", "", 200).await;
    stop(dir.path(), "items", Stage::Logged);
    let bulk = concat!(
        "{\"index\":{\"_id\":\"a\"}}\n{\"n\":2}\n",
        "{\"create\":{\"_id\":\"b\"}}\n{\"n\":3,\"flag\":true}\n",
        "{\"index\":{\"_id\":\"bad\"}}\n{\"n\":\"text\"}\n",
        "{\"delete\":{\"_id\":\"missing\"}}\n"
    );
    send(&api, "POST", "/items/_bulk", bulk, 500).await;
    assert_eq!(send(&api, "GET", "/items/_doc/a", "", 200).await, a);
    // Creating the index adopted the log, so this is its first record.
    assert_eq!(files(dir.path(), "items"), [FIRST, "applied"]);
    // The process cannot tell whether a restart would apply the batch.
    let refused = send(&api, "PUT", "/items/_doc/c", r#"{"n":4}"#, 500).await;
    assert_eq!(refused["error"]["type"], "publication_uncertain");
    send(&api, "DELETE", "/items/_doc/a", "", 500).await;
    send(&api, "PUT", "/other/_doc/ok", r#"{"n":1}"#, 201).await;
    drop(api);
    let mut seen = None;
    for _ in 0..2 {
        let api = translog_app(dir.path()).unwrap();
        assert_eq!(files(dir.path(), "items"), ["applied"]);
        let now = send(&api, "GET", "/items/_doc/a", "", 200).await;
        assert_eq!(now["_source"], json!({"n":2}));
        assert_eq!(now["_version"], 2);
        let b = send(&api, "GET", "/items/_doc/b", "", 200).await;
        assert_eq!(b["_source"], json!({"n":3,"flag":true}));
        // A second reopen has nothing left to apply and keeps every token.
        assert_eq!(*seen.get_or_insert(now.clone()), now);
        send(&api, "GET", "/items/_doc/bad", "", 404).await;
        send(&api, "GET", "/items/_doc/c", "", 404).await;
        assert_eq!(
            send(&api, "GET", "/items/_count", "", 200).await["count"],
            2
        );
        let mapping = send(&api, "GET", "/items/_mapping", "", 200).await;
        assert_eq!(
            mapping["items"]["mappings"]["properties"]["flag"]["type"],
            "boolean"
        );
    }
    let api = translog_app(dir.path()).unwrap();
    send(&api, "PUT", "/items/_doc/c", r#"{"n":4}"#, 201).await;
}

#[tokio::test]
async fn a_committed_batch_keeps_its_tokens_when_only_the_position_was_lost() {
    for restart in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let api = translog_app(dir.path()).unwrap();
        let mapping = r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#;
        send(&api, "PUT", "/fixed", mapping, 200).await;
        send(&api, "PUT", "/fixed/_doc/a", r#"{"n":1}"#, 201).await;
        stop(dir.path(), "fixed", Stage::Committed);
        let bulk = concat!(
            "{\"index\":{\"_id\":\"a\"}}\n{\"n\":2}\n",
            "{\"index\":{\"_id\":\"b\"}}\n{\"n\":3}\n"
        );
        send(&api, "POST", "/fixed/_bulk", bulk, 500).await;
        assert_eq!(files(dir.path(), "fixed"), [RECORD, "applied"]);
        let a = send(&api, "GET", "/fixed/_doc/a", "", 200).await;
        assert_eq!(a["_source"], json!({"n":2}));
        let api = if restart {
            drop(api);
            translog_app(dir.path()).unwrap()
        } else {
            api
        };
        // Still running, the next write first confirms the visible batch.
        send(&api, "PUT", "/fixed/_doc/c", r#"{"n":4}"#, 201).await;
        assert_eq!(files(dir.path(), "fixed"), ["applied"]);
        assert_eq!(send(&api, "GET", "/fixed/_doc/a", "", 200).await, a);
        assert_eq!(
            send(&api, "GET", "/fixed/_count", "", 200).await["count"],
            3
        );
        drop(api);
        let api = translog_app(dir.path()).unwrap();
        assert_eq!(send(&api, "GET", "/fixed/_doc/a", "", 200).await, a);
    }
}

#[tokio::test]
async fn a_logged_batch_the_index_rejects_is_withdrawn_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let api = translog_app(dir.path()).unwrap();
    let mapping = r#"{"mappings":{"properties":{"code":{"type":"keyword"}}}}"#;
    send(&api, "PUT", "/fixed", mapping, 200).await;
    stop(dir.path(), "fixed", Stage::Logged);
    send(&api, "PUT", "/fixed/_doc/x", r#"{"code":7}"#, 500).await;
    assert_eq!(files(dir.path(), "fixed").len(), 2);
    drop(api);
    let api = translog_app(dir.path()).unwrap();
    assert_eq!(files(dir.path(), "fixed"), ["applied"]);
    send(&api, "GET", "/fixed/_doc/x", "", 404).await;
    send(&api, "PUT", "/fixed/_doc/x", r#"{"code":"7"}"#, 201).await;
}

#[tokio::test]
async fn an_unconfirmed_log_directory_fences_writes_until_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let api = translog_app(dir.path()).unwrap();
    send(&api, "PUT", "/items/_doc/a", r#"{"n":1}"#, 201).await;
    let fault = Fault::at(&dir.path().join("index-items").join(super::DIR));
    let failed = send(&api, "PUT", "/items/_doc/b", r#"{"n":2}"#, 500).await;
    assert_eq!(failed["error"]["type"], "publication_uncertain");
    drop(fault);
    send(&api, "PUT", "/items/_doc/c", r#"{"n":3}"#, 500).await;
    send(&api, "GET", "/items/_doc/b", "", 404).await;
    drop(api);
    // The record was visible, so the restart decides in favor of the batch.
    let api = translog_app(dir.path()).unwrap();
    assert_eq!(
        send(&api, "GET", "/items/_doc/b", "", 200).await["_source"],
        json!({"n":2})
    );
    send(&api, "GET", "/items/_doc/c", "", 404).await;
    assert_eq!(files(dir.path(), "items"), ["applied"]);
}

#[tokio::test]
async fn a_late_generation_confirmation_resolves_the_pending_batch() {
    let dir = tempfile::tempdir().unwrap();
    let api = translog_app(dir.path()).unwrap();
    send(&api, "PUT", "/items/_doc/a", r#"{"n":1}"#, 201).await;
    let root = dir.path().join("index-items");
    let fault = Fault::at(&root);
    let failed = send(&api, "PUT", "/items/_doc/b", r#"{"n":2,"flag":true}"#, 500).await;
    assert_eq!(failed["error"]["type"], "publication_uncertain");
    send(&api, "PUT", "/items/_doc/c", r#"{"n":3}"#, 500).await;
    assert_eq!(files(dir.path(), "items").len(), 2);
    drop(fault);
    send(&api, "PUT", "/items/_doc/c", r#"{"n":3}"#, 201).await;
    assert_eq!(files(dir.path(), "items"), ["applied"]);
    drop(api);
    let api = translog_app(dir.path()).unwrap();
    assert_eq!(
        send(&api, "GET", "/items/_count", "", 200).await["count"],
        3
    );
    assert_eq!(
        send(&api, "GET", "/items/_doc/b", "", 200).await["_source"]["flag"],
        true
    );
}
