use rustsearch_core::{Boolean, Clause, Error, FieldType, Index, Search};
use serde_json::json;
use std::cell::Cell;

fn query(pattern: &str, wildcard: bool) -> Search {
    let clause = if wildcard {
        Clause::Wildcard("code".into(), pattern.into())
    } else {
        Clause::Prefix("code".into(), pattern.into())
    };
    Search {
        boolean: Some(Boolean {
            must: vec![clause],
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn pattern_expansion_is_bounded_across_segments() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("code".into(), FieldType::Keyword)].into()).unwrap();
    let words = (0..128).map(|i| format!("AB-{i}")).collect::<Vec<_>>();
    index.put("first", json!({"code":words})).unwrap();
    index.put("second", json!({"code":words})).unwrap();
    let queries = [query("AB-", false), query("AB-*", true)];
    for q in &queries {
        let result = index.search(q).unwrap();
        assert_eq!(result.total, 2);
        assert!(result.hits.iter().all(|h| h.score == 1.0));
    }
    index.put("extra", json!({"code":"AB-128"})).unwrap();
    for q in &queries {
        assert!(matches!(index.search(q),Err(Error::Invalid(s)) if s.contains("128 distinct")));
    }
    assert_eq!(index.search(&query("AB-128", true)).unwrap().total, 1);
}

#[test]
fn even_unmatched_wildcards_consume_scan_budget_and_poll_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("code".into(), FieldType::Keyword)].into()).unwrap();
    let large: Vec<_> = (0..100).map(|i| format!("EF-{i:06000}")).collect();
    index.put("large", json!({"code":large})).unwrap();
    let polls = Cell::new(0);
    let cancel = index.search_checked(&query("EF-*Z", true), &|| {
        polls.set(polls.get() + 1);
        polls.get() >= 20
    });
    assert!(matches!(cancel, Err(Error::Cancelled)));
    for q in [query("EF-*Z", true), query("EF-", false)] {
        assert!(matches!(index.search(&q),Err(Error::Invalid(s)) if s.contains("512 KiB")));
    }
    let many: Vec<_> = (0..4097)
        .map(|i| (format!("many-{i}"), Some(json!({"code":format!("CD-{i}")}))))
        .collect();
    index.bulk(many).unwrap();
    assert!(
        matches!(index.search(&query("CD-*Z",true)),Err(Error::Invalid(s)) if s.contains("4096 term visits"))
    );
    assert_eq!(index.search(&query("CD-4096", false)).unwrap().total, 1);
}
