use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;

fn backing(dir: &Dir, number: u64) -> Backing {
    let schema = BTreeMap::from([
        ("@timestamp".to_owned(), FieldType::Date),
        ("rank".to_owned(), FieldType::Long),
    ]);
    let index = Index::create(dir.join(number.to_string()), schema).unwrap();
    let mut entry = Entry::new(index, None);
    entry.stream = true;
    Backing {
        number,
        name: format!(".ds-events-{number:06}"),
        uuid: format!("{number:032x}"),
        entry,
    }
}

async fn call(api: &Router, method: &str, uri: &str, body: &str, expected: u16) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = api.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let value: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(status, expected, "{method} {uri}: {value}");
    value
}

#[tokio::test]
async fn global_reads_reject_reserved_stream_slots() {
    let dir = tempfile::tempdir().unwrap();
    let c = super::super::load_catalog(dir.path(), None, None, None, false, None).unwrap();
    c.streams
        .entries
        .write()
        .unwrap()
        .insert("events".into(), None);
    let api = super::super::router(c);
    let failed = call(&api, "GET", "/_count", "", 503).await;
    assert!(failed.get("count").is_none());
    for path in ["/_mapping", "/_mappings", "/_segments", "/events/_segments"] {
        let response = call(&api, "GET", path, "", 503).await;
        assert!(response.get("error").is_some());
    }
}

