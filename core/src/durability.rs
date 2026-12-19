//! Exercise real on-disk Tantivy commits. Only this test index observes faults.
use super::{Error, FieldType, Index, Revision};
use serde_json::json;
use std::{
    io,
    path::Path,
    sync::{Arc, Mutex},
    thread::{self, ThreadId},
};
use tantivy::directory::{
    Directory, DirectoryLock, FileHandle, Lock, MmapDirectory, WatchCallback, WatchHandle,
    WritePtr,
    error::{DeleteError, LockError, OpenReadError, OpenWriteError},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    #[cfg(unix)]
    Automatic,
    None,
    BeforePublish,
    Publish,
    Sync,
    Reload,
}
#[derive(Debug, Clone)]
struct Trace {
    inner: MmapDirectory,
    events: Arc<Mutex<Vec<&'static str>>>,
    caller: ThreadId,
    fault: Fault,
}
impl Directory for Trace {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        let file = self.inner.get_file_handle(path)?;
        #[cfg(unix)]
        if self.fault == Fault::Automatic {
            automatic::pause_output(path);
        }
        Ok(file)
    }
    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        self.inner.delete(path)
    }
    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        self.inner.exists(path)
    }
    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        self.inner.open_write(path)
    }
    fn acquire_lock(&self, lock: &Lock) -> Result<DirectoryLock, LockError> {
        self.inner.acquire_lock(lock)
    }
    fn watch(&self, cb: WatchCallback) -> tantivy::Result<WatchHandle> {
        self.inner.watch(cb)
    }
    fn atomic_write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        if path == Path::new("meta.json") && self.fault == Fault::BeforePublish {
            self.events.lock().unwrap().push("before-rename");
            return Err(io::Error::other("pre-rename fault"));
        }
        self.inner.atomic_write(path, data)?;
        if path == Path::new("meta.json") {
            self.events.lock().unwrap().push("rename");
            if self.fault == Fault::Publish {
                return Err(io::Error::other("post-rename fault"));
            }
        }
        Ok(())
    }
    fn sync_directory(&self) -> io::Result<()> {
        // A best-effort GC sync from an indexing thread is not a caller fence.
        if self.caller == thread::current().id() {
            let mut events = self.events.lock().unwrap();
            if events.contains(&"rename") || events.contains(&"armed") {
                events.push("sync");
                if self.fault == Fault::Sync {
                    return Err(io::Error::other("sync fault"));
                }
            }
        }
        self.inner.sync_directory()
    }
    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        if self.caller == thread::current().id() && path == Path::new("meta.json") {
            let mut events = self.events.lock().unwrap();
            if events.contains(&"rename") && !events.contains(&"reload") {
                events.push("reload");
                if self.fault == Fault::Reload {
                    return Err(OpenReadError::wrap_io_error(
                        io::Error::other("reload fault"),
                        path.into(),
                    ));
                }
            }
        }
        self.inner.atomic_read(path)
    }
}

