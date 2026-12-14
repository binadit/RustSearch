use rustsearch_core::{Error, FieldType, Index};
use serde_json::json;
use std::cell::Cell;

#[test]
fn stream_stats_cancel_and_reject_deleted_or_unusable_times() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("@timestamp".into(), FieldType::Date)].into()).unwrap();
    let row = json!({"@timestamp":"2026-01-02T03:04:05.123Z"});
    index
        .bulk(vec![
            ("a".into(), Some(row.clone())),
            ("b".into(), Some(row)),
        ])
        .unwrap();
    let polls = Cell::new(0);
    assert!(matches!(
        index.stream_stats(&|| {
            polls.set(polls.get() + 1);
            polls.get() >= 2
        }),
        Err(Error::Cancelled)
    ));
    index.delete("b").unwrap();
    assert!(matches!(
        index.stream_stats(&|| false),
        Err(Error::Invalid(_))
    ));
    let other = tempfile::tempdir().unwrap();
    let missing = Index::create(
        other.path(),
        [("@timestamp".into(), FieldType::Date)].into(),
    )
    .unwrap();
    missing
        .bulk(vec![
            ("a".into(), Some(json!({"@timestamp":"2020-01-01"}))),
            ("b".into(), Some(json!({}))),
        ])
        .unwrap();
    assert!(missing.stream_stats(&|| false).is_err());
}
