use rustsearch_core::{FieldType::*, Index, Search};
use serde_json::json;
use tempfile::tempdir;

#[test]
fn filters_match_one_variant_and_facets_cover_every_page() {
    let dir = tempdir().unwrap();
    let index = Index::create(
        dir.path(),
        [
            ("name".into(), Text),
            ("ean".into(), Keyword),
            ("brand".into(), Keyword),
            ("color".into(), Keyword),
            ("size".into(), Long),
            ("price".into(), Long),
            ("product".into(), Keyword),
            ("available".into(), Boolean),
            ("since".into(), Date),
        ]
        .into(),
    )
    .unwrap();
    let variants = [
        ("001", "black", 42, 9000, "A"),
        ("002", "white", 43, 8500, "A"),
        ("003", "red", 43, 12000, "B"),
    ];
    let documents = variants.iter().map(|(id, color, size, price, product)| {
        let doc = json!({
            "name": "High work shoe",
            "ean": id,
            "product": product,
            "brand": ["Acme", "Acme"],
            "price": price,
            "color": color,
            "size": size,
            "available": true,
            "since": "2026-03-01"
        });
        (id.to_string(), Some(doc))
    });
    index.bulk(documents.collect()).unwrap();
    drop(index);
    let index = Index::open(dir.path()).unwrap();
    let run = |body| {
        index
            .search(&serde_json::from_value::<Search>(body).unwrap())
            .unwrap()
    };
    assert_eq!(
        run(json!({"q":"WORK shoe","filters":{"color":"black","size":43}})).total,
        0
    );
    let result = run(json!({
        "q": "work shoe",
        "filters": {
            "price": {"lt": 10000},
            "available": true,
            "since": {"gte": "2026-03-01"}
        },
        "size": 1,
        "sort": {"field": "price"},
        "facets": ["brand", "color"]
    }));
    assert_eq!(result.total, 2);
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.hits[0].id, "002");
    assert_eq!(result.facets["brand"]["Acme"], 2);
    assert_eq!(
        run(json!({"size":0,"facets":["brand"],"distinct_by":"product"})).facets["brand"]["Acme"],
        2
    );
    assert_eq!(run(json!({"q":"001"})).hits[0].id, "001");
    assert_eq!(run(json!({"q":"1"})).total, 0);
    assert_eq!(
        run(json!({"filters":{"ean":"002"}})).hits[0].source["ean"],
        "002"
    );
    assert!(index.put("004", json!({"ean":4})).is_err());
    assert!(index.put("004", json!({"unknown":4})).is_err());
}

#[test]
fn invalid_batches_leave_no_partial_data_and_retries_replace_rows() {
    let dir = tempdir().unwrap();
    let index = Index::create(dir.path(), [("name".into(), Text)].into()).unwrap();
    let item = json!({"name":"first"});
    index.put("1", item.clone()).unwrap();
    assert!(
        index
            .bulk(vec![
                ("1".into(), None),
                ("2".into(), Some(json!({"name":3})))
            ])
            .is_err()
    );
    assert_eq!(index.get("1").unwrap(), Some(item));
    for _ in 0..2 {
        index.put("1", json!({"name":"second"})).unwrap();
    }
    assert_eq!(index.search(&Search::default()).unwrap().total, 1);
    assert_eq!(index.get("1").unwrap().unwrap()["name"], "second");
    index.delete("1").unwrap();
    drop(index);
    assert_eq!(Index::open(dir.path()).unwrap().get("1").unwrap(), None);
}

