use rustsearch_core::{Bm25, Boolean, Clause, Error, FieldType, Index, Search, Sort};
use serde_json::json;
use std::cell::Cell;

fn query(params: Option<Bm25>) -> Search {
    let field = "title".to_owned();
    let query = "boat".to_owned();
    let clause = match params {
        Some(params) => Clause::MatchBm25 {
            field,
            query,
            all: false,
            minimum: None,
            params,
        },
        None => Clause::MatchOperator {
            field,
            query,
            all: false,
            minimum: None,
        },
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
fn default_parameters_match_native_across_segments_and_deletes() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(
        dir.path(),
        [
            ("title".into(), FieldType::Text),
            ("n".into(), FieldType::Long),
        ]
        .into(),
    )
    .unwrap();
    let mut tuned = query(Some(Bm25 { k1: 1.2, b: 0.75 }));
    assert_eq!(index.search(&tuned).unwrap().total, 0);
    index
        .bulk(vec![
            ("old".into(), Some(json!({"title":"boat boat","n":1}))),
            (
                "long".into(),
                Some(json!({"title":format!("boat {}", "word ".repeat(100)),"n":3})),
            ),
            ("missing".into(), Some(json!({"n":4}))),
        ])
        .unwrap();
    index
        .put("new", json!({"title":["boat","boat blue"],"n":2}))
        .unwrap();
    index.put("absent", json!({"title":"ship","n":5})).unwrap();
    let verify = |index: &Index, count| {
        let native = index.search(&query(None)).unwrap();
        let other = index.search_checked(&tuned, &|| false).unwrap();
        assert_eq!(other.total, count);
        assert_eq!(native.total, count);
        for (left, right) in native.hits.iter().zip(&other.hits) {
            assert_eq!(left.id, right.id);
            assert_eq!(left.score, right.score);
        }
    };
    verify(&index, 3);
    index.delete("old").unwrap();
    verify(&index, 2);
    drop(index);
    let reopened = Index::open(dir.path()).unwrap();
    verify(&reopened, 2);
    assert!(reopened.explain("old", &tuned).unwrap().is_none());
    tuned.sort = Some(Sort {
        field: "n".into(),
        desc: false,
    });
    let hits = reopened.search(&tuned).unwrap().hits;
    assert_eq!(
        hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        ["new", "long"]
    );
    for params in [
        Bm25 {
            k1: f64::NAN,
            b: 0.0,
        },
        Bm25 {
            k1: 1.,
            b: f64::INFINITY,
        },
    ] {
        assert!(matches!(
            reopened.search(&query(Some(params))),
            Err(Error::Invalid(_))
        ));
    }
}

#[test]
fn tuned_scan_honors_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("title".into(), FieldType::Text)].into()).unwrap();
    index
        .bulk(
            (0..700)
                .map(|i| (i.to_string(), Some(json!({"title":"boat"}))))
                .collect(),
        )
        .unwrap();
    let tuned = query(Some(Bm25 { k1: 2., b: 1. }));
    let polls = Cell::new(0);
    let result = index.search_checked(&tuned, &|| {
        polls.set(polls.get() + 1);
        polls.get() >= 5
    });
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(index.search(&tuned).unwrap().total, 700);
}

#[test]
fn length_normalization_changes_the_top_hit_before_collection() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("title".into(), FieldType::Text)].into()).unwrap();
    index.put("short", json!({"title":"boat"})).unwrap();
    index
        .put("long", json!({"title":"boat boat at the shore"}))
        .unwrap();
    for (b, expected) in [(0.0, "long"), (1.0, "short")] {
        let mut tuned = query(Some(Bm25 { k1: 2.0, b }));
        tuned.size = 1;
        let result = index.search(&tuned).unwrap();
        assert_eq!(result.total, 2);
        assert_eq!(result.hits[0].id, expected);
    }
}
