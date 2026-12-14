use rustsearch_core::{Boolean, Clause, Error, FieldType, Index, Search};
use serde_json::json;
use std::cell::Cell;

fn query(pattern: &str) -> Search {
    Search {
        boolean: Some(Boolean {
            must: vec![Clause::Regexp("code".into(), pattern.into())],
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn regexp_limits_are_errors_not_partial_results() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("code".into(), FieldType::Keyword)].into()).unwrap();
    let words = (0..128).map(|i| format!("AB-{i}")).collect::<Vec<_>>();
    index.put("first", json!({"code":words})).unwrap();
    index.put("second", json!({"code":words})).unwrap();
    let max = "Z".repeat(63);
    index.put("limit", json!({"code":max})).unwrap();
    assert_eq!(index.search(&query(&max)).unwrap().total, 1);
    let request = query("AB-[0-9]+");
    let result = index.search(&request).unwrap();
    assert_eq!(result.total, 2);
    assert!(result.hits.iter().all(|h| h.score == 1.0));
    index.put("extra", json!({"code":"AB-128"})).unwrap();
    assert!(matches!(index.search(&request),Err(Error::Invalid(s)) if s.contains("128 distinct")));
    let large: Vec<_> = (0..100).map(|i| format!("EF-{i:06000}")).collect();
    index.put("large", json!({"code":large})).unwrap();
    let polls = Cell::new(0);
    let cancel = index.search_checked(&query("EF-.*Z"), &|| {
        polls.set(polls.get() + 1);
        polls.get() >= 20
    });
    assert!(matches!(cancel, Err(Error::Cancelled)));
    assert!(
        matches!(index.search(&query("EF-.*Z")), Err(Error::Invalid(s)) if s.contains("512 KiB"))
    );
    let many: Vec<_> = (0..4097)
        .map(|i| (format!("many-{i}"), Some(json!({"code":format!("CD-{i}")}))))
        .collect();
    index.bulk(many).unwrap();
    assert!(
        matches!(index.search(&query("CD-.*Z")), Err(Error::Invalid(s)) if s.contains("4096 term visits"))
    );
    assert_eq!(index.search(&query("CD-4096")).unwrap().total, 1);
}