fn probe(fault: Fault) {
    let dir = tempfile::tempdir().unwrap();
    let schema = std::collections::BTreeMap::from([("qty".to_owned(), FieldType::Long)]);
    let initial = Index::create(dir.path(), schema.clone()).unwrap();
    initial
        .write_versioned(
            vec![
                ("a".into(), Some(json!({"qty":10})), 7),
                ("b".into(), Some(json!({"qty":20})), 8),
                ("c".into(), None, 9),
            ],
            false,
        )
        .unwrap();
    let before = initial.last_revision().unwrap();
    initial.close().unwrap();
    let meta = dir.path().join("meta.json");
    let previous = std::fs::read(&meta).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let trace = Trace {
        inner: MmapDirectory::open(dir.path()).unwrap(),
        events: events.clone(),
        caller: thread::current().id(),
        fault,
    };
    let index = Index::attach(tantivy::Index::open(trace).unwrap(), false).unwrap();
    let outcome = index.write_versioned(
        vec![
            ("a".into(), Some(json!({"qty":11})), 10),
            ("bad".into(), Some(json!({"qty":"bad"})), 11),
            ("b".into(), None, 12),
            ("c".into(), Some(json!({"qty":30})), 13),
        ],
        true,
    );
    let log = events.lock().unwrap().clone();
    if fault == Fault::None {
        assert!(matches!(
            outcome.unwrap().as_slice(),
            [None, Some(_), None, None]
        ));
        assert_eq!(log, ["rename", "sync", "reload"]);
    } else {
        assert!(
            matches!(outcome, Err(Error::PublicationUncertain)),
            "unexpected outcome: {outcome:?}, {log:?}"
        );
        assert_eq!(
            log,
            if fault == Fault::BeforePublish {
                vec!["before-rename"]
            } else if fault == Fault::Publish {
                vec!["rename"]
            } else if fault == Fault::Sync {
                vec!["rename", "sync"]
            } else {
                vec!["rename", "sync", "reload"]
            }
        );
        index.refresh().unwrap();
        #[cfg(unix)]
        assert!(matches!(
            index.flush_committed(),
            Err(Error::WriterUnavailable)
        ));
        assert!(matches!(
            index.put("a", json!({"qty":12})),
            Err(Error::WriterUnavailable)
        ));
        assert!(matches!(
            index.visit_versioned(|_, _, _| Ok(())),
            Err(Error::WriterUnavailable)
        ));
        let staging = tempfile::tempdir().unwrap();
        assert!(matches!(
            index.rebuild(staging.path(), schema.clone()),
            Err(Error::WriterUnavailable)
        ));
    }
    drop(index);
    // Only the test adapter knows which side of publication this error came from.
    let published = fault != Fault::BeforePublish;
    assert_eq!(previous != std::fs::read(meta).unwrap(), published);
    let revision = |seq_no| {
        Some(Revision {
            seq_no,
            primary_term: before.primary_term,
        })
    };
    let last = if published { 5 } else { 2 };
    let verify = |index: &Index| {
        let row = |id| index.get_revision(id).unwrap();
        assert_eq!(row("bad"), None);
        if published {
            assert_eq!(row("a"), Some((json!({"qty":11}), revision(3), 10)));
            assert_eq!(row("b"), None);
            assert_eq!(row("c"), Some((json!({"qty":30}), revision(5), 13)));
            assert_eq!(index.deleted_version("b").unwrap(), Some(12));
            assert_eq!(index.deleted_version("c").unwrap(), None);
        } else {
            assert_eq!(row("a"), Some((json!({"qty":10}), revision(0), 7)));
            assert_eq!(row("b"), Some((json!({"qty":20}), revision(1), 8)));
            assert_eq!(row("c"), None);
            assert_eq!(index.deleted_version("b").unwrap(), None);
            assert_eq!(index.deleted_version("c").unwrap(), Some(9));
        }
    };
    let reopened = Index::open(dir.path()).unwrap();
    verify(&reopened);
    assert_eq!(reopened.last_revision(), revision(last));
    assert_eq!(reopened.num_docs(), 2);
    let staging = tempfile::tempdir().unwrap();
    let rebuilt = reopened.rebuild(staging.path(), schema).unwrap();
    verify(&rebuilt);
    assert_eq!(rebuilt.last_revision(), revision(last));
    // A fresh write must continue the recovered clock without replaying the batch.
    reopened.put("d", json!({"qty":40})).unwrap();
    reopened.close().unwrap();
    let again = Index::open(dir.path()).unwrap();
    verify(&again);
    assert_eq!(again.num_docs(), 3);
    assert_eq!(again.last_revision(), revision(last + 1));
    assert_eq!(
        again.get_revision("d").unwrap(),
        Some((json!({"qty":40}), revision(last + 1), 1))
    );
}
#[test]
fn sync_after_metadata_before_ack() {
    probe(Fault::None);
}
#[test]
fn failed_directory_sync_blocks_replay() {
    probe(Fault::Sync);
}
#[test]
fn failed_reload_blocks_replay() {
    probe(Fault::Reload);
}

#[test]
fn commit_error_before_rename_blocks_replay() {
    probe(Fault::BeforePublish);
}

