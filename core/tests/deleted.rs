use rustsearch_core::{Error, FieldType, Index};
use serde_json::json;

#[test]
fn markers_follow_index_clock_across_restart_and_mapping_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original");
    let rebuilt = dir.path().join("rebuilt");
    let index = Index::create(&original, [("x".into(), FieldType::Long)].into()).unwrap();
    index.put("a", json!({"x":1})).unwrap();
    let errors = index
        .write_versioned(
            vec![
                ("a".into(), None, 2),
                ("bad".into(), Some(json!({"x":"bad"})), 99),
                ("absent".into(), None, 0),
                ("live".into(), Some(json!({"x":2})), 0),
            ],
            true,
        )
        .unwrap();
    assert!(errors[1].is_some());
    let last = index.last_revision();
    drop(index);
    let index = Index::open(&original).unwrap();
    assert_eq!(index.deleted_version("a").unwrap(), Some(2));
    assert_eq!(index.deleted_version("absent").unwrap(), Some(0));
    assert_eq!(index.deleted_version("bad").unwrap(), None);
    assert_eq!(index.get_revision("live").unwrap().unwrap().2, 0);
    let mut schema = index.schema().clone();
    schema.insert("new".into(), FieldType::Text);
    drop(index.rebuild(&rebuilt, schema).unwrap());
    let index = Index::open(&rebuilt).unwrap();
    assert_eq!(index.last_revision(), last);
    assert_eq!(index.num_docs(), 1);
    assert_eq!(index.get_revision("a").unwrap(), None);
    assert_eq!(index.deleted_version("a").unwrap(), Some(2));
    assert_eq!(index.deleted_version("absent").unwrap(), Some(0));
    assert!(
        index
            .write_versioned(vec![("a".into(), Some(json!({"x":"bad"})), 3)], false)
            .is_err()
    );
    assert_eq!(index.deleted_version("a").unwrap(), Some(2));
    index
        .write_versioned(vec![("a".into(), Some(json!({"new":"hello"})), 3)], false)
        .unwrap();
    drop(index);
    let index = Index::open(&rebuilt).unwrap();
    assert_eq!(index.deleted_version("a").unwrap(), None);
    assert_eq!(index.get_revision("a").unwrap().unwrap().2, 3);
}

#[test]
fn marker_limit_rejects_batch_without_advancing_clock_or_losing_live_rows() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("x".into(), FieldType::Long)].into()).unwrap();
    index.put("live", json!({"x":1})).unwrap();
    index
        .write_versioned(vec![("keep".into(), None, 9)], false)
        .unwrap();
    let last = index.last_revision();
    let mut batch = vec![("live".into(), None, 2), ("keep".into(), None, 10)];
    batch.extend((0..10_000).map(|i| (format!("{i:0512}"), None, 1)));
    assert!(matches!(
        index.write_versioned(batch, false),
        Err(Error::DeleteCapacity)
    ));
    assert_eq!(index.last_revision(), last);
    assert_eq!(index.deleted_version("keep").unwrap(), Some(9));
    assert_eq!(index.deleted_version("live").unwrap(), None);
    assert_eq!(index.num_docs(), 1);
    index.delete("live").unwrap();
    assert_eq!(index.deleted_version("live").unwrap(), Some(2));
}
