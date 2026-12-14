use rustsearch_core::{FieldType, Index};
use serde_json::json;

fn new(path: &std::path::Path) -> Index {
    Index::create(path, [("x".into(), FieldType::Long)].into()).unwrap()
}

#[test]
fn export_pins_documents_and_markers_without_blocking_a_concurrent_write() {
    let dir = tempfile::tempdir().unwrap();
    let src = new(&dir.path().join("src"));
    src.write_versioned(
        vec![
            ("gone".into(), None, 0),
            ("live".into(), Some(json!({"x":2})), i64::MAX as u64),
        ],
        false,
    )
    .unwrap();
    let original = src.last_revision().unwrap();
    let mut batch = Vec::new();
    let history = src
        .visit_versioned(|id, source, version| {
            src.put("gone", json!({"x":1}))?;
            batch.push((id, Some(source), version));
            Ok(())
        })
        .unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!(history["gone"]["version"], 0);
    assert_eq!(src.deleted_version("gone").unwrap(), None);
    let path = dir.path().join("dst");
    let dst = new(&path);
    dst.write_versioned(batch, false).unwrap();
    let before = dst.last_revision();
    dst.restore_deletions(history.clone()).unwrap();
    assert_eq!(before, dst.last_revision());
    assert!(dst.restore_deletions(json!({})).is_err());
    drop(dst);
    let dst = Index::open(&path).unwrap();
    assert_ne!(
        original.primary_term,
        dst.last_revision().unwrap().primary_term
    );
    assert_eq!(dst.deleted_version("gone").unwrap(), Some(0));
    assert_eq!(
        dst.get_revision("live").unwrap().unwrap().2,
        i64::MAX as u64
    );
    assert_eq!(dst.visit_versioned(|_, _, _| Ok(())).unwrap(), history);
}

#[test]
fn restore_checks_id_deadline_version_and_collision_before_commit() {
    let dir = tempfile::tempdir().unwrap();
    let src = new(&dir.path().join("src"));
    src.delete("a").unwrap();
    let marker = src.visit_versioned(|_, _, _| Ok(())).unwrap()["a"].clone();
    let deadline = marker["expires_ms"].as_u64().unwrap();
    let dst = new(&dir.path().join("dst"));
    assert!(
        dst.write_versioned(vec![("a".into(), Some(json!({"x":1})), u64::MAX)], false)
            .is_err()
    );
    dst.put("live", json!({"x":2})).unwrap();
    for invalid in [
        json!(null),
        json!({"":marker}),
        json!({"x".repeat(513):marker}),
        json!({"a":marker,"live":marker}),
        json!({"x":{"version":u64::MAX,"expires_ms":deadline}}),
        json!({"x":{"version":1,"expires_ms":u64::MAX}}),
        json!({"x":{"version":1,"expires_ms":0}}),
        json!({"x":{"version":1,"expires_ms":deadline,"extra":false}}),
    ] {
        assert!(dst.restore_deletions(invalid).is_err());
        assert_eq!(dst.deleted_version("a").unwrap(), None);
    }
    dst.restore_deletions(json!({"old":{"version":2,"expires_ms":1},"a":marker}))
        .unwrap();
    assert_eq!(dst.deleted_version("old").unwrap(), None);
    assert_eq!(dst.deleted_version("a").unwrap(), Some(1));
}

#[test]
fn restore_only_accepts_bounded_history_on_fresh_staging_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let index = new(dir.path());
    let oversized = (0..32_769)
        .map(|i| (i.to_string(), json!({"version":1,"expires_ms":1})))
        .collect::<serde_json::Value>();
    assert!(index.restore_deletions(oversized).is_err());
    let wide = (0..5000)
        .map(|i| (format!("{i:0512}"), json!({"version":1,"expires_ms":1})))
        .collect::<serde_json::Value>();
    assert!(index.restore_deletions(wide).is_err());
    drop(index);
    let index = Index::open(dir.path()).unwrap();
    assert!(index.restore_deletions(json!({})).is_err());
}
