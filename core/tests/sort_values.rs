//! The value a sorted search ordered each hit by.
use rustsearch_core::{FieldType, Index, Search, Sort};
use serde_json::{Value, json};

fn page(index: &Index, field: &str, desc: bool) -> Vec<(String, Option<Value>)> {
    let request = Search {
        size: 10,
        sort: Some(Sort {
            field: field.into(),
            desc,
        }),
        ..Default::default()
    };
    index
        .search(&request)
        .unwrap()
        .hits
        .into_iter()
        .map(|hit| (hit.id, hit.sort_value))
        .collect()
}

#[test]
fn double_keyword_and_date_sorts_return_their_values_with_missing_last() {
    let dir = tempfile::tempdir().unwrap();
    let schema = [
        ("price".to_owned(), FieldType::Double),
        ("kind".to_owned(), FieldType::Keyword),
        ("at".to_owned(), FieldType::Date),
        ("n".to_owned(), FieldType::Long),
    ];
    let index = Index::create(dir.path(), schema.into()).unwrap();
    index
        .bulk(vec![
            (
                "a".into(),
                Some(json!({"price":-1.5,"kind":"b","at":"2026-01-02T00:00:00Z","n":2})),
            ),
            (
                "b".into(),
                Some(json!({"price":2,"kind":"a","at":"1969-01-02T00:00:00Z"})),
            ),
            ("c".into(), Some(json!({"n":-7}))),
            // Equal values order by ascending ID.
            (
                "d".into(),
                Some(json!({"price":2,"kind":"a","at":"1969-01-02T00:00:00Z","n":2})),
            ),
        ])
        .unwrap();
    let row = |id: &str, value: Value| (id.to_owned(), Some(value));
    assert_eq!(
        page(&index, "price", false),
        [
            row("a", json!(-1.5)),
            row("b", json!(2.0)),
            row("d", json!(2.0)),
            row("c", Value::Null)
        ]
    );
    assert_eq!(
        page(&index, "price", true),
        [
            row("b", json!(2.0)),
            row("d", json!(2.0)),
            row("a", json!(-1.5)),
            row("c", Value::Null)
        ]
    );
    assert_eq!(
        page(&index, "kind", false),
        [
            row("b", json!("a")),
            row("d", json!("a")),
            row("a", json!("b")),
            row("c", Value::Null)
        ]
    );
    assert_eq!(
        page(&index, "kind", true),
        [
            row("a", json!("b")),
            row("b", json!("a")),
            row("d", json!("a")),
            row("c", Value::Null)
        ]
    );
    let (early, late) = (-31_449_600_000i64, 1_767_312_000_000i64);
    assert_eq!(
        page(&index, "at", false),
        [
            row("b", json!(early)),
            row("d", json!(early)),
            row("a", json!(late)),
            row("c", Value::Null)
        ]
    );
    assert_eq!(
        page(&index, "at", true),
        [
            row("a", json!(late)),
            row("b", json!(early)),
            row("d", json!(early)),
            row("c", Value::Null)
        ]
    );
    // A long sort keeps its own form and a search by score has no value.
    assert!(
        page(&index, "n", false)
            .iter()
            .all(|(_, value)| value.is_none())
    );
    let scored = index
        .search(&Search {
            size: 10,
            ..Default::default()
        })
        .unwrap();
    assert!(scored.hits.iter().all(|hit| hit.sort_value.is_none()));
}
