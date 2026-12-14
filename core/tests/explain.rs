use rustsearch_core::{Boolean, Clause, Error, FieldType, Index, Search};
use serde_json::json;

#[test]
fn explanation_tracks_hits_and_distinguishes_zero_score_nonmatch_and_missing() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(
        dir.path(),
        [
            ("title".into(), FieldType::Text),
            ("region".into(), FieldType::Keyword),
            ("price".into(), FieldType::Long),
        ]
        .into(),
    )
    .unwrap();
    index
        .bulk(vec![
            (
                "a".into(),
                Some(json!({"title":"Red shoe","region":"EU","price":49})),
            ),
            (
                "b".into(),
                Some(json!({"title":"Red travel shoe","region":"US","price":84})),
            ),
            (
                "c".into(),
                Some(json!({"title":"Blue boot","region":"EU","price":35})),
            ),
        ])
        .unwrap();
    let filter = Clause::Condition("region".into(), json!("EU"));
    for request in [
        Search {
            boolean: Some(Boolean {
                must: vec![Clause::All],
                should: vec![
                    Clause::Phrase("title".into(), "blue boot".into()),
                    Clause::Match(vec!["title".into()], "boot".into()),
                    Clause::Prefix("title".into(), "bl".into()),
                    Clause::Condition("price".into(), json!({"gt":50})),
                ],
                ..Default::default()
            }),
            ..Default::default()
        },
        Search {
            q: "shoe".into(),
            fields: vec!["title".into()],
            ..Default::default()
        },
        Search {
            q: "Red".into(),
            filters: [("price".into(), json!({"lte":50}))].into(),
            ..Default::default()
        },
        Search {
            boolean: Some(Boolean {
                must: vec![Clause::Phrase("title".into(), "red shoe".into())],
                filter: vec![filter.clone()],
                ..Default::default()
            }),
            ..Default::default()
        },
        Search {
            boolean: Some(Boolean {
                must_not: vec![filter.clone()],
                ..Default::default()
            }),
            ..Default::default()
        },
        Search {
            boolean: Some(Boolean {
                should: vec![Clause::Prefix("title".into(), "sh".into()), filter.clone()],
                minimum_should_match: Some(2),
                ..Default::default()
            }),
            ..Default::default()
        },
        Search {
            boolean: Some(Boolean {
                filter: vec![filter.clone()],
                ..Default::default()
            }),
            ..Default::default()
        },
    ] {
        let result = index.search(&request).unwrap();
        assert!(result.total > 0);
        for id in ["a", "b", "c"] {
            let actual = index.explain(id, &request).unwrap().unwrap();
            let expected = result.hits.iter().find(|h| h.id == id);
            assert_eq!(actual.matched, expected.is_some());
            assert_eq!(
                actual.explanation.value(),
                expected.map_or(0.0, |h| h.score)
            );
            let encoded = serde_json::to_value(&actual).unwrap();
            assert!(
                encoded["explanation"]["description"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
            );
            if actual.matched && request.q == "shoe" {
                assert!(encoded["explanation"]["details"].is_array());
                assert!(encoded.to_string().contains("idf"));
            }
        }
        assert!(index.explain("missing", &request).unwrap().is_none());
    }
}

#[test]
fn explain_uses_live_revisions_and_rejects_bad_queries() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("title".into(), FieldType::Text)].into()).unwrap();
    let mut request = Search {
        q: "shoe".into(),
        ..Default::default()
    };
    index.put("1", json!({"title":"Shoe"})).unwrap();
    assert!(index.explain("1", &request).unwrap().unwrap().matched);
    index.put("1", json!({"title":"Boot"})).unwrap();
    assert!(!index.explain("1", &request).unwrap().unwrap().matched);
    assert!(matches!(
        index.explain("", &request),
        Err(Error::Invalid(_))
    ));
    index.delete("1").unwrap();
    assert!(index.explain("1", &request).unwrap().is_none());
    request.fields.push("unknown".into());
    assert!(matches!(
        index.explain("1", &request),
        Err(Error::Invalid(_))
    ));
}
