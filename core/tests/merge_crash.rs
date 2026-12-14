//! An opt-in subprocess probe. Only the test writer has the merge barrier.
#![cfg(unix)]
use rustsearch_core::{FieldType, Index, Revision, Search};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Read, Write},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use tantivy::{
    Directory, IndexWriter,
    directory::{
        DirectoryLock, FileHandle, Lock, MmapDirectory, WatchCallback, WatchHandle, WritePtr,
        error::{DeleteError, LockError, OpenReadError, OpenWriteError},
    },
};

const WORKER: &str = "RUSTSEARCH_MERGE_TEST_WORKER";

#[derive(Clone, Debug)]
struct Barrier {
    disk: MmapDirectory,
    existing: Arc<BTreeSet<PathBuf>>,
}

impl Directory for Barrier {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        let file = self.disk.get_file_handle(path)?;
        // Tantivy 0.26.2 IndexMerger::write reads the newly serialized
        // field norms before writing postings. Old segment reads cannot trip
        // this barrier. The worker performs no indexing or concurrent writes.
        if path.extension().is_some_and(|s| s == "fieldnorm")
            && !self.existing.contains(path)
            && !Path::new("ready").exists()
        {
            let id = path.file_stem().unwrap().to_str().unwrap();
            fs::write("signal", id).unwrap();
            fs::rename("signal", "ready").unwrap();
            let mut answer = [0];
            io::stdin().read_exact(&mut answer).unwrap();
            assert_eq!(answer, *b"G");
        }
        Ok(file)
    }
    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        self.disk.delete(path)
    }
    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        self.disk.exists(path)
    }
    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        self.disk.open_write(path)
    }
    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        self.disk.atomic_read(path)
    }
    fn atomic_write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        self.disk.atomic_write(path, data)
    }
    fn sync_directory(&self) -> io::Result<()> {
        self.disk.sync_directory()
    }
    fn acquire_lock(&self, lock: &Lock) -> Result<DirectoryLock, LockError> {
        self.disk.acquire_lock(lock)
    }
    fn watch(&self, callback: WatchCallback) -> tantivy::Result<WatchHandle> {
        self.disk.watch(callback)
    }
}

fn worker() {
    // The parent owns the temporary working directory and the stdin pipe.
    assert_eq!(fs::read("launch").unwrap(), b"merge probe");

    let existing = fs::read_dir("index")
        .unwrap()
        .map(|e| PathBuf::from(e.unwrap().file_name()))
        .collect();
    let engine = tantivy::Index::open(Barrier {
        disk: MmapDirectory::open("index").unwrap(),
        existing: Arc::new(existing),
    })
    .unwrap();
    let ids = engine.searchable_segment_ids().unwrap();
    assert_eq!(ids.len(), 2);
    let mut writer: IndexWriter = engine.writer_with_num_threads(1, 16_000_000).unwrap();
    writer.merge(&ids).wait().unwrap().unwrap();
    writer.wait_merging_threads().unwrap();
}

// Do not leave a child blocked on a failed parent assertion.
struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn probe(root: &Path, kill: bool) {
    let meta = root.join("index/meta.json");
    let original = fs::read(&meta).unwrap();
    fs::write(root.join("launch"), b"merge probe").unwrap();
    let mut guard = Guard(
        Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", "recover_interrupted_merge"])
            .env(WORKER, root.canonicalize().unwrap())
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let child = &mut guard.0;
    let deadline = Instant::now() + Duration::from_secs(30);
    let ready = root.join("ready");
    while !ready.exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "child exited without observing a merge"
        );
        assert!(
            Instant::now() < deadline,
            "no merge barrier within 30 seconds"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let segment = fs::read_to_string(ready).unwrap();
    assert_eq!(segment.len(), 32);
    assert!(segment.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(
        fs::metadata(root.join(format!("index/{segment}.fieldnorm")))
            .unwrap()
            .len()
            > 0
    );
    assert_eq!(fs::read(&meta).unwrap(), original);
    let initial: Value = serde_json::from_slice(&original).unwrap();
    let inputs = initial["segments"].as_array().unwrap();
    assert_eq!(inputs.len(), 2);
    assert!(
        inputs
            .iter()
            .all(|s| s["segment_id"].as_str().unwrap().replace('-', "") != segment)
    );
    if kill {
        child.kill().unwrap();
    } else {
        child.stdin.take().unwrap().write_all(b"G").unwrap();
    }
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "merge child failed to exit");
        thread::sleep(Duration::from_millis(5));
    };
    let current = fs::read(meta).unwrap();
    if kill {
        assert_eq!(status.signal(), Some(9));
        assert_eq!(current, original);
    } else {
        assert!(status.success());
        let published: Value = serde_json::from_slice(&current).unwrap();
        let segments = published["segments"].as_array().unwrap();
        assert_eq!(segments.len(), 1);
        assert_eq!(
            segments[0]["segment_id"].as_str().unwrap().replace('-', ""),
            segment
        );
    }
}

fn source(n: usize) -> Value {
    json!({"label":format!("product {n}"),"n":n})
}

fn verify(index: &Index, term: u64, followup: bool) {
    assert_eq!(index.num_docs(), 9);
    assert_eq!(
        index
            .search(&Search {
                q: "product".into(),
                fields: vec!["label".into()],
                ..Default::default()
            })
            .unwrap()
            .total,
        9
    );
    for id in 0..10 {
        let row = index.get_revision(&id.to_string()).unwrap();
        if id == 1 {
            assert!(row.is_none());
            continue;
        }
        let (n, seq_no, version) = match id {
            0 if followup => (21, 12, 3),
            0 => (20, 8, 2),
            8 | 9 => (id, id as u64 + 2, 1),
            _ => (id, id as u64, 1),
        };
        assert_eq!(
            row,
            Some((
                source(n),
                Some(Revision {
                    primary_term: term,
                    seq_no
                }),
                version
            ))
        );
    }
}

#[test]
#[ignore = "uses a temporary child process and SIGKILL"]
fn recover_interrupted_merge() {
    if let Some(root) = env::var_os(WORKER) {
        let cwd = env::current_dir().unwrap();
        assert_eq!(cwd, PathBuf::from(root));
        assert!(cwd.starts_with(env::temp_dir().canonicalize().unwrap()));
        worker();
        return;
    }
    for kill in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("index");
        let index = Index::create(
            &path,
            [
                ("label".into(), FieldType::Text),
                ("n".into(), FieldType::Long),
            ]
            .into(),
        )
        .unwrap();
        index
            .bulk(
                (0..8)
                    .map(|id| (id.to_string(), Some(source(id))))
                    .collect(),
            )
            .unwrap();
        let term = index.last_revision().unwrap().primary_term;
        index
            .write_versioned(
                vec![
                    ("0".into(), Some(source(20)), 2),
                    ("1".into(), None, 2),
                    ("8".into(), Some(source(8)), 1),
                    ("9".into(), Some(source(9)), 1),
                ],
                false,
            )
            .unwrap();
        verify(&index, term, false);
        index.close().unwrap();
        probe(root.path(), kill);
        let reopened = Index::open(&path).unwrap();
        verify(&reopened, term, false);
        reopened
            .write_versioned(vec![("0".into(), Some(source(21)), 3)], false)
            .unwrap();
        verify(&reopened, term, true);
        reopened.close().unwrap();
        let final_read = Index::open(&path).unwrap();
        verify(&final_read, term, true);
        final_read.close().unwrap();
    }
}