#[tokio::test]
async fn all_routes_pin_the_complete_stream() {
    let dir = tempfile::tempdir().unwrap();
    let c = super::super::load_catalog(dir.path(), None, None, None, false, None).unwrap();
    let first = backing(dir.path(), 1);
    let second = backing(dir.path(), 2);
    first
        .entry
        .read()
        .ok()
        .unwrap()
        .index
        .put("a", json!({"@timestamp":"2026-01-02T00:00:00Z","rank":7}))
        .unwrap();
    let a = first.name.clone();
    let b = second.name.clone();
    let stream = Stream {
        history: None,
        name: "events".into(),
        template: "template".into(),
        sealed: vec![first],
        active: second,
    };
    c.streams
        .entries
        .write()
        .unwrap()
        .insert("events".into(), Some(Arc::new(stream)));
    assert_eq!(c.capacity(30).ok().unwrap(), 32);
    let api = super::super::router(c);
    let meta = call(&api, "GET", "/_data_stream/events", "", 200).await;
    assert_eq!(meta["data_streams"][0]["generation"], 2);
    assert_eq!(meta["data_streams"][0]["indices"][0]["index_name"], a);
    assert_eq!(meta["data_streams"][0]["indices"][1]["index_name"], b);
    let page = r#"{"sort":[{"rank":"asc"},{"_id":"asc"},{"_index":"asc"}]}"#;
    let hits = call(&api, "POST", "/events/_search", page, 200).await;
    assert_eq!(hits["hits"]["total"]["value"], 1);
    assert_eq!(hits["hits"]["hits"][0]["_index"], a);
    let event = r#"{"@timestamp":"2026-01-01T00:00:00Z","rank":7}"#;
    assert_eq!(
        call(&api, "PUT", "/events/_create/a", event, 201).await["_index"],
        b
    );
    let hits = call(&api, "POST", "/events/_search", page, 200).await;
    assert_eq!(hits["hits"]["total"]["value"], 2);
    assert_eq!(hits["hits"]["hits"][0]["sort"], json!([7, "a", a]));
    assert_eq!(hits["hits"]["hits"][1]["sort"], json!([7, "a", b]));
    assert_eq!(
        call(
            &api,
            "POST",
            "/events/_count",
            r#"{"query":{"term":{"rank":7}}}"#,
            200
        )
        .await["count"],
        2
    );
    assert_eq!(
        call(&api, "GET", "/events/_mapping", "", 200)
            .await
            .as_object()
            .unwrap()
            .len(),
        2
    );
    for route in ["/events/_stats/docs", "/_stats/docs"] {
        let docs = call(&api, "GET", route, "", 200).await;
        assert_eq!(docs["_all"]["total"]["docs"]["count"], 2);
        assert_eq!(docs["indices"][&a]["total"]["docs"]["count"], 1);
        assert_eq!(docs["indices"][&b]["total"]["docs"]["count"], 1);
    }
    for route in ["/_data_stream/_stats", "/_data_stream/events/_stats"] {
        let stats = call(&api, "GET", route, "", 200).await;
        assert_eq!(stats["data_stream_count"], 1);
        assert_eq!(stats["backing_indices"], 2);
        assert_eq!(stats["_shards"]["total"], 2);
        assert_eq!(
            stats["data_streams"][0]["maximum_timestamp"],
            1767312000000i64
        );
        assert_eq!(
            stats["data_streams"][0]["store_size_bytes"],
            stats["total_store_size_bytes"]
        );
    }
    assert_eq!(
        call(&api, "GET", "/_cluster/health", "", 200).await["number_of_indices"],
        2
    );
    assert_eq!(
        call(&api, "GET", "/_nodes", "", 200).await["nodes"]["local"]["indices"]["docs"]["count"],
        2
    );
    assert_eq!(
        call(&api, "GET", "/_cat/indices", "", 200)
            .await
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for bad in [
        "{}",
        r#"{"query":{"term":{"rank":7}},"sort":[{"rank":"asc"}]}"#,
        r#"{"sort":[{"rank":"asc"}],"size":1001}"#,
    ] {
        call(&api, "POST", "/events/_search", bad, 400).await;
    }
    call(&api, "DELETE", "/_data_stream/events", "", 400).await;
    assert_eq!(
        call(&api, "GET", "/events/_count", "", 200).await["count"],
        2
    );
}

fn crash_fixture(parent: &Dir) -> PathBuf {
    let root = parent.join("index-.ds-events-000001");
    fs::create_dir(&root).unwrap();
    let m = Manifest {
        format: 1,
        name: "events".into(),
        template: "feed".into(),
        generation: 1,
        backing: ".ds-events-000001".into(),
        uuid: "a".repeat(32),
        schema: BTreeMap::from([("@timestamp".to_owned(), FieldType::Date)]),
        following: Vec::new(),
        retention: None,
    };
    let index = Index::create(root.join(DATA), m.schema.clone()).unwrap();
    index
        .put("original", json!({"@timestamp":"2026-03-19T13:45:00Z"}))
        .unwrap();
    index.close().unwrap();
    fs::write(root.join(FILE), serde_json::to_vec(&m).unwrap()).unwrap();
    root
}

fn interrupt(root: &Dir, at: usize, exit: bool) {
    let mut m = Manifest::read(root).ok().unwrap();
    let stage = tempfile::tempdir_in(root.parent().unwrap()).unwrap();
    Index::create(stage.path(), m.schema.clone())
        .unwrap()
        .close()
        .unwrap();
    let mut n = 0;
    let result = rollover::publish(root, &mut m, stage, |path| {
        n += 1;
        if n == at {
            if exit {
                std::process::exit(86);
            }
            return Err(std::io::Error::other("sync failed"));
        }
        sync_directory(path)
    });
    assert!(result.is_err());
    assert_eq!(n, at);
}

#[test]
fn rollover_publication_boundaries() {
    const PATH: &str = "RUSTSEARCH_TEST_CHILD_DIR";
    const BARRIER: &str = "RUSTSEARCH_TEST_CHILD_BARRIER";
    if let Some(path) = std::env::var_os(PATH) {
        interrupt(
            Dir::new(&path),
            std::env::var(BARRIER).unwrap().parse().unwrap(),
            true,
        );
        panic!("child failed to stop");
    }
    for at in 1..=4 {
        for exit in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let root = crash_fixture(dir.path());
            if exit {
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "streams::tests::rollover_publication_boundaries"])
                    .env(PATH, &root)
                    .env(BARRIER, at.to_string())
                    .status()
                    .unwrap();
                assert_eq!(status.code(), Some(86));
            } else {
                interrupt(&root, at, false);
            }
            // The first two barriers precede replacement of the manifest.
            let expected = if at <= 2 { 1 } else { 2 };
            for _ in 0..2 {
                let stream = Stream::open(&root, 16).ok().unwrap();
                assert_eq!(stream.len(), expected);
                assert!(!root.join(PENDING).exists());
                assert_eq!(
                    stream
                        .backings()
                        .map(|b| b.entry.read().ok().unwrap().index.num_docs())
                        .sum::<u64>(),
                    1
                );
                for b in stream.sealed.into_iter().chain([stream.active]) {
                    b.entry
                        .generation
                        .into_inner()
                        .ok()
                        .unwrap()
                        .index
                        .close()
                        .unwrap();
                }
            }
        }
    }
}

#[test]
fn reject_torn_intent_and_missing_generation() {
    let dir = tempfile::tempdir().unwrap();
    let root = crash_fixture(dir.path());
    fs::write(root.join(PENDING), b"{").unwrap();
    assert!(Stream::open(&root, 16).is_err());
    fs::remove_file(root.join(PENDING)).unwrap();
    interrupt(&root, 3, false);
    let m = Manifest::read(&root).ok().unwrap();
    assert_eq!(m.format, 2);
    assert!(Stream::open(&root, 1).is_err());
    fs::rename(root.join(data(2, m.current())), dir.path().join("detached")).unwrap();
    assert!(Stream::open(&root, 16).is_err());
}

