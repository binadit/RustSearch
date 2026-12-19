//! A Boolean inside a Boolean, built through the library without the
//! server's parser.
use rustsearch_core::{Boolean, Clause, FieldType, Index, Search};
use serde_json::json;

fn term(field: &str, value: &str) -> Clause {
    Clause::Condition(field.into(), json!(value))
}

fn nest(boolean: Boolean) -> Clause {
    Clause::Bool(Box::new(boolean))
}

fn ids(index: &Index, boolean: Boolean) -> Result<Vec<String>, rustsearch_core::Error> {
    let request = Search {
        boolean: Some(boolean),
        size: 100,
        ..Default::default()
    };
    let mut ids: Vec<_> = index
        .search(&request)?
        .hits
        .into_iter()
        .map(|hit| hit.id)
        .collect();
    ids.sort();
    Ok(ids)
}

fn index(dir: &std::path::Path) -> Index {
    let schema = [
        ("color".to_owned(), FieldType::Keyword),
        ("size".to_owned(), FieldType::Keyword),
        ("title".to_owned(), FieldType::Text),
    ];
    let index = Index::create(dir, schema.into()).unwrap();
    index
        .bulk(vec![
            (
                "a".into(),
                Some(json!({"color":"red","size":"s","title":"alpha"})),
            ),
            (
                "b".into(),
                Some(json!({"color":"red","size":"l","title":"beta"})),
            ),
            (
                "c".into(),
                Some(json!({"color":"blue","size":"s","title":"alpha beta"})),
            ),
            (
                "d".into(),
                Some(json!({"color":"green","size":"l","title":"gamma"})),
            ),
        ])
        .unwrap();
    index
}

#[test]
fn a_nested_boolean_selects_what_its_logic_says() {
    let dir = tempfile::tempdir().unwrap();
    let index = index(dir.path());
    // (red and not large) or (blue and alpha), and nothing else.
    let either = Boolean {
        should: vec![
            nest(Boolean {
                must: vec![term("color", "red")],
                must_not: vec![term("size", "l")],
                ..Default::default()
            }),
            nest(Boolean {
                filter: vec![term("color", "blue")],
                must: vec![Clause::Match(vec!["title".into()], "alpha".into())],
                ..Default::default()
            }),
        ],
        ..Default::default()
    };
    assert_eq!(ids(&index, either.clone()).unwrap(), ["a", "c"]);
    // Excluding that whole expression leaves the rest.
    let rest = Boolean {
        must_not: vec![nest(either)],
        ..Default::default()
    };
    assert_eq!(ids(&index, rest).unwrap(), ["b", "d"]);
    // An empty Boolean matches everything and None matches nothing.
    let all = Boolean {
        filter: vec![nest(Boolean::default())],
        ..Default::default()
    };
    assert_eq!(ids(&index, all).unwrap(), ["a", "b", "c", "d"]);
    let none = Boolean {
        should: vec![
            Clause::None,
            nest(Boolean {
                must: vec![Clause::None],
                ..Default::default()
            }),
        ],
        ..Default::default()
    };
    assert!(ids(&index, none).unwrap().is_empty());
}

#[test]
fn depth_clauses_and_per_query_features_are_bounded_in_the_engine() {
    let dir = tempfile::tempdir().unwrap();
    let index = index(dir.path());
    let deep = |levels: usize| {
        let mut boolean = Boolean {
            must: vec![term("color", "red")],
            ..Default::default()
        };
        for _ in 1..levels {
            boolean = Boolean {
                must: vec![nest(boolean)],
                ..Default::default()
            };
        }
        boolean
    };
    assert_eq!(ids(&index, deep(Boolean::MAX_DEPTH)).unwrap(), ["a", "b"]);
    assert!(ids(&index, deep(Boolean::MAX_DEPTH + 1)).is_err());
    let wide = |count: usize| Boolean {
        should: (0..count).map(|_| term("color", "red")).collect(),
        ..Default::default()
    };
    // Two nested Booleans of 15 clauses are 32 clauses, two of 16 are 34.
    let pair = |count: usize| Boolean {
        filter: vec![nest(wide(count)), nest(wide(count))],
        ..Default::default()
    };
    assert_eq!(ids(&index, pair(15)).unwrap(), ["a", "b"]);
    assert!(ids(&index, pair(16)).is_err());
    // A pattern is counted on the outermost level only, so it stays there.
    let prefix = Clause::Prefix("color".into(), "re".into());
    let outer = Boolean {
        filter: vec![prefix.clone()],
        ..Default::default()
    };
    assert_eq!(ids(&index, outer).unwrap(), ["a", "b"]);
    let below = Boolean {
        filter: vec![nest(Boolean {
            filter: vec![prefix],
            ..Default::default()
        })],
        ..Default::default()
    };
    assert!(ids(&index, below).is_err());
    // Match fields are counted over the whole tree.
    let fields = |count: usize| Clause::Match(vec!["title".to_owned(); count], "alpha".into());
    let spread = |count: usize| Boolean {
        should: vec![
            nest(Boolean {
                should: vec![fields(count)],
                ..Default::default()
            }),
            fields(count),
        ],
        ..Default::default()
    };
    assert_eq!(ids(&index, spread(128)).unwrap(), ["a", "c"]);
    assert!(ids(&index, spread(129)).is_err());
}