#[test]
fn commit_error_after_rename_blocks_replay() {
    probe(Fault::Publish);
}

#[test]
fn failed_history_sync_disqualifies_staging_writer() {
    let dir = tempfile::tempdir().unwrap();
    let schema = std::collections::BTreeMap::from([("qty".to_owned(), FieldType::Long)]);
    let live = Index::create(dir.path().join("live"), schema.clone()).unwrap();
    live.delete("gone").unwrap();
    let history = live.visit_versioned(|_, _, _| Ok(())).unwrap();
    let path = dir.path().join("staging");
    drop(Index::create(&path, schema).unwrap());
    let trace = Trace {
        inner: MmapDirectory::open(&path).unwrap(),
        events: Arc::default(),
        caller: thread::current().id(),
        fault: Fault::Sync,
    };
    let staging = Index::attach(tantivy::Index::open(trace).unwrap(), true).unwrap();
    assert!(matches!(
        staging.restore_deletions(history),
        Err(Error::PublicationUncertain)
    ));
    assert!(matches!(
        staging.put("a", json!({"qty":10})),
        Err(Error::WriterUnavailable)
    ));
    assert_eq!(live.deleted_version("gone").unwrap(), Some(1));
    live.put("a", json!({"qty":10})).unwrap();
}

#[test]
#[cfg(unix)]
fn explicit_flush_syncs_without_publishing_a_new_commit() {
    for fault in [Fault::None, Fault::Sync] {
        let dir = tempfile::tempdir().unwrap();
        let initial = Index::create(
            dir.path(),
            std::collections::BTreeMap::from([("qty".to_owned(), FieldType::Long)]),
        )
        .unwrap();
        initial.put("a", json!({"qty":10})).unwrap();
        initial.delete("gone").unwrap();
        let rev = initial.last_revision();
        initial.close().unwrap();
        let meta = dir.path().join("meta.json");
        let before = std::fs::read(&meta).unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let trace = Trace {
            inner: MmapDirectory::open(dir.path()).unwrap(),
            events: events.clone(),
            caller: thread::current().id(),
            fault,
        };
        let index = Index::attach(tantivy::Index::open(trace).unwrap(), false).unwrap();
        // Arm the caller-side fault probe after the writer is open.
        events.lock().unwrap().push("armed");
        let result = index.flush_committed();
        assert_eq!(*events.lock().unwrap(), ["armed", "sync"]);
        if fault == Fault::None {
            result.unwrap();
        } else {
            assert!(matches!(result, Err(Error::Io(_))));
        }
        assert_eq!(std::fs::read(&meta).unwrap(), before);
        assert_eq!(index.last_revision(), rev);
        assert_eq!(index.deleted_version("gone").unwrap(), Some(1));
        index.close().unwrap();
        let recovered = Index::open(dir.path()).unwrap();
        assert_eq!(recovered.last_revision(), rev);
        assert_eq!(recovered.deleted_version("gone").unwrap(), Some(1));
    }
}

#[cfg(unix)]
mod automatic;

#[test]
fn chosen_term_survives_reopen_and_matches_between_copies() {
    let types = || [("n".to_owned(), FieldType::Long)].into_iter().collect();
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    for dir in &dirs {
        for term in [0, (1 << 52) + 1] {
            assert!(matches!(
                Index::create_with_term(dir.path(), types(), term),
                Err(Error::Invalid(_))
            ));
        }
        let start = Revision {
            seq_no: 0,
            primary_term: 77,
        };
        let index = Index::create_with_term(dir.path(), types(), 77).unwrap();
        assert_eq!(index.clock(), start);
        drop(index);
        // Without the committed clock an empty index draws a new term here.
        let index = Index::open(dir.path()).unwrap();
        assert_eq!(index.clock(), start);
        index
            .write_versioned(vec![("a".into(), Some(json!({"n": 1})), 1)], false)
            .unwrap();
        assert_eq!(
            index.last_revision(),
            Some(Revision {
                seq_no: 0,
                primary_term: 77
            })
        );
    }
}
