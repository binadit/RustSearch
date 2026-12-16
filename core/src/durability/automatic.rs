//! Test-only process boundary for the default Tantivy merge policy.
use super::*;
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::process::ExitStatusExt,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const CHILD: &str = "RUSTSEARCH_TEST_AUTOMATIC_MERGE";

// Tantivy 0.26.2 opens a merge output's field norms before its postings.
// Exclude reads of input segments and ordinary indexing workers.
pub(super) fn pause_output(path: &Path) {
    if path.extension().is_none_or(|s| s != "fieldnorm")
        || !thread::current()
            .name()
            .is_some_and(|s| s.starts_with("merge_thread_"))
        || Path::new("paused").exists()
    {
        return;
    }
    let id = path.file_stem().unwrap().to_str().unwrap();
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read("index/meta.json").unwrap()).unwrap();
    if manifest["segments"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["segment_id"].as_str().unwrap().replace('-', "") == id)
    {
        return;
    }
    fs::write("pause.tmp", id).unwrap();
    fs::rename("pause.tmp", "paused").unwrap();
    let mut go = [0];
    io::stdin().read_exact(&mut go).unwrap();
    assert_eq!(go, *b"G");
}

fn worker() {
    assert_eq!(fs::read("launch").unwrap(), b"automatic");
    let trace = Trace {
        inner: MmapDirectory::open(Path::new("index")).unwrap(),
        events: Arc::default(),
        caller: thread::current().id(),
        fault: Fault::Automatic,
    };
    let index = Index::attach(tantivy::Index::open(trace).unwrap(), false).unwrap();
    for id in 0..8 {
        index.put(&id.to_string(), json!({"n":id})).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    while !Path::new("paused").exists() {
        assert!(Instant::now() < deadline, "no automatic merge observed");
        thread::sleep(Duration::from_millis(5));
    }
    index.put("8", json!({"n":8})).unwrap();
    assert_eq!(index.num_docs(), 9);
    fs::write(
        "ack.tmp",
        serde_json::to_vec(&index.last_revision().unwrap()).unwrap(),
    )
    .unwrap();
    fs::rename("ack.tmp", "ack").unwrap();
    index.close().unwrap();
}

struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "spawns private writers and interrupts an automatic merge with SIGKILL"]
fn concurrent_commit_during_automatic_merge() {
    if let Some(worker_dir) = env::var_os(CHILD) {
        assert_eq!(env::current_dir().unwrap(), Path::new(&worker_dir));
        return worker();
    }
    for kill in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("index");
        Index::create(&path, [("n".into(), FieldType::Long)].into())
            .unwrap()
            .close()
            .unwrap();
        fs::write(root.join("launch"), b"automatic").unwrap();
        let mut guard = Guard(
            Command::new(env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "durability::automatic::concurrent_commit_during_automatic_merge",
                ])
                .env(CHILD, &root)
                .current_dir(&root)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let child = &mut guard.0;
        let deadline = Instant::now() + Duration::from_secs(30);
        while !root.join("ack").exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "worker exited before acknowledgement"
            );
            assert!(Instant::now() < deadline, "no concurrent commit");
            thread::sleep(Duration::from_millis(5));
        }
        let ack: crate::Revision =
            serde_json::from_slice(&fs::read(root.join("ack")).unwrap()).unwrap();
        assert_eq!(ack.seq_no, 8);
        let id = fs::read_to_string(root.join("paused")).unwrap();
        assert!(
            path.join(format!("{id}.fieldnorm"))
                .metadata()
                .unwrap()
                .len()
                > 0
        );
        let meta = path.join("meta.json");
        let before = fs::read(&meta).unwrap();
        let segments = |data: &[u8]| {
            let manifest: serde_json::Value = serde_json::from_slice(data).unwrap();
            manifest["segments"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["segment_id"].as_str().unwrap().replace('-', ""))
                .collect::<Vec<_>>()
        };
        let inputs = segments(&before);
        assert_eq!(inputs.len(), 9);
        assert!(!inputs.contains(&id));
        if kill {
            child.kill().unwrap()
        } else {
            child.stdin.take().unwrap().write_all(b"G").unwrap()
        }
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "worker did not exit");
            thread::sleep(Duration::from_millis(5));
        };
        let after = fs::read(&meta).unwrap();
        if kill {
            assert_eq!(status.signal(), Some(9));
            assert_eq!(before, after);
        } else {
            assert!(status.success());
            let output = segments(&after);
            assert_eq!(output.len(), 2);
            assert!(output.contains(&id));
        }
        for n in [9u64, 10] {
            let index = Index::open(&path).unwrap();
            assert_eq!(index.num_docs(), n);
            for i in 0..n {
                let revision = crate::Revision {
                    seq_no: i,
                    primary_term: ack.primary_term,
                };
                assert_eq!(
                    index.get_revision(&i.to_string()).unwrap(),
                    Some((json!({"n":i}), Some(revision), 1))
                );
            }
            if n == 9 {
                index.put("9", json!({"n":9})).unwrap();
            }
            index.close().unwrap();
        }
    }
}
