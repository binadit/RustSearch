use rustsearch_core::{Cursor, Error, FieldType, Index, Sort};
use serde_json::json;
use std::cell::Cell;

fn order() -> Sort {
    Sort {
        field: "n".into(),
        desc: false,
    }
}

#[test]
fn capture_and_page_cancellation_limits_and_deep_paging() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("n".into(), FieldType::Long)].into()).unwrap();
    let docs = |range: std::ops::Range<i64>| {
        range
            .map(|n| (n.to_string(), Some(json!({"n":n}))))
            .collect()
    };
    index.bulk(docs(0..10001)).unwrap();
    let polls = Cell::new(0);
    let stop = || {
        polls.set(polls.get() + 1);
        polls.get() >= 8
    };
    assert!(matches!(
        index.pit_capture().freeze(&stop),
        Err(Error::Cancelled)
    ));
    let capture = index.pit_capture();
    index.bulk(docs(10001..20001)).unwrap();
    let snap = capture.freeze(&|| false).unwrap();
    let cursor = Cursor {
        after: Some((9999, "9999".into())),
    };
    polls.set(0);
    assert!(matches!(
        snap.page(&order(), &cursor, 2, &stop),
        Err(Error::Cancelled)
    ));
    let result = snap.page(&order(), &cursor, 2, &|| false).unwrap();
    assert_eq!(result.total, 10001);
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.hits[0].id, "10000");
    assert!(matches!(
        index.pit_capture().freeze(&|| false),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn page_and_snapshot_storage_limits_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(
        dir.path(),
        [
            ("n".into(), FieldType::Long),
            ("body".into(), FieldType::Text),
        ]
        .into(),
    )
    .unwrap();
    let docs = |count| {
        (0..count)
            .map(|id| {
                (
                    id.to_string(),
                    Some(json!({"n":id,"body":" ".repeat(60000)})),
                )
            })
            .collect()
    };
    index.bulk(docs(18)).unwrap();
    let snap = index.pit_capture().freeze(&|| false).unwrap();
    assert!(matches!(
        snap.page(&order(), &Cursor::default(), 18, &|| false),
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        snap.page(&order(), &Cursor::default(), 2, &|| false)
            .unwrap()
            .hits
            .len(),
        2
    );
    index.bulk(docs(141)).unwrap();
    assert!(matches!(
        index.pit_capture().freeze(&|| false),
        Err(Error::Invalid(_))
    ));
}
