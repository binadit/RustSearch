use rustsearch_core::{FieldType, Index};
use rustsearch_server::app;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::SystemTime,
};

// Byte-for-byte inventory includes directories, symlink targets, per-index
// metadata, both classes of lock files and any accidentally created files.
#[derive(Debug, PartialEq)]
struct Item {
    modified: SystemTime,
    readonly: bool,
    #[cfg(unix)]
    inode: u64,
    bytes: Option<Vec<u8>>,
    target: Option<PathBuf>,
}
fn inventory(root: &Path) -> BTreeMap<PathBuf, Item> {
    fn walk(path: &Path, out: &mut BTreeMap<PathBuf, Item>) {
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("{error}"),
        };
        out.insert(
            path.to_owned(),
            Item {
                modified: meta.modified().unwrap(),
                readonly: meta.permissions().readonly(),
                #[cfg(unix)]
                inode: std::os::unix::fs::MetadataExt::ino(&meta),
                bytes: meta.is_file().then(|| fs::read(path).unwrap()),
                target: meta.is_symlink().then(|| fs::read_link(path).unwrap()),
            },
        );
        if meta.is_dir() {
            for item in fs::read_dir(path).unwrap() {
                walk(&item.unwrap().path(), out);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, &mut out);
    out
}

fn verify(root: &Path, name: &str, ok: bool) -> Value {
    let before = inventory(root);
    let response = Command::new(env!("CARGO_BIN_EXE_rustsearch"))
        .arg("--data")
        .arg(root)
        .args(["--verify-index", name])
        .output()
        .unwrap();
    assert_eq!(before, inventory(root));
    assert_eq!(
        response.status.code(),
        Some(if ok { 0 } else { 1 }),
        "{}",
        String::from_utf8_lossy(&response.stderr)
    );
    if ok {
        assert!(response.stderr.is_empty());
        serde_json::from_slice(&response.stdout).unwrap()
    } else {
        assert!(response.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&response.stderr).contains("private"));
        Value::Null
    }
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    drop(app(dir.path()).unwrap());
    dir
}

#[test]
fn verify_empty_without_creating_locks() {
    let dir = fixture();
    let root = dir.path();
    drop(
        Index::create(
            root.join("index-private"),
            [("label".into(), FieldType::Text)].into(),
        )
        .unwrap(),
    );
    assert_eq!(
        verify(root, "private", true),
        json!({"segments":0,"files":0,"bytes":0})
    );
}

fn populated(path: &Path) {
    let idx = Index::create(path, [("label".into(), FieldType::Text)].into()).unwrap();
    idx.bulk(vec![
        ("a".into(), Some(json!({"label":"private title"}))),
        ("b".into(), Some(json!({"label":"removed text"}))),
    ])
    .unwrap();
    idx.delete("b").unwrap();
}

fn component(path: &Path, suffix: &str) -> PathBuf {
    fs::read_dir(path)
        .unwrap()
        .map(|file| file.unwrap().path())
        .find(|f| f.extension().is_some_and(|ext| ext == suffix))
        .unwrap()
}

#[test]
fn active_segment_checksums_include_delete_masks_and_detect_damage() {
    let dir = fixture();
    let root = dir.path();
    let index = root.join("index-private");
    populated(&index);
    let valid = verify(root, "private", true);
    assert_eq!(valid["segments"], 1);
    assert_eq!(valid["files"], 7);
    let mut total = 0;
    for ext in ["store", "idx", "del", "pos", "fieldnorm", "fast", "term"] {
        let file = component(&index, ext);
        let mut contents = fs::read(&file).unwrap();
        total += contents.len();
        contents[0] ^= 1;
        fs::write(&file, &contents).unwrap();
        verify(root, "private", false);
        contents[0] ^= 1;
        fs::write(&file, contents).unwrap();
    }
    assert_eq!(valid["bytes"], total);
    let store = component(&index, "store");
    let bytes = fs::read(&store).unwrap();
    for len in [0, 4, 7, bytes.len() - 1] {
        fs::write(&store, &bytes[..len]).unwrap();
        verify(root, "private", false);
    }
    fs::remove_file(&store).unwrap();
    verify(root, "private", false);
    #[cfg(unix)]
    {
        let regular = root.join("copy");
        fs::write(&regular, &bytes).unwrap();
        std::os::unix::fs::symlink(&regular, &store).unwrap();
        verify(root, "private", false);
        fs::remove_file(&store).unwrap();
    }
    fs::write(&store, &bytes).unwrap();
    assert_eq!(verify(root, "private", true), valid);
}

