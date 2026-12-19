use crate::app;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tower::ServiceExt;

static BLOCKED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

pub(super) fn blocked(path: &Path) -> bool {
    BLOCKED.lock().unwrap().contains(path)
}

// Block only this fixture's post-publication sync, including retries.
pub(crate) struct Fault(PathBuf);
impl Fault {
    pub(crate) fn at(path: &Path) -> Self {
        assert!(BLOCKED.lock().unwrap().insert(path.to_owned()));
        Self(path.to_owned())
    }
}
impl Drop for Fault {
    fn drop(&mut self) {
        BLOCKED.lock().unwrap().remove(&self.0);
    }
}

async fn send(api: &Router, method: &str, path: &str, body: &str, status: u16) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("x-rustsearch-single-target", "true")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = api.clone().oneshot(req).await.unwrap();
    let code = res.status();
    let payload: Value =
        serde_json::from_slice(&to_bytes(res.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(code, status, "{method} {path}: {payload}");
    if status == 500 {
        assert_eq!(payload["error"]["type"], "publication_uncertain");
        assert!(payload.get("acknowledged").is_none());
    }
    payload
}
async fn count(api: &Router, n: u64) {
    assert_eq!(send(api, "GET", "/items/_count", "", 200).await["count"], n);
}
async fn blocked_writes(api: &Router) {
    send(api, "PUT", "/items/_doc/b", r#"{"n":2}"#, 500).await;
    send(api, "DELETE", "/items/_doc/a", "", 500).await;
    let bulk = concat!(
        "{\"index\":{\"_index\":\"items\",\"_id\":\"b\"}}\n",
        "{\"n\":2}\n"
    );
    send(api, "POST", "/_bulk", bulk, 500).await;
    send(api, "DELETE", "/items", "", 500).await;
    assert_eq!(
        send(api, "GET", "/items/_doc/a", "", 200).await["_source"],
        json!({"n":1})
    );
}

#[tokio::test]
async fn first_write_requires_catalog_sync_before_success() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    let f = Fault::at(dir.path());
    send(&api, "PUT", "/items/_doc/a", r#"{"n":1}"#, 500).await;
    blocked_writes(&api).await;
    count(&api, 1).await;
    drop(f);
    send(&api, "PUT", "/items/_doc/b", r#"{"n":2}"#, 201).await;
    drop(api);
    for _ in 0..2 {
        let api = app(dir.path()).unwrap();
        count(&api, 2).await;
    }
}

#[tokio::test]
async fn current_switch_failure_preserves_old_generation_and_fences_only_this_index() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    send(&api, "PUT", "/items/_doc/a", r#"{"n":1}"#, 201).await;
    let root = dir.path().join("index-items");
    let old = root.join(fs::read_to_string(root.join("CURRENT")).unwrap());
    let f = Fault::at(&root);
    send(
        &api,
        "PUT",
        "/items/_doc/new",
        r#"{"n":3,"flag":true}"#,
        500,
    )
    .await;
    let new = root.join(fs::read_to_string(root.join("CURRENT")).unwrap());
    assert_ne!(old, new);
    assert!(old.is_dir());
    blocked_writes(&api).await;
    count(&api, 2).await;
    send(&api, "PUT", "/other/_doc/ok", r#"{"n":4}"#, 201).await;
    drop(f);
    send(&api, "PUT", "/items/_doc/b", r#"{"n":2}"#, 201).await;
    drop(api);
    for _ in 0..2 {
        let api = app(dir.path()).unwrap();
        count(&api, 3).await;
        assert_eq!(
            send(&api, "GET", "/items/_doc/new", "", 200).await["_source"]["flag"],
            true
        );
        assert!(old.is_dir());
    }
}

#[tokio::test]
async fn failed_delete_confirmation_keeps_quarantine_and_blocks_recreation() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    send(&api, "PUT", "/items/_doc/a", r#"{"n":1}"#, 201).await;
    let f = Fault::at(dir.path());
    send(&api, "DELETE", "/items", "", 500).await;
    assert!(!dir.path().join("index-items").exists());
    let retained = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".deleted-")
        })
        .unwrap();
    assert!(retained.is_dir());
    #[cfg(unix)]
    assert!(retained.join("CURRENT").is_file());
    send(&api, "GET", "/items/_count", "", 404).await;
    send(&api, "PUT", "/items/_doc/b", r#"{"n":2}"#, 500).await;
    drop(api);
    assert!(app(dir.path()).is_err(), "reopen must retry catalog sync");
    drop(f);
    let api = app(dir.path()).unwrap();
    send(&api, "GET", "/items/_count", "", 404).await;
    send(&api, "PUT", "/items/_doc/b", r#"{"n":2}"#, 201).await;
    drop(api);
    let api = app(dir.path()).unwrap();
    count(&api, 1).await;
    send(&api, "GET", "/items/_doc/a", "", 404).await;
    assert!(retained.is_dir());
    #[cfg(unix)]
    assert!(retained.join("CURRENT").is_file());
}

#[tokio::test]
async fn aliases_and_bulk_cannot_bypass_a_pending_switch() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    send(&api, "PUT", "/items/_doc/a", r#"{"n":1}"#, 201).await;
    send(
        &api,
        "PUT",
        "/items/_alias/live",
        r#"{"is_write_index":true}"#,
        200,
    )
    .await;
    let f = Fault::at(&dir.path().join("index-items"));
    let switching = concat!(
        "{\"index\":{\"_id\":\"new\"}}\n",
        "{\"n\":2,\"flag\":true}\n"
    );
    send(
        &api,
        "POST",
        "/live/_bulk?require_alias=true",
        switching,
        500,
    )
    .await;
    send(
        &api,
        "PUT",
        "/live/_doc/b?require_alias=true",
        r#"{"n":3}"#,
        500,
    )
    .await;
    send(
        &api,
        "POST",
        "/live/_bulk?require_alias=true",
        switching,
        500,
    )
    .await;
    send(&api, "POST", "/items/_update/a", r#"{"doc":{"n":10}}"#, 500).await;
    assert_eq!(
        send(&api, "GET", "/live/_doc/new", "", 200).await["_version"],
        1
    );
    count(&api, 2).await;
    drop(api);
    assert!(app(dir.path()).is_err(), "reopen must retry CURRENT sync");
    drop(f);
    let api = app(dir.path()).unwrap();
    send(
        &api,
        "PUT",
        "/live/_doc/b?require_alias=true",
        r#"{"n":3}"#,
        201,
    )
    .await;
    drop(api);
    count(&app(dir.path()).unwrap(), 3).await;
}

#[tokio::test]
async fn reindex_sync_failure_requires_confirmation_before_further_writes() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    send(&api, "PUT", "/source/_doc/a", r#"{"n":1}"#, 201).await;
    let f = Fault::at(dir.path());
    send(
        &api,
        "POST",
        "/_reindex",
        r#"{"source":{"index":"source"},"dest":{"index":"items"}}"#,
        500,
    )
    .await;
    count(&api, 1).await;
    blocked_writes(&api).await;
    send(
        &api,
        "PUT",
        "/items/_alias/live",
        r#"{"is_write_index":true}"#,
        500,
    )
    .await;
    drop(f);
    send(&api, "PUT", "/items/_doc/b", r#"{"n":2}"#, 201).await;
    drop(api);
    count(&app(dir.path()).unwrap(), 2).await;
}

type Signal = std::sync::mpsc::SyncSender<()>;
type Resume = std::sync::mpsc::Receiver<()>;
static PAUSE: Mutex<Option<(PathBuf, Signal, Resume)>> = Mutex::new(None);
// Pause a successful retry after the IO but before clearing the pending flag.
pub(super) fn after_sync(path: &Path) {
    let gate = PAUSE.lock().unwrap().take_if(|(p, _, _)| p == path);
    if let Some((_, entered, resume)) = gate {
        entered.send(()).unwrap();
        resume
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_retry_cannot_clear_a_newer_publication_failure() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = crate::load_catalog(dir.path(), None, None, None, false, None).unwrap();
    let api = crate::router(catalog.clone());
    let root = dir.path().join("index-items");
    for (path, id, source) in [
        (dir.path(), "/items/_doc/a", r#"{"n":1}"#),
        (root.as_path(), "/items/_doc/new", r#"{"n":2,"flag":true}"#),
    ] {
        let f = Fault::at(path);
        send(&api, "PUT", id, source, 500).await;
        drop(f);
        let (entered, check) = std::sync::mpsc::sync_channel(1);
        let (resume, wait) = std::sync::mpsc::sync_channel(1);
        *PAUSE.lock().unwrap() = Some((path.to_owned(), entered, wait));
        let client = api.clone();
        let writer = tokio::spawn(async move {
            send(
                &client,
                "POST",
                "/items/_update/a",
                r#"{"doc":{"n":5}}"#,
                200,
            )
            .await
        });
        check
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        // Confirm that publication would have to wait for this retry.
        assert!(matches!(
            catalog.indices.try_write(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
        if path == root {
            let entries = catalog.indices.read().unwrap();
            let entry = &entries["items"];
            assert!(matches!(
                entry.generation.try_write(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            assert!(matches!(
                entry.writes.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
        }
        let next = Fault::at(path);
        resume.send(()).unwrap();
        writer.await.unwrap();
        if path == root {
            send(
                &api,
                "PUT",
                "/items/_doc/late",
                r#"{"n":4,"added":true}"#,
                500,
            )
            .await;
        } else {
            send(&api, "PUT", "/another/_doc/late", r#"{"n":4}"#, 500).await;
        }
        send(&api, "PUT", "/items/_doc/blocked", r#"{"n":6}"#, 500).await;
        send(&api, "GET", "/items/_doc/blocked", "", 404).await;
        drop(next);
        // Clear this pending sync before injecting a different failure.
        send(&api, "POST", "/items/_update/a", r#"{"doc":{"n":7}}"#, 200).await;
    }
}

#[tokio::test]
async fn alias_rename_and_rollover_require_catalog_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    send(&api, "PUT", "/items/_doc/a", r#"{"n":1}"#, 201).await;
    let f = Fault::at(dir.path());
    send(
        &api,
        "PUT",
        "/items/_alias/live",
        r#"{"is_write_index":true}"#,
        500,
    )
    .await;
    send(
        &api,
        "PUT",
        "/live/_doc/b?require_alias=true",
        r#"{"n":2}"#,
        500,
    )
    .await;
    drop(f);
    send(
        &api,
        "PUT",
        "/live/_doc/b?require_alias=true",
        r#"{"n":2}"#,
        201,
    )
    .await;
    let f = Fault::at(dir.path());
    send(
        &api,
        "POST",
        "/live/_rollover/next",
        r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#,
        500,
    )
    .await;
    send(&api, "PUT", "/next/_doc/c", r#"{"n":3}"#, 500).await;
    drop(f);
    drop(api);
    for _ in 0..2 {
        let api = app(dir.path()).unwrap();
        assert_eq!(send(&api, "GET", "/live/_count", "", 200).await["count"], 2);
        assert_eq!(send(&api, "GET", "/next/_count", "", 200).await["count"], 0);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn flush_never_retries_or_resets_pending_publications() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    for (path, id, body) in [
        (dir.path().to_owned(), "a", r#"{"n":1}"#),
        (
            dir.path().join("index-items"),
            "b",
            r#"{"n":1,"flag":true}"#,
        ),
    ] {
        let fault = Fault::at(&path);
        send(&api, "PUT", &format!("/items/_doc/{id}"), body, 500).await;
        drop(fault);
        for route in ["/_flush", "/items/_flush"] {
            let error = send(&api, "POST", route, "", 500).await;
            assert!(error.get("_shards").is_none());
        }
        let fault = Fault::at(&path);
        send(&api, "PUT", "/items/_doc/wait", r#"{"n":2}"#, 500).await;
        drop(fault);
        send(
            &api,
            "PUT",
            &format!("/items/_doc/ok-{id}"),
            r#"{"n":2}"#,
            201,
        )
        .await;
        send(&api, "GET", "/_flush", "", 200).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn explicit_flush_fails_if_either_parent_sync_fails() {
    let dir = tempfile::tempdir().unwrap();
    let api = app(dir.path()).unwrap();
    send(&api, "PUT", "/items/_doc/a", r#"{"n":1}"#, 201).await;
    for target in [dir.path().join("index-items"), dir.path().to_owned()] {
        let fault = Fault::at(&target);
        let req = Request::post("/_flush").body(Body::empty()).unwrap();
        let reply = api.clone().oneshot(req).await.unwrap();
        assert_eq!(reply.status(), 500);
        let data: Value =
            serde_json::from_slice(&to_bytes(reply.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(data["error"]["type"], "flush_failed");
        assert!(data.get("_shards").is_none());
        drop(fault);
        assert_eq!(
            send(&api, "POST", "/items/_flush", "", 200).await["_shards"]["successful"],
            1
        );
    }
}

#[cfg(unix)]
#[test]
fn catalog_lock_follows_last_owner_even_with_a_duplicated_descriptor() {
    fn assert_locked(dir: &Path) {
        let Err(error) = app(dir) else {
            panic!("another server acquired a live catalog");
        };
        assert!(
            matches!(
                error.downcast_ref::<std::fs::TryLockError>(),
                Some(std::fs::TryLockError::WouldBlock)
            ),
            "{error:?}"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let catalog = crate::load_catalog(dir.path(), None, None, None, false, None).unwrap();
    // Model a duplicate in the fork-to-exec window without relying on timing.
    let duplicate = catalog._lock.file.try_clone().unwrap();
    // A copy in another process must never unlock the live opener.
    drop(crate::CatalogLock {
        file: duplicate.try_clone().unwrap(),
        owner: std::process::id().wrapping_add(1),
    });
    let api = crate::router(catalog.clone());
    assert_locked(dir.path());
    drop(catalog);
    assert_locked(dir.path());
    drop(api);
    let next = app(dir.path()).unwrap();
    drop(duplicate);
    assert_locked(dir.path());
    drop(next);
    drop(app(dir.path()).unwrap());
}

#[test]
fn follower_restart_reconfirms_visible_marker_before_serving() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("reader");
    fs::create_dir(&data).unwrap();
    let feed = dir.path().join("feed");
    let _primary =
        crate::replicated_app(&dir.path().join("primary"), Some(feed.clone()), None).unwrap();
    let follow = || crate::replicated_app(&data, None, Some(feed.clone()));

    let fault = Fault::at(&data);
    assert!(crate::replication::mark_follower(&data, crate::replication::FOLLOWER).is_err());
    assert!(data.join(".follower.json").is_file());
    assert!(app(&data).is_err());
    assert!(follow().is_err());
    drop(fault);
    assert!(follow().is_ok());
}

#[test]
fn bound_publisher_reconfirms_visible_feed_binding_before_export() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("primary");
    let feed = dir.path().join("feed");
    fs::create_dir(&feed).unwrap();
    let start = || crate::bound_publisher_app(&data, feed.clone());
    let fault = Fault::at(&feed.canonicalize().unwrap());
    assert!(start().is_err());
    assert!(feed.join(".publisher-id").is_file());
    assert!(!feed.join("current.rsnap").exists());
    assert!(start().is_err());
    assert!(!feed.join("current.rsnap").exists());
    drop(fault);
    drop(start().unwrap());
    let prior = fs::read(feed.join("current.rsnap")).unwrap();
    let _fault = Fault::at(&feed.canonicalize().unwrap());
    assert!(start().is_err());
    assert_eq!(fs::read(feed.join("current.rsnap")).unwrap(), prior);
}

#[test]
fn identified_reader_reconfirms_marker_before_serving() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("reader");
    fs::create_dir(&data).unwrap();
    let feed = dir.path().join("feed");
    let _primary =
        crate::identified_publisher_app(&dir.path().join("primary"), feed.clone()).unwrap();
    let id = fs::read_to_string(feed.join(".publisher-id")).unwrap();
    let reader = crate::replication::Follower {
        dir: feed.clone(),
        expected: Some(id.clone()),
    };
    let marker = crate::replication::check_role(&data, Some(&reader))
        .unwrap()
        .unwrap();
    let follow = || crate::identified_follower_app(&data, feed.clone(), id.clone());
    let fault = Fault::at(&data);
    assert!(crate::replication::mark_follower(&data, &marker).is_err());
    assert!(data.join(".follower.json").is_file());
    assert!(follow().is_err());
    drop(fault);
    assert!(crate::replicated_app(&data, None, Some(feed.clone())).is_err());
    assert!(follow().is_ok());
}

#[cfg(unix)]
#[test]
fn ballot_sync_failure_blocks_confirmation_and_reopen() {
    use crate::ballot::{Voter, majority};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().canonicalize().unwrap();
    let mut node = Voter::initialize(&path, [3; 16], 1).unwrap();
    assert!(node.vote(1, 1).unwrap());
    let fault = Fault::at(&path);
    assert!(node.vote(2, 3).is_err());
    assert!(node.vote(2, 3).is_err());
    assert!(majority([3; 16], 2, 3, &[&node]).is_err());
    drop(node);
    assert!(Voter::open(&path, [3; 16], 1).is_err());
    drop(fault);
    let mut node = Voter::open(&path, [3; 16], 1).unwrap();
    assert!(!node.vote(2, 1).unwrap());
    assert!(node.vote(2, 3).unwrap());
}

#[cfg(unix)]
#[test]
fn journal_uncertain_suffix_blocks_retries_until_reconciled() {
    use crate::journal::Journal;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().canonicalize().unwrap();
    let group = [9; 16];
    let mut log = Journal::initialize(&dir, group).unwrap();
    let first = log.append(log.tip().unwrap(), 1, b"a").unwrap();
    let fault = Fault::at(&dir);
    assert!(log.append(first, 2, b"b").is_err());
    assert!(log.tip().is_err());
    assert!(log.records().is_err());
    assert!(log.append(first, 2, b"b").is_err());
    drop(log);
    assert!(Journal::open(&dir, group, first).is_err());
    drop(fault);
    let mut log = Journal::open(&dir, group, first).unwrap();
    assert_eq!(log.records().unwrap().collect::<Vec<_>>(), [b"a", b"b"]);
    assert!(log.append(first, 2, b"b").is_err());
}

#[cfg(unix)]
#[test]
fn journal_uncertain_bootstrap_requires_directory_confirmation() {
    use crate::journal::{Checkpoint, Journal};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().canonicalize().unwrap();
    let group = [9; 16];
    let fault = Fault::at(&dir);
    assert!(Journal::initialize(&dir, group).is_err());
    let zero = Checkpoint::genesis(group);
    assert!(Journal::open(&dir, group, zero).is_err());
    drop(fault);
    let reopened = Journal::open(&dir, group, zero).unwrap();
    assert_eq!(reopened.tip().unwrap(), zero);
}
