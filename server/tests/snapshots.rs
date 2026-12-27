use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use rustsearch_server::{BackupPlaces, app, backup_app};
use serde_json::{Value, json};
use std::{fs, path::Path};
use tower::ServiceExt;

async fn call(app: &Router, method: &str, path: &str, body: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 24).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn ok(app: &Router, method: &str, path: &str, body: &str) -> Value {
    let (status, value) = call(app, method, path, body).await;
    assert!(status.is_success(), "{method} {path}: {status} {value}");
    value
}

async fn refused(app: &Router, method: &str, path: &str, body: &str, status: u16, kind: &str) {
    let (got, value) = call(app, method, path, body).await;
    assert_eq!(
        (got.as_u16(), value["error"]["type"].as_str()),
        (status, Some(kind)),
        "{method} {path} {body}: {value}"
    );
}

const REPO: &str = r#"{"type":"fs","settings":{"location":"daily"}}"#;

fn below(root: &Path) -> BackupPlaces {
    BackupPlaces {
        root: Some(root.to_owned()),
        s3: None,
    }
}

struct Place(tempfile::TempDir);
impl Place {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("backups")).unwrap();
        Self(dir)
    }
    fn server(&self, data: &str) -> Router {
        backup_app(&self.0.path().join(data), &below(&self.root()), false).unwrap()
    }
    fn root(&self) -> std::path::PathBuf {
        self.0.path().join("backups")
    }
}

fn files(dir: &Path) -> usize {
    fs::read_dir(dir).unwrap().count()
}