fn retention_fixture(parent: &Dir) -> PathBuf {
    let root = crash_fixture(parent);
    let mut m: Value = serde_json::from_slice(&fs::read(root.join(FILE)).unwrap()).unwrap();
    let id = "b".repeat(32);
    m["following"] = json!([id]);
    m["format"] = json!(3);
    m["generation"] = json!(2);
    m["retention"] = json!({"stream_uuid":m["uuid"],"first":1,"sealed_at":[1]});
    let schema = BTreeMap::from([("@timestamp".to_owned(), FieldType::Date)]);
    Index::create(root.join(data(2, &id)), schema)
        .unwrap()
        .close()
        .unwrap();
    fs::write(root.join(FILE), m.to_string()).unwrap();
    root
}

fn interrupt_retention(root: &Dir, at: usize, exit: bool) {
    let mut m = Manifest::read(root).ok().unwrap();
    let mut step = 0;
    let result = retention::quarantine(root, &mut m, |dir| {
        step += 1;
        if step == at {
            if exit {
                std::process::exit(87);
            }
            return Err(std::io::Error::other("sync failed"));
        }
        sync_directory(dir)
    });
    assert!(result.is_err());
    assert_eq!(step, at);
}

#[test]
fn retention_publication_boundaries() {
    const BARRIER: &str = "RUSTSEARCH_TEST_CHILD_RETENTION_BARRIER";
    if let Some(at) = std::env::var_os(BARRIER) {
        interrupt_retention(
            &std::env::current_dir()
                .unwrap()
                .join("index-.ds-events-000001"),
            at.to_str().unwrap().parse().unwrap(),
            true,
        );
        panic!("child failed to stop");
    }
    for at in 1..=7 {
        for exit in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let root = retention_fixture(dir.path());
            if exit {
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "streams::tests::retention_publication_boundaries",
                    ])
                    .current_dir(dir.path())
                    .env(BARRIER, at.to_string())
                    .status()
                    .unwrap();
                assert_eq!(status.code(), Some(87));
            } else {
                interrupt_retention(&root, at, false);
            }
            let expected = if at <= 3 { 2 } else { 1 };
            for _ in 0..2 {
                let stream = Stream::open(&root, expected).ok().unwrap();
                assert_eq!(stream.len(), expected);
                assert_eq!(stream.active.number, 2);
                assert!(!root.join("retention.json").exists());
                for b in stream.sealed.into_iter().chain([stream.active]) {
                    b.entry
                        .generation
                        .into_inner()
                        .ok()
                        .unwrap()
                        .index
                        .close()
                        .unwrap();
                }
            }
            let original = if expected == 2 {
                root.join(DATA)
            } else {
                fs::read_dir(dir.path())
                    .unwrap()
                    .flatten()
                    .map(|d| d.path().join("payload"))
                    .find(|d| d.is_dir())
                    .unwrap()
            };
            let index = Index::open(original).unwrap();
            assert!(index.get("original").unwrap().is_some());
            index.close().unwrap();
        }
    }
}

#[test]
fn retention_refuses_unknown_receipts_and_unrelated_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = retention_fixture(dir.path());
    interrupt_retention(&root, 4, false);
    let journal = root.join("retention.json");
    let bytes = fs::read(&journal).unwrap();
    let mut receipt: Value = serde_json::from_slice(&bytes).unwrap();
    receipt["tx"] = json!("../other");
    fs::write(&journal, receipt.to_string()).unwrap();
    assert!(Stream::open(&root, 16).is_err());
    fs::write(&journal, bytes).unwrap();
    let dest = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .find(|f| f.path().join("receipt.json").is_file())
        .unwrap()
        .path();
    fs::create_dir(dest.join("payload")).unwrap();
    assert!(Stream::open(&root, 16).is_err());
    assert!(root.join(DATA).exists());
}

#[test]
fn large_generation_number_uses_one_catalog_slot() {
    let dir = tempfile::tempdir().unwrap();
    let root = retention_fixture(dir.path());
    interrupt_retention(&root, 7, false);
    let file = root.join(FILE);
    let mut m: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    m["retention"]["first"] = json!(99);
    m["generation"] = json!(99);
    fs::write(&file, m.to_string()).unwrap();
    let id = m["uuid"].as_str().unwrap();
    fs::rename(root.join(data(2, id)), root.join(data(99, id))).unwrap();
    let stream = Stream::open(&root, 1).ok().unwrap();
    assert_eq!(stream.active.number, 99);
    assert_eq!(stream.len(), 1);
    assert_eq!(
        Manifest::read(&root).ok().unwrap().next_number().ok(),
        Some(100)
    );
}