#[test]
fn ranges_dates_missing_and_field_selection() {
    let dir = tempdir().unwrap();
    let index = Index::create(
        dir.path(),
        [
            ("price".into(), Double),
            ("name".into(), Text),
            ("note".into(), Text),
            ("since".into(), Date),
            ("sku".into(), Keyword),
        ]
        .into(),
    )
    .unwrap();
    index.bulk(vec![
        ("a".into(), Some(json!({
            "price":10, "name":"Cordless", "note":"drill", "sku":"a-2",
            "since":"2026-03-01T10:00:00.001+01:00"
        }))),
        ("b".into(), Some(json!({
            "price":10.25,"name":"Cordless drill","sku":"a-1","since":"2026-03-01T09:00:00.002Z"
        }))),
        ("c".into(), Some(json!({"price":null, "name":"other"}))),
    ]).unwrap();
    let run = |body| index.search(&serde_json::from_value::<Search>(body).unwrap());
    assert_eq!(run(json!({"q":"cordless drill"})).unwrap().total, 2);
    assert_eq!(
        run(json!({"q":"cordless drill","fields":["name"]}))
            .unwrap()
            .total,
        1
    );
    assert_eq!(
        run(json!({"filters":{"since":"2026-03-01T09:00:00.001Z"}}))
            .unwrap()
            .total,
        1
    );
    assert_eq!(
        run(json!({"filters":{"price":{"gt":10,"lte":10.25}}}))
            .unwrap()
            .total,
        1
    );
    assert_eq!(
        run(json!({"filters":{"price":{"gte":11,"lt":10}}}))
            .unwrap()
            .total,
        0
    );
    for field in ["price", "since", "sku"] {
        let response =
            run(json!({"q":"cordless","sort":{"field":field,"desc":field!="sku"}})).unwrap();
        assert_eq!(response.hits[0].id, "b");
    }
    for body in [
        json!({"filters":{"price":{"gt":10,"gte":1}}}),
        json!({"filters":{"price":{"gte":false}}}),
        json!({"filters":{"since":"2026-11-31"}}),
        json!({"filters":{"sku":{"lt":5}}}),
        json!({"facets":["unknown"]}),
        json!({"size":10000,"from":1}),
    ] {
        assert!(run(body).is_err());
    }
}

#[test]
fn last_bulk_operation_wins_and_concurrent_readers_see_consistent_counts() {
    let dir = tempdir().unwrap();
    let index = Index::create(dir.path(), [("sku".into(), Keyword)].into()).unwrap();
    index
        .bulk(vec![
            ("1".into(), Some(json!({"sku":"one"}))),
            ("1".into(), Some(json!({"sku":"two"}))),
            ("2".into(), Some(json!({"sku":"three"}))),
            ("2".into(), None),
        ])
        .unwrap();
    assert_eq!(index.search(&Search::default()).unwrap().total, 1);
    assert_eq!(index.get("1").unwrap().unwrap()["sku"], "two");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..4 {
                index.put("1", json!({"sku":i.to_string()})).unwrap();
            }
        });
        let request = Search {
            facets: vec!["sku".into()],
            ..Search::default()
        };
        for _ in 0..60 {
            let result = index.search(&request).unwrap();
            assert_eq!(result.total, 1);
            let key = result.hits[0].source["sku"].as_str().unwrap();
            assert_eq!(result.facets["sku"][key], 1);
        }
    });
}

#[test]
fn tied_results_use_id_order_even_when_document_order_changes() {
    let dir = tempdir().unwrap();
    let index = Index::create(
        dir.path(),
        [("price".into(), Long), ("name".into(), Text)].into(),
    )
    .unwrap();
    index
        .bulk(
            ["z", "a", "b"]
                .into_iter()
                .map(|id| (id.to_owned(), Some(json!({"price":4,"name":"tie"}))))
                .collect(),
        )
        .unwrap();
    for request in [
        json!({"q":"tie"}),
        json!({"sort":{"field":"price","desc":true}}),
    ] {
        let result = index
            .search(&serde_json::from_value(request).unwrap())
            .unwrap();
        assert_eq!(
            result.hits.iter().map(|hit| &*hit.id).collect::<Vec<_>>(),
            ["a", "b", "z"]
        );
    }
}