#[tokio::test]
async fn a_snapshot_brings_back_documents_versions_and_settings() {
    let place = Place::new();
    let app = place.server("one");
    // One index with an explicit mapping, one that learned its fields.
    let mapping = r#"{"mappings":{"properties":{"name":{"type":"text"},"stock":{"type":"long"}}}}"#;
    ok(&app, "PUT", "/items", mapping).await;
    for (id, stock) in [("a", 1), ("b", 2), ("c", 3)] {
        let doc = json!({"name":format!("lamp {id}"),"stock":stock}).to_string();
        ok(&app, "PUT", &format!("/items/_doc/{id}"), &doc).await;
    }
    ok(
        &app,
        "PUT",
        "/items/_doc/a",
        r#"{"name":"lamp a","stock":9}"#,
    )
    .await;
    ok(&app, "DELETE", "/items/_doc/c", "").await;
    ok(&app, "PUT", "/learned/_doc/1", r#"{"city":"Delft"}"#).await;
    ok(
        &app,
        "PUT",
        "/learned/_doc/1",
        r#"{"city":"Delft","open":true}"#,
    )
    .await;
    ok(&app, "PUT", "/learned/_block/write", "").await;
    ok(&app, "PUT", "/_snapshot/daily", REPO).await;
    let before = ok(&app, "GET", "/items/_doc/a", "").await;

    let made = ok(
        &app,
        "PUT",
        "/_snapshot/daily/first?wait_for_completion=true",
        "",
    )
    .await;
    assert_eq!(made["snapshot"]["indices"], json!(["items", "learned"]));
    assert_eq!(made["snapshot"]["state"], "SUCCESS");
    assert_eq!(made["snapshot"]["shards"]["successful"], 2);
    let listed = ok(&app, "GET", "/_snapshot/daily/_all", "").await;
    assert_eq!(listed["snapshots"], json!([made["snapshot"]]));

    // Changes after the snapshot stay out of it.
    ok(
        &app,
        "PUT",
        "/items/_doc/a",
        r#"{"name":"later","stock":0}"#,
    )
    .await;
    ok(
        &app,
        "PUT",
        "/items/_doc/d",
        r#"{"name":"later","stock":0}"#,
    )
    .await;
    let body = r#"{"rename_pattern":"(.+)","rename_replacement":"old-$1"}"#;
    let reply = ok(
        &app,
        "POST",
        "/_snapshot/daily/first/_restore?wait_for_completion=true",
        body,
    )
    .await;
    assert_eq!(
        reply["snapshot"]["indices"],
        json!(["old-items", "old-learned"])
    );
    drop(app);

    // Another server reads the same repository. So does a restart.
    let other = place.server("two");
    ok(&other, "POST", "/_snapshot/copy", REPO).await;
    ok(&other, "POST", "/_snapshot/copy/first/_restore", "").await;
    drop(other);
    for (data, prefix) in [("one", "old-"), ("two", "")] {
        let app = place.server(data);
        let items = format!("/{prefix}items");
        let mut restored = ok(&app, "GET", &format!("{items}/_doc/a"), "").await;
        restored["_index"] = json!("items");
        assert_eq!(restored, before);
        let count = ok(&app, "GET", &format!("{items}/_count"), "").await;
        assert_eq!(count["count"], 2);
        let found = ok(
            &app,
            "POST",
            &format!("{items}/_search"),
            r#"{"query":{"range":{"stock":{"gte":9}}}}"#,
        )
        .await;
        assert_eq!(found["hits"]["hits"][0]["_id"], "a");
        // The numbering goes on where the snapshot stood.
        let next = ok(&app, "PUT", &format!("{items}/_doc/z"), r#"{"stock":5}"#).await;
        assert!(next["_seq_no"].as_u64() > before["_seq_no"].as_u64());
        // The write block and the learned mapping came along.
        let learned = format!("/{prefix}learned/_doc/2");
        let (status, _) = call(&app, "PUT", &learned, r#"{"city":"Leiden"}"#).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        ok(
            &app,
            "PUT",
            &format!("/{prefix}learned/_settings"),
            r#"{"index.blocks.write":false}"#,
        )
        .await;
        ok(&app, "PUT", &learned, r#"{"city":"Leiden","rooms":3}"#).await;
    }
}

#[tokio::test]
async fn a_second_snapshot_adds_only_what_is_new() {
    let place = Place::new();
    let app = place.server("data");
    ok(&app, "PUT", "/_snapshot/daily", REPO).await;
    for index in ["still", "busy"] {
        ok(&app, "PUT", &format!("/{index}/_doc/1"), r#"{"n":1}"#).await;
    }
    ok(&app, "PUT", "/_snapshot/daily/one", "").await;
    let blobs = place.root().join("daily").join("files");
    let first = files(&blobs);
    ok(&app, "PUT", "/_snapshot/daily/same", "").await;
    assert_eq!(files(&blobs), first);
    let status = ok(&app, "GET", "/_snapshot/daily/same/_status", "").await;
    let stats = &status["snapshots"][0]["stats"];
    assert_eq!(stats["incremental"]["file_count"], 0);
    assert!(stats["total"]["size_in_bytes"].as_u64() > Some(0));
    ok(&app, "PUT", "/busy/_doc/2", r#"{"n":2}"#).await;
    ok(&app, "PUT", "/_snapshot/daily/two", "").await;
    assert!(files(&blobs) > first);

    // A copy of a snapshot names the same files.
    let count = files(&blobs);
    let to = "/_snapshot/daily/two/_clone/part";
    refused(&app, "PUT", to, "{}", 400, "illegal_argument_exception").await;
    let kind = "index_not_found_exception";
    refused(&app, "PUT", to, r#"{"indices":"none"}"#, 404, kind).await;
    ok(&app, "PUT", to, r#"{"indices":"still"}"#).await;
    let kind = "invalid_snapshot_name_exception";
    refused(&app, "PUT", to, r#"{"indices":"still"}"#, 400, kind).await;
    let part = ok(&app, "GET", "/_snapshot/daily/part", "").await;
    assert_eq!(part["snapshots"][0]["indices"], json!(["still"]));
    assert_eq!(files(&blobs), count);
    ok(&app, "DELETE", "/_snapshot/daily/part", "").await;

    // Removing one keeps every file that another one needs.
    ok(&app, "DELETE", "/_snapshot/daily/one", "").await;
    ok(&app, "DELETE", "/_snapshot/daily/same", "").await;
    let body = r#"{"indices":"busy","rename_pattern":"busy","rename_replacement":"x"}"#;
    refused(
        &app,
        "POST",
        "/_snapshot/daily/two/_restore",
        body,
        400,
        "illegal_argument_exception",
    )
    .await;
    let body = r#"{"indices":"busy","rename_pattern":"(.+)","rename_replacement":"$1-back"}"#;
    ok(&app, "POST", "/_snapshot/daily/two/_restore", body).await;
    let count = ok(&app, "GET", "/busy-back/_count", "").await;
    assert_eq!(count["count"], 2);
    assert_eq!(call(&app, "GET", "/still-back", "").await.0, 404);
    ok(&app, "DELETE", "/_snapshot/daily/two", "").await;
    assert_eq!(files(&blobs), 0);

    // What an interrupted run left behind goes with a cleanup.
    fs::write(blobs.join(".tmpabc"), "half").unwrap();
    let swept = ok(&app, "POST", "/_snapshot/daily/_cleanup", "").await;
    assert_eq!(
        swept["results"],
        json!({"deleted_bytes":4,"deleted_blobs":1})
    );
}

#[tokio::test]
async fn a_damaged_repository_restores_nothing() {
    let place = Place::new();
    let app = place.server("data");
    ok(&app, "PUT", "/_snapshot/daily", REPO).await;
    ok(&app, "PUT", "/aa/_doc/1", r#"{"text":"first"}"#).await;
    ok(&app, "PUT", "/bb/_doc/1", r#"{"text":"second"}"#).await;
    ok(&app, "PUT", "/_snapshot/daily/one", "").await;
    ok(&app, "POST", "/_snapshot/daily/_verify", "").await;
    let root = place.root().join("daily");
    let manifest = fs::read_to_string(root.join("snapshots/one.json")).unwrap();
    let parsed: Value = serde_json::from_str(manifest.lines().next().unwrap()).unwrap();
    // Only a file of the second index changes, at the same length.
    let shared: Vec<&Value> = parsed["indices"]["aa"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| &file["sha256"])
        .collect();
    let target = parsed["indices"]["bb"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| {
            !shared.contains(&&file["sha256"]) && file["name"].as_str().unwrap().ends_with("store")
        })
        .unwrap();
    let path = root.join("files").join(target["sha256"].as_str().unwrap());
    let mut bytes = fs::read(&path).unwrap();
    bytes[3] ^= 1;
    fs::write(&path, &bytes).unwrap();
    let body = r#"{"rename_pattern":"(.+)","rename_replacement":"$1-back"}"#;
    refused(
        &app,
        "POST",
        "/_snapshot/daily/one/_restore",
        body,
        500,
        "repository_exception",
    )
    .await;
    // Not even the undamaged index, and nothing is left on the disk.
    assert_eq!(call(&app, "GET", "/aa-back", "").await.0, 404);
    for entry in fs::read_dir(place.0.path().join("data")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(
            !name.starts_with(".backup-") && !name.ends_with("-back"),
            "{name}"
        );
    }
    // A damaged description shows up in a check, and stops the cleanup.
    fs::write(
        root.join("snapshots/one.json"),
        manifest.replace("\"docs\":1", "\"docs\":2"),
    )
    .unwrap();
    for (method, path) in [
        ("POST", "/_snapshot/daily/_verify"),
        ("POST", "/_snapshot/daily/_cleanup"),
        ("GET", "/_snapshot/daily/one"),
    ] {
        refused(&app, method, path, "", 500, "repository_exception").await;
    }
}

#[tokio::test]
async fn requests_that_cannot_be_met_change_nothing() {
    let place = Place::new();
    let app = place.server("data");
    ok(&app, "PUT", "/items/_doc/1", r#"{"n":1}"#).await;
    ok(&app, "PUT", "/items/_alias/shown", "").await;
    refused(
        &app,
        "GET",
        "/_snapshot/daily",
        "",
        404,
        "repository_missing_exception",
    )
    .await;
    refused(
        &app,
        "PUT",
        "/_snapshot/daily/one",
        "",
        404,
        "repository_missing_exception",
    )
    .await;
    for location in ["../other", "/tmp", "a/b", "", ".hidden", "Upper"] {
        let body = json!({"type":"fs","settings":{"location":location}}).to_string();
        refused(
            &app,
            "PUT",
            "/_snapshot/daily",
            &body,
            400,
            "illegal_argument_exception",
        )
        .await;
    }
    for body in [
        r#"{"type":"s3","settings":{"location":"daily"}}"#,
        r#"{"type":"fs","settings":{"location":"daily","readonly":true}}"#,
        r#"{"type":"fs"}"#,
    ] {
        refused(
            &app,
            "PUT",
            "/_snapshot/daily",
            body,
            400,
            "illegal_argument_exception",
        )
        .await;
    }
    assert_eq!(files(&place.root()), 0);
    // A directory with other files is not taken over.
    fs::create_dir(place.root().join("photos")).unwrap();
    fs::write(place.root().join("photos/cat.jpg"), "x").unwrap();
    let body = r#"{"type":"fs","settings":{"location":"photos"}}"#;
    refused(
        &app,
        "PUT",
        "/_snapshot/photos",
        body,
        400,
        "repository_exception",
    )
    .await;
    assert_eq!(files(&place.root().join("photos")), 1);

    ok(&app, "PUT", "/_snapshot/daily", REPO).await;
    let found = ok(&app, "GET", "/_snapshot", "").await;
    assert_eq!(
        found,
        json!({"daily":{"type":"fs","settings":{"location":"daily"}}})
    );
    for body in [
        r#"{"indices":"shown"}"#,
        r#"{"indices":"it*"}"#,
        r#"{"indices":[]}"#,
        r#"{"indices":["items","items"]}"#,
        r#"{"include_global_state":true}"#,
        r#"{"partial":true}"#,
        r#"{"metadata":{}}"#,
    ] {
        refused(
            &app,
            "PUT",
            "/_snapshot/daily/one",
            body,
            400,
            "illegal_argument_exception",
        )
        .await;
    }
    refused(
        &app,
        "PUT",
        "/_snapshot/daily/one",
        r#"{"indices":"none"}"#,
        404,
        "index_not_found_exception",
    )
    .await;
    let missing = "snapshot_missing_exception";
    for (method, path) in [
        ("GET", "/_snapshot/daily/one"),
        ("GET", "/_snapshot/daily/one/_status"),
        ("DELETE", "/_snapshot/daily/one"),
        ("POST", "/_snapshot/daily/one/_restore"),
    ] {
        refused(&app, method, path, "", 404, missing).await;
    }
    let made = ok(&app, "PUT", "/_snapshot/daily/one", "").await;
    assert_eq!(made, json!({"accepted":true}));
    let taken = "invalid_snapshot_name_exception";
    refused(&app, "PUT", "/_snapshot/daily/one", "", 400, taken).await;
    refused(&app, "PUT", "/_snapshot/daily/One", "", 400, taken).await;

    // An open index, an alias and a closed index all keep their names.
    let restore = "/_snapshot/daily/one/_restore";
    let kind = "snapshot_restore_exception";
    refused(&app, "POST", restore, "", 400, kind).await;
    let body = r#"{"rename_pattern":"(.+)","rename_replacement":"shown"}"#;
    refused(&app, "POST", restore, body, 400, kind).await;
    let body = r#"{"rename_pattern":"(.+)","rename_replacement":"../$1"}"#;
    refused(&app, "POST", restore, body, 400, kind).await;
    ok(&app, "DELETE", "/items/_alias/shown", "").await;
    ok(&app, "POST", "/items/_close", "").await;
    refused(&app, "POST", restore, "", 400, kind).await;
    ok(&app, "POST", "/items/_open", "").await;
    refused(
        &app,
        "POST",
        restore,
        r#"{"indices":"none"}"#,
        404,
        "index_not_found_exception",
    )
    .await;

    // Forgetting a repository leaves its files alone.
    ok(&app, "DELETE", "/_snapshot/daily", "").await;
    refused(
        &app,
        "GET",
        "/_snapshot/daily/one",
        "",
        404,
        "repository_missing_exception",
    )
    .await;
    ok(&app, "PUT", "/_snapshot/again", REPO).await;
    ok(&app, "GET", "/_snapshot/again/one", "").await;
}

#[tokio::test]
async fn repositories_need_a_directory_from_the_operator() {
    let place = Place::new();
    let data = place.0.path().join("data");
    drop(place.server("data"));
    // Neither below the data nor above it.
    let inside = data.join("backups");
    fs::create_dir(&inside).unwrap();
    assert!(backup_app(&data, &below(&inside), false).is_err());
    assert!(backup_app(&data, &below(place.0.path()), false).is_err());
    assert!(backup_app(&data, &below(&place.0.path().join("none")), false).is_err());
    fs::remove_dir(&inside).unwrap();
    let app = app(&data).unwrap();
    refused(
        &app,
        "PUT",
        "/_snapshot/daily",
        REPO,
        400,
        "repository_exception",
    )
    .await;
    assert_eq!(ok(&app, "GET", "/_snapshot", "").await, json!({}));
}

#[cfg(unix)]
#[tokio::test]
async fn a_restored_index_gets_its_own_transaction_log() {
    let place = Place::new();
    let data = place.0.path().join("data");
    let start = || backup_app(&data, &below(&place.root()), true).unwrap();
    let app = start();
    ok(&app, "PUT", "/items/_doc/1", r#"{"n":1}"#).await;
    ok(&app, "PUT", "/_snapshot/daily", REPO).await;
    ok(&app, "PUT", "/_snapshot/daily/one", "").await;
    let body = r#"{"rename_pattern":"(.+)","rename_replacement":"$1-back"}"#;
    ok(&app, "POST", "/_snapshot/daily/one/_restore", body).await;
    ok(&app, "PUT", "/items-back/_doc/2", r#"{"n":2}"#).await;
    drop(app);
    let app = start();
    let count = ok(&app, "GET", "/items-back/_count", "").await;
    assert_eq!(count["count"], 2);
}
