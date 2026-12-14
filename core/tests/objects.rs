use rustsearch_core::{FieldType::*, Index};
use serde_json::{Value, json};

#[test]
fn nested_objects_and_virtual_keywords_survive_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let schema = [
        ("title".into(), Text),
        ("title.keyword".into(), Keyword),
        ("offers.price".into(), Long),
        ("offers.vendor.name".into(), Text),
        ("offers.vendor.name.keyword".into(), Keyword),
        ("brand.code".into(), Keyword),
    ]
    .into();
    let index = Index::create(dir.path(), schema).unwrap();
    let source = json!({"title":"Zulu Pen","brand":{"code":"Z"},"offers":[
        {"price":9,"vendor":{"name":["De Winkel","De Winkel"]}},
        {"price":3,"vendor":{"name":"De Markt"}},null
    ],"pending":null,"empty":[]});
    index.put("1", source.clone()).unwrap();
    index.put("2",json!({"title":"Blue Pen","brand.code":"Z","offers.price":2,"offers.vendor.name":"De Markt"})).unwrap();
    drop(index);
    let index = Index::open(dir.path()).unwrap();
    assert_eq!(index.get("1").unwrap(), Some(source.clone()));
    let run = |request| {
        index
            .search(&serde_json::from_value(request).unwrap())
            .unwrap()
    };
    let hits = run(
        json!({"q":"markt","fields":["offers.vendor.name"],"filters":{"offers.price":{"gte":3},"title.keyword":"Zulu Pen"}}),
    );
    assert_eq!(hits.total, 1);
    assert_eq!(hits.hits[0].source, source);
    let result = run(
        json!({"sort":{"field":"title.keyword"},"facets":["offers.vendor.name.keyword","title.keyword"],"cardinality":"brand.code"}),
    );
    assert_eq!(result.hits[0].id, "2");
    assert_eq!(
        result.variant_facets["offers.vendor.name.keyword"]["De Winkel"],
        1
    );
    assert_eq!(
        result.variant_facets["offers.vendor.name.keyword"]["De Markt"],
        2
    );
    assert_eq!(result.facets["offers.vendor.name.keyword"]["De Markt"], 1);
    assert_eq!(result.facets["title.keyword"]["Zulu Pen"], 1);
    assert_eq!(
        run(json!({"sort":{"field":"offers.price"}})).hits[0].id,
        "2"
    );
}

#[test]
fn keywords_have_a_byte_limit_and_conflicts_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    for schema in [
        [("a".into(), Keyword), ("a.b".into(), Keyword)],
        [("a".into(), Text), ("a.keyword".into(), Text)],
        [("a".into(), Text), ("b..x".into(), Long)],
        [("a".into(), Text), (["x"; 17].join("."), Long)],
    ] {
        assert!(Index::create(dir.path(), schema.into()).is_err());
    }
    let index = Index::create(
        dir.path(),
        [
            ("a".into(), Text),
            ("a.keyword".into(), Keyword),
            ("b.x".into(), Keyword),
        ]
        .into(),
    )
    .unwrap();
    let long = "test ".repeat(1700);
    index.put("1", json!({"a":long})).unwrap();
    let result = index
        .search(&serde_json::from_value(json!({"q":"test","facets":["a.keyword"]})).unwrap())
        .unwrap();
    assert_eq!(result.total, 1);
    assert!(result.facets["a.keyword"].is_empty());
    let mut deep = json!("x");
    for _ in 0..35 {
        deep = Value::Array(vec![deep]);
    }
    for invalid in [
        json!({"b.x":long}),
        json!({"b":{"x":"b"},"b.x":"b"}),
        json!({"a.keyword":"raw"}),
        json!({"a":{"keyword":"raw"}}),
        json!({"b":{"y":true}}),
        json!({"a":deep}),
    ] {
        assert!(index.put("1", invalid).is_err());
    }
    assert_eq!(index.get("1").unwrap(), Some(json!({"a":long})));
}

#[test]
fn log_fields_accept_unicode_and_virtual_arrays_apply_limits_per_item() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(
        dir.path(),
        [
            ("@timestamp".into(), Date),
            ("labels.café".into(), Text),
            ("labels.café.keyword".into(), Keyword),
            ("分類".into(), Keyword),
        ]
        .into(),
    )
    .unwrap();
    let exact = "é".repeat(4096);
    let oversized = format!("{exact}é");
    index.put("log",json!({"@timestamp":"2026-12-13T23:00:00Z","labels":{"café":["café","café",exact,oversized,null]},"分類":"飲料"})).unwrap();
    let result=index.search(&serde_json::from_value(json!({"filters":{"分類":"飲料","@timestamp":{"gte":"2026-12-13"}},"facets":["labels.café.keyword"]})).unwrap()).unwrap();
    let counts = &result.facets["labels.café.keyword"];
    assert_eq!(counts.len(), 2);
    assert_eq!(counts["café"], 1);
    assert_eq!(counts[&exact], 1);
}