#[test]
fn cardinality_counts_each_product_once_per_brand_in_the_same_search() {
    let dir = tempdir().unwrap();
    let index = Index::create(
        dir.path(),
        [
            ("brand".into(), Keyword),
            ("product".into(), Keyword),
            ("size".into(), Long),
        ]
        .into(),
    )
    .unwrap();
    let items = [
        json!({"brand":["Alpha","Alpha"], "product":"P1","size":40}),
        json!({"brand":"Alpha", "product":"P1","size":41}),
        json!({"brand":"Alpha", "product":"P2","size":42}),
        json!({"brand":"Beta", "product":"P1","size":40}),
        json!({"brand":"Beta", "product":["P1","P3","P3",null],"size":41}),
        json!({"brand":"Beta","size":42}),
        json!({"brand":"Gamma", "product":null,"size":42}),
    ];
    index
        .bulk(
            items
                .into_iter()
                .enumerate()
                .map(|(i, item)| (i.to_string(), Some(item)))
                .collect(),
        )
        .unwrap();
    let run = |body| index.search(&serde_json::from_value::<Search>(body).unwrap());
    let plain = run(json!({"facets":["brand"]})).unwrap();
    assert!(plain.variant_facets.is_empty());
    assert_eq!(plain.facets["brand"]["Alpha"], 3);
    let response = run(json!({"size":1,"facets":["brand"],"cardinality":"product"})).unwrap();
    assert_eq!(response.hits.len(), 1);
    assert_eq!(response.total, 7);
    assert_eq!(response.variant_facets, plain.facets);
    assert_eq!(response.facets["brand"]["Alpha"], 2);
    assert_eq!(response.facets["brand"]["Beta"], 2);
    assert_eq!(response.facets["brand"]["Gamma"], 0);
    let grouped =
        run(json!({"filters":{"brand":"Alpha"},"facets":["brand"],"distinct_by":"product"}))
            .unwrap();
    assert_eq!(grouped.facets["brand"]["Alpha"], 2);
    assert_eq!(grouped.variant_facets["brand"]["Alpha"], 3);
    assert!(run(json!({"facets":["brand"],"distinct_by":"product"})).is_err());
    assert!(run(json!({"facets":["brand"],"cardinality":"absent"})).is_err());
    assert!(
        run(json!({"facets":["brand"],"distinct_by":"product","cardinality":"product"})).is_err()
    );
}

#[test]
fn partial_bulk_is_ordered_durable_and_keeps_rejected_replacements() {
    let dir = tempdir().unwrap();
    let index = Index::create(dir.path(), [("name".into(), Text)].into()).unwrap();
    let original = json!({"name":"keep"});
    index.put("keep", original.clone()).unwrap();
    let changes = vec![
        (
            "keep".into(),
            Some(json!({"private-field":"private-value"})),
        ),
        ("new".into(), Some(json!({"name":"first"}))),
        (String::new(), None),
        ("new".into(), Some(json!({"name":2}))),
        ("removed".into(), Some(json!({"name":"temporary"}))),
        ("removed".into(), None),
    ];
    for _ in 0..2 {
        let errors = index.bulk_partial(changes.clone()).unwrap();
        assert_eq!(
            errors.iter().map(Option::is_some).collect::<Vec<_>>(),
            [true, false, true, true, false, false]
        );
        for reason in errors.iter().flatten() {
            assert!(!reason.is_empty() && !reason.contains("private"));
        }
    }
    assert!(index.bulk_partial(vec![]).unwrap().is_empty());
    assert!(
        index
            .bulk_partial(vec![("keep".into(), Some(json!(false)))])
            .unwrap()[0]
            .is_some()
    );
    drop(index);
    let reopened = Index::open(dir.path()).unwrap();
    assert_eq!(reopened.get("keep").unwrap(), Some(original));
    assert_eq!(reopened.get("new").unwrap(), Some(json!({"name":"first"})));
    assert_eq!(reopened.get("removed").unwrap(), None);
    assert_eq!(reopened.search(&Search::default()).unwrap().total, 2);
}
