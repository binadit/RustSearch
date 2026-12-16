use rustsearch_server::{app, replicated_app};
use std::fs;

#[test]
fn failed_initial_sync_does_not_assign_a_role() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let feed = tmp.path().join("feed");
    fs::create_dir(&feed).unwrap();
    assert!(replicated_app(&data, None, Some(feed)).is_err());
    assert!(app(&data).is_ok());
}

#[test]
fn malformed_role_never_allows_a_writer_or_reader() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let feed = tmp.path().join("feed");
    let _primary = replicated_app(&tmp.path().join("primary"), Some(feed.clone()), None).unwrap();
    fs::create_dir(&data).unwrap();
    let marker = data.join(".follower.json");
    fs::write(&marker, b"{}").unwrap();
    assert!(app(&data).is_err());
    assert!(replicated_app(&data, None, Some(feed.clone())).is_err());
    #[cfg(unix)]
    {
        fs::remove_file(&marker).unwrap();
        std::os::unix::fs::symlink("missing", &marker).unwrap();
        assert!(app(&data).is_err());
        assert!(replicated_app(&data, None, Some(feed)).is_err());
    }
}
