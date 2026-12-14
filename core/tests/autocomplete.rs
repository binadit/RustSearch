use rustsearch_core::{Boolean, Clause, Error, FieldType, Index, Search};
use serde_json::json;
use std::cell::Cell;

fn query(prefix: &str) -> Search {
    Search {
        boolean: Some(Boolean {
            must: vec![Clause::MatchBoolPrefix {
                field: "code".into(),
                query: prefix.into(),
                all: true,
            }],
            ..Default::default()
        }),
        ..Default::default()
    }
}
#[test]
fn unique_terms_across_segments_are_bounded_and_cancelable() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("code".into(), FieldType::Keyword)].into()).unwrap();
    let codes: Vec<_> = (0..128).map(|i| format!("AB-{i}")).collect();
    index.put("a", json!({"code":codes})).unwrap();
    index.put("b", json!({"code":codes})).unwrap();
    assert_eq!(index.search(&query("AB")).unwrap().total, 2);
    let polls = Cell::new(0);
    let cancelled = index.search_checked(&query("AB"), &|| {
        polls.set(polls.get() + 1);
        polls.get() >= 4
    });
    assert!(matches!(cancelled, Err(Error::Cancelled)));
    index.delete("b").unwrap();
    index.put("a", json!({"code":"CD-1"})).unwrap();
    drop(index);
    let index = Index::open(dir.path()).unwrap();
    assert_eq!(index.search(&query("AB")).unwrap().total, 0);
    assert_eq!(index.search(&query("CD")).unwrap().hits[0].id, "a");
    let large: Vec<_> = (0..100).map(|i| format!("EF-{i:06000}")).collect();
    index.put("c", json!({"code":large})).unwrap();
    assert!(matches!(index.search(&query("EF")), Err(Error::Invalid(_))));
}
