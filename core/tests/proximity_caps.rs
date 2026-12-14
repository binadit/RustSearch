use rustsearch_core::{Boolean, Clause, Error, FieldType, Index, Search};
use serde_json::json;

#[test]
fn candidate_limit_is_checked_before_page_size() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("title".into(), FieldType::Text)].into()).unwrap();
    let query = Search {
        boolean: Some(Boolean {
            must: vec![Clause::Proximity("title".into(), "blue boat".into(), 1)],
            ..Default::default()
        }),
        size: 1,
        ..Default::default()
    };
    index
        .bulk(
            (0..10_001)
                .map(|id| (id.to_string(), Some(json!({"title":"blue boat"}))))
                .collect(),
        )
        .unwrap();
    assert!(
        matches!(index.search(&query),Err(Error::Invalid(message)) if message.contains("10000"))
    );
    index.delete("0").unwrap();
    assert_eq!(index.search(&query).unwrap().total, 10_000);
    assert!(index.explain("1", &query).unwrap().unwrap().matched);
}
