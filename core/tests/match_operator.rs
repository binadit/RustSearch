use rustsearch_core::{Boolean, Clause, FieldType, Index, Search};
use serde_json::json;
#[test]
fn existing_library_queries_still_require_all_terms() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("title".to_owned(), FieldType::Text)].into()).unwrap();
    index
        .bulk(vec![
            (
                "a".into(),
                Some(json!({"title":"Blueberry blue-blue blue."})),
            ),
            ("b".into(), Some(json!({"title":"BOAT BLUE"}))),
        ])
        .unwrap();
    let simple = Search {
        q: "boat blue".into(),
        ..Default::default()
    };
    let boolean = Search {
        boolean: Some(Boolean {
            must: vec![Clause::Match(vec!["title".into()], "boat blue".into())],
            ..Default::default()
        }),
        ..Default::default()
    };
    for request in [simple, boolean] {
        let result = index.search(&request).unwrap();
        assert_eq!(result.total, 1);
        assert_eq!(result.hits[0].id, "b");
    }
}
