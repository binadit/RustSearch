use rustsearch_core::{Boolean, Clause, FieldType::*, Index, Search, Sort, validate_mapping};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn schema() -> BTreeMap<String, rustsearch_core::FieldType> {
    [
        ("title".into(), Text),
        ("brand".into(), Keyword),
        ("variants".into(), Nested),
        ("variants.color".into(), Keyword),
        ("variants.size".into(), Long),
        ("variants.stock".into(), Boolean),
        ("other".into(), Nested),
        ("other.color".into(), Keyword),
    ]
    .into()
}

fn clause(name: &str, value: Value) -> Clause {
    Clause::Condition(name.into(), value)
}
fn request(filter: Vec<Clause>) -> Search {
    Search {
        boolean: Some(Boolean {
            must: vec![Clause::Nested {
                path: "variants".into(),
                filter,
            }],
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn same_object_match_survives_reopen_rebuild_and_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("original");
    let index = Index::create(&path, schema()).unwrap();
    index.put("wrong",json!({"title":"shoes","brand":"ACME","variants":[{"color":"red","size":42,"stock":true},{"color":"black","size":43,"stock":true}],"other":{"color":"red"}})).unwrap();
    let mut list = vec![json!({"color":null}); 31];
    list.push(json!({"color":"red","size":43,"stock":true}));
    let right = json!({"brand":"ACME","variants":list});
    index.put("right", right.clone()).unwrap();
    index
        .put(
            "null",
            json!({"variants":[null,{},{"size":null}],"other":null}),
        )
        .unwrap();
    index.put("empty", json!({"variants":[]})).unwrap();
    drop(index);
    let index = Index::open(&path).unwrap();
    assert_eq!(index.schema(), &schema());
    assert_eq!(index.search(&Search::default()).unwrap().total, 4);
    assert_eq!(
        index
            .search(&Search {
                q: "red".into(),
                ..Default::default()
            })
            .unwrap()
            .total,
        0
    );
    assert_eq!(
        index
            .search(&Search {
                q: "shoes".into(),
                ..Default::default()
            })
            .unwrap()
            .total,
        1
    );
    let mut q = request(vec![
        clause("variants.color", json!("red")),
        clause("variants.size", json!({"gte":43,"lt":44})),
        clause("variants.stock", json!(true)),
    ]);
    q.facets.push("brand".into());
    let found = index.search(&q).unwrap();
    assert_eq!(found.total, 1);
    assert_eq!(found.hits[0].source, right);
    assert_eq!(found.hits[0].score, 0.);
    assert_eq!(found.facets["brand"]["ACME"], 1);
    assert!(!index.explain("wrong", &q).unwrap().unwrap().matched);
    assert!(index.explain("right", &q).unwrap().unwrap().matched);
    let mut filtered = q.clone();
    let boolean = filtered.boolean.as_mut().unwrap();
    boolean.filter = std::mem::take(&mut boolean.must);
    assert_eq!(index.search(&filtered).unwrap().hits[0].score, 0.);
    let root = Search {
        boolean: Some(Boolean {
            must: vec![clause("variants.color", json!("red"))],
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(index.search(&root).unwrap().total, 0);
    let mut expanded = schema();
    expanded.insert("added".into(), Keyword);
    let rebuilt = index.rebuild(&dir.path().join("new"), expanded).unwrap();
    assert_eq!(rebuilt.search(&q).unwrap().total, 1);
    rebuilt
        .put("right", json!({"variants":{"size":41,"color":"red"}}))
        .unwrap();
    assert_eq!(rebuilt.search(&q).unwrap().total, 0);
    assert_eq!(
        rebuilt
            .search(&request(vec![clause("variants.size", json!(41))]))
            .unwrap()
            .total,
        1
    );
}

#[test]
fn reject_flat_queries_incorrect_paths_and_unsupported_conditions() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), schema()).unwrap();
    for filter in [
        vec![],
        vec![Clause::All],
        vec![clause("variants.stock", json!(true)); 9],
        vec![clause("other.color", json!("red"))],
        vec![clause("variants.no", json!("x"))],
        vec![clause("variants.stock", json!(1))],
        vec![clause("variants.size", json!(null))],
        vec![clause("variants.color", json!(["red"]))],
        vec![clause("variants.color", json!({"gt":"x"}))],
    ] {
        assert!(index.search(&request(filter)).is_err());
    }
    for field in ["variants", "variants.color", "_rs_n_0_variants.color"] {
        assert!(
            index
                .search(&Search {
                    filters: [(field.into(), json!(["red"]))].into(),
                    ..Default::default()
                })
                .is_err()
        );
        assert!(
            index
                .search(&Search {
                    facets: vec![field.into()],
                    ..Default::default()
                })
                .is_err()
        );
        assert!(
            index
                .search(&Search {
                    sort: Some(Sort {
                        field: field.into(),
                        desc: false
                    }),
                    ..Default::default()
                })
                .is_err()
        );
    }
}

#[test]
fn malformed_sources_and_overflow_never_replace_a_row() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), schema()).unwrap();
    index.put("id", json!({"title":"original"})).unwrap();
    for bad in [
        json!({"variants.color":"x"}),
        json!({"variants.size":null}),
        json!({"variants":false}),
        json!({"variants":[[{}]]}),
        json!({"variants":{"size":"42"}}),
        json!({"variants":{"stock":1}}),
        json!({"variants":{"unknown":null}}),
        json!({"variants":{"color":[[]]}}),
        json!({"variants":{"color":["red",1]}}),
        json!({"variants":{"color":vec!["x";65]}}),
        json!({"variants":{"size":[42]}}),
        json!({"variants":{"stock":[true]}}),
        json!({"variants":{"color":"x".repeat(8193)}}),
        json!({"variants":vec![json!({});33]}),
    ] {
        assert!(index.put("id", bad).is_err());
    }
    assert_eq!(index.get("id").unwrap(), Some(json!({"title":"original"})));
}