#[test]
fn refuse_untracked_segments_and_unreadable_metadata() {
    let dir = fixture();
    let root = dir.path();
    let index = root.join("index-private");
    populated(&index);
    for filename in ["meta.json", ".managed.json"] {
        let file = index.join(filename);
        let contents = fs::read(&file).unwrap();
        fs::remove_file(&file).unwrap();
        verify(root, "private", false);
        fs::write(&file, b"{private").unwrap();
        verify(root, "private", false);
        if filename == ".managed.json" {
            let mut rows: Vec<String> = serde_json::from_slice(&contents).unwrap();
            rows.retain(|name| !name.ends_with(".idx"));
            fs::write(&file, serde_json::to_vec(&rows).unwrap()).unwrap();
            verify(root, "private", false);
        }
        fs::write(&file, contents).unwrap();
    }
    verify(root, "private", true);
}

#[test]
fn dynamic_index_checks_only_published_generation() {
    let dir = fixture();
    let root = dir.path();
    let index = root.join("index-private");
    let active = index.join("generation-live");
    populated(&active);
    let inactive = index.join("generation-stale");
    fs::create_dir(&inactive).unwrap();
    fs::write(inactive.join("meta.json"), b"private malformed file").unwrap();
    let current = index.join("CURRENT");
    for invalid in [
        "generation-stale",
        "../private",
        "generation-missing",
        "generation-",
    ] {
        fs::write(&current, invalid).unwrap();
        verify(root, "private", false);
    }
    fs::write(&current, "generation-live").unwrap();
    assert_eq!(verify(root, "private", true)["files"], 7);
    fs::remove_file(current).unwrap();
    verify(root, "private", false);
}

#[test]
fn refuses_missing_or_live_catalog_and_conflicting_modes() {
    let dir = fixture();
    let root = dir.path();
    let index = root.join("index-private");
    populated(&index);
    verify(&root.join("missing"), "private", false);
    for name in ["missing", "../private", ".ds-logs-000001"] {
        verify(root, name, false);
    }
    let lock = fs::File::open(root.join(".rustsearch.lock")).unwrap();
    lock.try_lock().unwrap();
    verify(root, "private", false);
    drop(lock);
    for flags in [
        &["--bind", "127.0.0.1:0"][..],
        &["--publish", "private"],
        &["--follow", "private"],
        &["--restore", "private"],
        &["--auth-file", "private"],
        &["--failover"],
    ] {
        let before = inventory(root);
        let result = Command::new(env!("CARGO_BIN_EXE_rustsearch"))
            .arg("--data")
            .arg(root)
            .args(["--verify-index", "private"])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert_eq!(before, inventory(root));
    }
    fs::remove_file(root.join(".rustsearch.lock")).unwrap();
    verify(root, "private", false);
}

#[test]
fn stopped_without_tantivy_locks_and_held_by_server() {
    let dir = fixture();
    let root = dir.path();
    let index = root.join("index-private");
    let idx = Index::create(&index, [("label".into(), FieldType::Text)].into()).unwrap();
    idx.put("a", json!({"label":"private title"})).unwrap();
    drop(idx);
    let server = app(root).unwrap();
    verify(root, "private", false);
    drop(server);
    for filename in [".tantivy-meta.lock", ".tantivy-writer.lock"] {
        let file = index.join(filename);
        if file.exists() {
            fs::remove_file(file).unwrap();
        }
    }
    assert_eq!(verify(root, "private", true)["files"], 6);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing", index.join("CURRENT")).unwrap();
        verify(root, "private", false);
    }
}
