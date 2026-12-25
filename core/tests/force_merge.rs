use rustsearch_core::{Error, FieldType, Index, Search};
use serde_json::json;
use std::{collections::BTreeSet, time::Duration};

const PATIENCE: Duration = Duration::from_secs(60);

#[test]
fn one_segment_remains_with_the_same_documents_and_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let schema = [("n".into(), FieldType::Long), ("t".into(), FieldType::Text)];
    let index = Index::create(dir.path(), schema.into()).unwrap();
    assert!(index.force_merge(PATIENCE, &|| false).unwrap());
    // Enough commits to have background merges running when it is called.
    for n in 0..24 {
        index
            .put(&n.to_string(), json!({"n":n,"t":"red bike"}))
            .unwrap();
    }
    let gone = (0..24).step_by(3).map(|n| (n.to_string(), None)).collect();
    index.bulk(gone).unwrap();
    index.put("1", json!({"n":100,"t":"blue bike"})).unwrap();
    let state = |index: &Index| {
        let rows: Vec<_> = (0..25)
            .map(|n| index.get_revision(&n.to_string()).unwrap())
            .collect();
        (rows, index.deleted_version("3").unwrap(), index.clock())
    };
    let (rows, deleted, clock) = state(&index);
    let old = index.pit_capture();
    assert!(matches!(
        index.force_merge(PATIENCE, &|| true),
        Err(Error::Cancelled)
    ));
    assert!(index.force_merge(PATIENCE, &|| false).unwrap());
    let segments = index.segment_stats(&|| false).unwrap();
    assert_eq!(
        segments
            .iter()
            .map(|s| (s.num_docs, s.deleted_docs))
            .collect::<Vec<_>>(),
        [(16, 0)]
    );
    let check = |index: &Index| {
        let now = state(index);
        assert_eq!((&now.0, now.1, now.2), (&rows, deleted, clock));
        let found = index
            .search(&Search {
                size: 100,
                ..Search::default()
            })
            .unwrap();
        let ids: BTreeSet<_> = found.hits.iter().map(|hit| hit.id.clone()).collect();
        assert_eq!((found.total, ids.len()), (16, 16));
    };
    check(&index);
    drop(old);
    // Nothing to do keeps the segment.
    assert!(index.force_merge(PATIENCE, &|| false).unwrap());
    assert_eq!(
        index.segment_stats(&|| false).unwrap()[0].id,
        segments[0].id
    );
    index.close().unwrap();
    let index = Index::open(dir.path()).unwrap();
    check(&index);
    index.put("new", json!({"n":1})).unwrap();
    assert_eq!(
        index
            .get_revision("new")
            .unwrap()
            .unwrap()
            .1
            .unwrap()
            .seq_no,
        clock.seq_no
    );
    // An index whose every row is deleted ends without segments.
    let mut all: Vec<_> = (0..24).map(|n| (n.to_string(), None)).collect();
    all.push(("new".into(), None));
    index.bulk(all).unwrap();
    assert!(index.force_merge(PATIENCE, &|| false).unwrap());
    assert_eq!(index.segment_stats(&|| false).unwrap().len(), 0);
    assert_eq!(index.num_docs(), 0);
}