#[test]
fn enforce_mapping_budget_and_keep_plain_indexes_small() {
    let dir = tempfile::tempdir().unwrap();
    drop(Index::create(dir.path(), [("kind".into(), Keyword)].into()).unwrap());
    assert_eq!(
        tantivy::Index::open_in_dir(dir.path())
            .unwrap()
            .schema()
            .num_fields(),
        3
    );
    for bad in [
        ("a.b", Nested),
        ("a.b.c", Long),
        ("a.b", Double),
        ("a.b", Date),
        ("a.b", Text),
    ] {
        assert!(validate_mapping(&[("a".into(), Nested), (bad.0.into(), bad.1)].into()).is_err());
    }
    let mut mapping = BTreeMap::from([("a".into(), Nested)]);
    assert!(validate_mapping(&mapping).is_err());
    for i in 0..16 {
        mapping.insert(format!("a.f{i}"), Long);
    }
    validate_mapping(&mapping).unwrap();
    let full = tempfile::tempdir().unwrap();
    let full_index = Index::create(full.path(), mapping.clone()).unwrap();
    full_index.put("1", json!({"a":{"f15":10}})).unwrap();
    mapping.insert("a.extra".into(), Long);
    assert!(validate_mapping(&mapping).is_err());
}

#[test]
fn nested_terms_reject_more_than_ten_thousand_keys_even_for_size_one() {
    use rustsearch_core::{Error, NestedAggregation, NestedTerms};
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), schema()).unwrap();
    let rows = (0..5)
        .map(|id| {
            let variants = (0..32)
                .map(|slot| {
                    let keys = (0..64)
                        .map(|n| format!("{id}-{slot}-{n}"))
                        .collect::<Vec<_>>();
                    json!({"color":keys})
                })
                .collect::<Vec<_>>();
            (id.to_string(), Some(json!({"variants":variants})))
        })
        .collect();
    index.bulk(rows).unwrap();
    let mut group = NestedAggregation {
        name: "items".into(),
        path: "variants".into(),
        terms: None,
    };
    let request = |group| Search {
        size: 0,
        nested_aggregation: Some(group),
        ..Default::default()
    };
    assert_eq!(
        index.search(&request(group.clone())).unwrap().metrics["items"]["doc_count"],
        160
    );
    group.terms = Some(NestedTerms {
        name: "colors".into(),
        field: "variants.color".into(),
        size: 1,
    });
    assert!(
        matches!(index.search(&request(group)),Err(Error::Invalid(message)) if message.contains("10000 distinct"))
    );
}
