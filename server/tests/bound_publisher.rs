use rustsearch_server::{bound_publisher_app, replicated_app};
use std::{fs, path::Path};

#[tokio::test]
async fn bound_feed_survives_restart_and_refuses_other_catalogs() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("primary");
    let other = dir.path().join("other");
    let feed = dir.path().join("feed");
    let snapshot = feed.join("current.rsnap");
    let start = |path: &Path| bound_publisher_app(path, feed.clone());
    let app = start(&data).unwrap();
    assert!(start(&other).is_err());
    drop(app);
    let original = fs::read(&snapshot).unwrap();
    assert!(start(&other).is_err());
    assert!(replicated_app(&other, Some(feed.clone()), None).is_err());
    assert!(replicated_app(&data, Some(feed.clone()), None).is_err());
    assert_eq!(fs::read(&snapshot).unwrap(), original);
    drop(start(&data).unwrap());
    assert_ne!(fs::read(&snapshot).unwrap(), original);
}

#[tokio::test]
async fn bound_mode_never_claims_an_existing_legacy_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("primary");
    let feed = dir.path().join("feed");
    drop(replicated_app(&data, Some(feed.clone()), None).unwrap());
    let snapshot = feed.join("current.rsnap");
    let before = fs::read(&snapshot).unwrap();
    assert!(bound_publisher_app(&data, feed.clone()).is_err());
    assert_eq!(fs::read(snapshot).unwrap(), before);
    drop(replicated_app(&data, Some(feed), None).unwrap());
}

#[test]
fn missing_or_damaged_markers_do_not_replace_the_feed() {
    for name in ["data", "feed"] {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("primary");
        let feed = dir.path().join("feed");
        let start = || bound_publisher_app(&data, feed.clone());
        drop(start().unwrap());
        let snapshot = feed.join("current.rsnap");
        let before = fs::read(&snapshot).unwrap();
        let marker = if name == "data" {
            data.join(".publisher-id")
        } else {
            feed.join(".publisher-id")
        };
        fs::write(&marker, b"bad").unwrap();
        assert!(start().is_err());
        fs::remove_file(marker).unwrap();
        assert!(start().is_err());
        assert!(replicated_app(&data, Some(feed.clone()), None).is_err());
        assert_eq!(fs::read(snapshot).unwrap(), before);
    }
}

#[test]
fn strict_initialization_rejects_nonempty_directories() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("primary");
    let feed = dir.path().join("feed");
    fs::create_dir(&feed).unwrap();
    fs::write(feed.join("existing"), b"preserve").unwrap();
    assert!(bound_publisher_app(&data, feed.clone()).is_err());
    assert_eq!(fs::read(feed.join("existing")).unwrap(), b"preserve");
    assert!(!data.join(".publisher-id").exists());
    assert!(!feed.join("current.rsnap").exists());
}

#[test]
fn damaged_lock_and_different_publisher_ids_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let primary = dir.path().join("a");
    let other = dir.path().join("b");
    let feed = dir.path().join("feed");
    let alt = dir.path().join("alt");
    drop(bound_publisher_app(&primary, feed.clone()).unwrap());
    drop(bound_publisher_app(&other, alt).unwrap());
    let snapshot = feed.join("current.rsnap");
    let before = fs::read(&snapshot).unwrap();
    assert!(bound_publisher_app(&other, feed.clone()).is_err());
    fs::write(feed.join(".publisher.lock"), b"partial").unwrap();
    assert!(bound_publisher_app(&primary, feed.clone()).is_err());
    assert!(replicated_app(&primary, Some(feed.clone()), None).is_err());
    assert_eq!(fs::read(snapshot).unwrap(), before);
}
