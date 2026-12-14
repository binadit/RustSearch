use rustsearch_core::{Error, FieldType, Index, Search};
use serde_json::json;

#[test]
fn rejects_excessive_page_bytes_but_keeps_counts_and_small_pages_available() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("text".into(), FieldType::Text)].into()).unwrap();
    let doc = json!({"text":"x".repeat(1024*1024)});
    index
        .bulk(
            (0..16)
                .map(|n| (n.to_string(), Some(doc.clone())))
                .collect(),
        )
        .unwrap();
    let mut query = Search {
        size: 16,
        ..Default::default()
    };
    assert!(matches!(index.search(&query), Err(Error::Invalid(_))));
    query.size = 1;
    let result = index.search(&query).unwrap();
    assert_eq!(result.total, 16);
    assert_eq!(result.hits.len(), 1);
}
