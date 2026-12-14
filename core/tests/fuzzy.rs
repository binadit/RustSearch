use rustsearch_core::{Boolean, Clause, Error, FieldType, Fuzzy, Index, Search};
use serde_json::json;
use std::cell::Cell;

fn query(value: &str, prefix_length: usize) -> Search {
    let fuzzy = Fuzzy {
        value: value.into(),
        prefix_length,
        fuzziness: 1,
        max_expansions: 50,
        transpositions: true,
    };
    Search {
        boolean: Some(Boolean {
            must: vec![Clause::Fuzzy("code".into(), fuzzy)],
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn prefix_and_distance_must_hold_for_the_same_term() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("code".into(), FieldType::Keyword)].into()).unwrap();
    index
        .put("wrong", json!({"code":["boatswain","goat"]}))
        .unwrap();
    index.put("right", json!({"code":"boats"})).unwrap();
    let q = query("boat", 4);
    let response = index.search_checked(&q, &|| false).unwrap();
    assert_eq!(response.total, 1);
    assert_eq!(response.hits[0].id, "right");
    assert!(!index.explain("wrong", &q).unwrap().unwrap().matched);
}

#[test]
fn large_dictionaries_fail_closed_and_respond_to_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("code".into(), FieldType::Keyword)].into()).unwrap();
    let mut keys: Vec<_> = (0..4097).map(|i| format!("a-{i}")).collect();
    keys.extend((0..100).map(|i| format!("b-{i:06000}")));
    keys.push("café".to_owned());
    index.put("x", json!({"code":keys})).unwrap();
    for q in [query("absent", 1), query("budget", 1)] {
        assert!(matches!(index.search(&q), Err(Error::Invalid(_))));
    }
    let checks = Cell::new(0);
    let result = index.search_checked(&query("absent", 1), &|| {
        checks.set(checks.get() + 1);
        checks.get() == 6
    });
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(index.search(&query("cafe", 3)).unwrap().total, 1);
}
