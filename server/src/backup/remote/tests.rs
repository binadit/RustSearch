use super::*;
use std::fs;

#[path = "../../../tests/support/s3.rs"]
mod fake;
use fake::{Fault as Bad, Store};

struct Place {
    dir: tempfile::TempDir,
    store: Store,
}

impl Place {
    fn new() -> Self {
        let (dir, store) = (tempfile::tempdir().unwrap(), Store::start(None));
        store.file(dir.path(), "s3.json", None);
        Self { dir, store }
    }
    fn client(&self) -> Client {
        let loaded = Client::load(&self.dir.path().join("s3.json"), |_| None);
        loaded.ok().unwrap()
    }
    fn prepared() -> Self {
        let place = Self::new();
        Remote::create(place.client(), "daily").unwrap();
        place
    }
    fn open(&self, change: bool) -> Result<Remote> {
        Remote::open(self.client(), "daily", change)
    }
    fn source(&self, size: usize) -> std::path::PathBuf {
        let path = self.dir.path().join(format!("source-{size}"));
        let body: Vec<u8> = (0..size).map(|n| (n * 31 % 251) as u8).collect();
        fs::write(&path, body).unwrap();
        path
    }
    fn ahead(&self, seconds: u64) {
        self.store.state.lock().unwrap().ahead += seconds;
    }
}

fn age(remote: &Remote, by: Duration) {
    let mut held = remote.lease.as_ref().unwrap().held.lock().unwrap();
    // Only by the clock that also runs while a machine sleeps.
    held.at.1 -= by;
}

const NAME: &str = "0123456789abcdef0123456789abcdef.store";

#[test]
fn large_files_travel_in_parts_through_failures() {
    let place = Place::prepared();
    let remote = place.open(true).unwrap();
    let size = 2 * PART as usize + 5;
    let from = place.source(size);
    // Every step fails once or more, in each way a network can fail.
    for (method, part, skip, fault) in [
        ("POST", "uploads=", 0, Bad::Status(503, "SlowDown")),
        ("PUT", "partNumber=1&", 0, Bad::Before),
        ("PUT", "partNumber=2&", 0, Bad::After),
        ("PUT", "partNumber=3&", 0, Bad::Half),
        ("POST", "?uploadId=", 0, Bad::Late),
        ("POST", "?uploadId=", 0, Bad::After),
        ("GET", "/files/", 0, Bad::Half),
        ("GET", "/files/", 1, Bad::Before),
    ] {
        place.store.fail(method, part, skip, 1, fault);
    }
    let (blob, added) = remote.store(&from, NAME).unwrap();
    assert_eq!(added, Some(size as u64));
    assert_eq!(place.store.uploads(), 0);
    // The same content is not sent again.
    let sent = place.store.sent("PUT");
    assert_eq!(remote.store(&from, NAME).unwrap().1, None);
    assert_eq!(place.store.sent("PUT"), sent);
    let to = place.dir.path().join("copy");
    remote.fetch(&blob, &to).unwrap();
    assert!(fs::read(&from).unwrap() == fs::read(&to).unwrap());
    assert_eq!(place.store.heal(), 0);
}

#[test]
fn sizes_at_the_edges_come_back() {
    let place = Place::prepared();
    let remote = place.open(true).unwrap();
    let part = PART as usize;
    for size in [0, 1, part, part + 1, 2 * part] {
        let from = place.source(size);
        let (blob, _) = remote.store(&from, NAME).unwrap();
        let to = place.dir.path().join(format!("copy-{size}"));
        remote.fetch(&blob, &to).unwrap();
        assert!(fs::read(&from).unwrap() == fs::read(&to).unwrap(), "{size}");
    }
}

#[test]
fn a_failed_upload_leaves_no_object_and_can_be_repeated() {
    let place = Place::prepared();
    let from = place.source(PART as usize + 1);
    let remote = place.open(true).unwrap();
    // A refusal is final, and the upload is ended.
    let denied = Bad::Status(403, "AccessDenied");
    place.store.fail("PUT", "partNumber=2&", 0, 1, denied);
    let error = remote.store(&from, NAME).err().unwrap();
    assert_eq!(error.1, "repository_exception");
    assert!(error.2.contains("403 AccessDenied") && !error.2.contains(fake::SECRET));
    assert_eq!(place.store.uploads(), 0);
    // When the store is gone even that fails. A cleanup ends the upload.
    place.store.fail("PUT", "partNumber=2&", 0, 1, denied);
    place.store.fail("DELETE", "uploadId=", 0, 1, denied);
    assert!(remote.store(&from, NAME).is_err());
    assert_eq!(place.store.uploads(), 1);
    assert!(remote.list(FILES).unwrap().is_empty());
    assert_eq!(remote.sweep(&HashSet::new()).unwrap(), (1, 0));
    assert_eq!(place.store.uploads(), 0);
    assert!(remote.store(&from, NAME).unwrap().1.is_some());
}

