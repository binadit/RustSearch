//! Exercise real on-disk Tantivy commits. Only this test index observes faults.
use super::{Error, FieldType, Index};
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
    initial.put("a", json!({"qty":10})).unwrap();
    let before = initial.last_revision().unwrap();
    drop(initial);
    let events = Arc::new(Mutex::new(Vec::new()));
    let trace = Trace {
        inner: MmapDirectory::open(dir.path()).unwrap(),
        events: events.clone(),
        caller: thread::current().id(),
        fault,
    };
    let index = Index::attach(tantivy::Index::open(trace).unwrap(), false).unwrap();
    let outcome = index.bulk_partial(vec![
        ("a".into(), Some(json!({"qty":11}))),
        ("bad".into(), Some(json!({"qty":"bad"}))),
    ]);
    let log = events.lock().unwrap().clone();
    if fault == Fault::None {
        assert_eq!(outcome.unwrap()[0], None);
        assert_eq!(log, ["rename", "sync", "reload"]);
    } else {
        assert!(
            matches!(outcome, Err(Error::PublicationUncertain)),
            "unexpected outcome: {outcome:?}, {log:?}"
        );
        assert_eq!(
            log,
            if fault == Fault::Publish {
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
    let reopened = Index::open(dir.path()).unwrap();
    let (value, revision, _) = reopened.get_revision("a").unwrap().unwrap();
    assert_eq!(value, json!({"qty":11}));
    assert_eq!(revision.unwrap().seq_no, before.seq_no + 1);
    assert_eq!(reopened.last_revision(), revision);
    assert_eq!(reopened.num_docs(), 1);
    let staging = tempfile::tempdir().unwrap();
    let rebuilt = reopened.rebuild(staging.path(), schema).unwrap();
    assert_eq!(rebuilt.last_revision(), revision);
    assert_eq!(rebuilt.get_revision("a").unwrap().unwrap().1, revision);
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