#[test]
fn attempts_are_bounded() {
    let place = Place::prepared();
    let slow = Bad::Status(503, "SlowDown");
    place.store.fail("GET", store::MARKER, 0, 100, slow);
    let error = place.open(false).err().unwrap();
    assert!(
        error.2.contains("503 SlowDown, after 6 attempts"),
        "{}",
        error.2
    );
    assert_eq!(place.store.heal(), 94);
}

#[test]
fn one_server_at_a_time_changes_a_repository() {
    let place = Place::prepared();
    let first = place.open(true).unwrap();
    let kind = "concurrent_snapshot_execution_exception";
    assert_eq!(place.open(true).err().unwrap().1, kind);
    place.open(false).unwrap();
    // Not even after a while, when the holder is still at work.
    place.ahead(STALE.as_secs() - 5);
    assert_eq!(place.open(true).err().unwrap().1, kind);
    age(&first, RENEW);
    first.renew().unwrap();
    place.ahead(STALE.as_secs() - 5);
    assert_eq!(place.open(true).err().unwrap().1, kind);
    // One that stopped renewing loses the lock, and notices.
    place.ahead(10);
    let second = place.open(true).unwrap();
    age(&first, RENEW);
    let from = place.source(10);
    assert_eq!(first.store(&from, NAME).err().unwrap().1, kind);
    assert!(!Holder(&first).fresh());
    assert_eq!(first.delete("files/x").err().unwrap().1, kind);
    drop(first);
    // The late one did not release the lock of its successor.
    second.store(&from, NAME).unwrap();
    assert_eq!(place.open(true).err().unwrap().1, kind);
    drop(second);
    place.open(true).unwrap();
}

#[test]
fn a_lock_survives_lost_answers() {
    let place = Place::prepared();
    place.store.fail("PUT", LOCK, 0, 1, Bad::After);
    let remote = place.open(true).unwrap();
    place.store.fail("PUT", LOCK, 0, 1, Bad::After);
    age(&remote, RENEW);
    remote.renew().unwrap();
    age(&remote, RENEW);
    remote.renew().unwrap();
    assert_eq!(place.store.heal(), 0);
    drop(remote);
    // A release that stumbles still counts.
    let slow = Bad::Status(500, "InternalError");
    place.store.fail("PUT", LOCK, 1, 1, slow);
    drop(place.open(true).unwrap());
    assert_eq!(place.store.heal(), 0);
    place.open(true).unwrap();
}

#[test]
fn a_store_without_conditional_writes_is_refused() {
    for all in [true, false] {
        let place = Place::new();
        let mut state = place.store.state.lock().unwrap();
        state.ignores_conditions = all;
        state.forgives_missing = !all;
        drop(state);
        let error = Remote::create(place.client(), "daily").err().unwrap();
        assert!(error.2.contains("conditional"), "{}", error.2);
        let keys = place.store.keys();
        assert!(keys.iter().all(|key| key.ends_with(LOCK)), "{keys:?}");
    }
}

#[test]
fn a_change_that_may_come_late_keeps_the_lock() {
    let place = Place::prepared();
    let remote = place.open(true).unwrap();
    // Late parts and files do no harm, a late removal does.
    place.store.fail("PUT", "/files/", 0, 1, Bad::Before);
    remote.store(&place.source(10), NAME).unwrap();
    drop(remote);
    let remote = place.open(true).unwrap();
    place.store.fail("DELETE", "/files/", 0, 1, Bad::Before);
    assert_eq!(remote.sweep(&HashSet::new()).unwrap(), (1, 10));
    drop(remote);
    let kind = "concurrent_snapshot_execution_exception";
    assert_eq!(place.open(true).err().unwrap().1, kind);
    place.ahead(STALE.as_secs() + 1);
    place.open(true).unwrap();
}

#[test]
fn a_cleanup_counts_files_when_uploads_cannot_be_listed() {
    let place = Place::prepared();
    let remote = place.open(true).unwrap();
    remote.store(&place.source(10), NAME).unwrap();
    let denied = Bad::Status(403, "AccessDenied");
    place.store.fail("GET", "uploads=", 0, 1, denied);
    assert_eq!(remote.sweep(&HashSet::new()).unwrap(), (1, 10));
    // Nor when they can be listed but not ended.
    place.store.fail("PUT", "partNumber=", 0, 1, denied);
    place.store.fail("DELETE", "uploadId=", 0, 2, denied);
    assert!(
        remote
            .store(&place.source(PART as usize + 1), NAME)
            .is_err()
    );
    remote.store(&place.source(10), NAME).unwrap();
    assert_eq!(remote.sweep(&HashSet::new()).unwrap(), (1, 10));
    assert_eq!((place.store.heal(), place.store.uploads()), (0, 1));
}
