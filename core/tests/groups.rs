use rustsearch_core::{
    DateInterval, FieldType, GroupAggregation, GroupBy, Index, Metric, MetricKind, NumberRange,
    Search,
};
use serde_json::{Value, json};

fn index(dir: &std::path::Path) -> Index {
    let schema = [
        ("n".to_owned(), FieldType::Long),
        ("at".to_owned(), FieldType::Date),
        ("k".to_owned(), FieldType::Keyword),
    ];
    Index::create(dir, schema.into()).unwrap()
}

fn group(index: &Index, field: &str, by: GroupBy) -> Value {
    let count = Metric {
        field: "n".into(),
        kind: MetricKind::ValueCount,
    };
    let group = GroupAggregation {
        field: field.into(),
        by,
        metrics: [("m".to_owned(), count)].into(),
    };
    let request = Search {
        groups: [("g".to_owned(), group)].into(),
        ..Default::default()
    };
    index.search(&request).unwrap().metrics["g"]["buckets"].clone()
}

#[test]
fn long_values_are_compared_with_a_bound_without_rounding() {
    let dir = tempfile::tempdir().unwrap();
    let index = index(dir.path());
    for (id, n) in [9_999_999_999_999_999, 10_000_000_000_000_000, i64::MAX, -3]
        .into_iter()
        .enumerate()
    {
        index.put(&id.to_string(), json!({ "n": n })).unwrap();
    }
    let range = |from, to| NumberRange {
        key: "x".into(),
        from,
        to,
    };
    let ranges = vec![
        range(None, Some(-2.5)),
        range(None, Some(1e16)),
        range(Some(-2.5), Some(1e16)),
        range(Some(1e16), None),
        range(Some(1e16), Some(f64::MAX)),
    ];
    let found = group(&index, "n", GroupBy::Ranges(ranges));
    let counts: Vec<_> = (0..5).map(|at| found[at]["doc_count"].clone()).collect();
    assert_eq!(counts, [1, 2, 1, 2, 2]);
}

#[test]
fn a_bucket_can_start_before_the_first_possible_date() {
    let dir = tempfile::tempdir().unwrap();
    let index = index(dir.path());
    index
        .put("a", json!({"n": 1, "at": "1950-01-01T00:00:00Z"}))
        .unwrap();
    let steps = GroupBy::Histogram(MetricKind::DateHistogram {
        interval: DateInterval::FixedMillis(200_000 * 86_400_000),
        min_doc_count: 0,
    });
    let found = group(&index, "at", steps);
    assert_eq!(found[0]["doc_count"], 1);
    assert_eq!(found[0]["m"]["value"], 1);
}

#[test]
fn all_filters_and_listed_values_of_a_request_share_one_limit() {
    let dir = tempfile::tempdir().unwrap();
    let index = index(dir.path());
    let rows = (0..1500).map(|id| {
        let value = format!("{id}{}", "x".repeat(8000));
        (id.to_string(), Some(json!({ "k": value })))
    });
    for rows in rows.collect::<Vec<_>>().chunks(500) {
        index.bulk(rows.to_vec()).unwrap();
    }
    let missing = GroupAggregation {
        field: "n".into(),
        by: GroupBy::Missing,
        metrics: Default::default(),
    };
    let filters = |count: usize| Search {
        groups: (0..count)
            .map(|at| (at.to_string(), missing.clone()))
            .collect(),
        ..Default::default()
    };
    assert!(index.search(&filters(16)).is_ok());
    let named = (0..15).map(|at| (at.to_string(), Default::default()));
    let mut over = filters(2);
    over.groups.get_mut("0").unwrap().by = GroupBy::Filters(named.collect());
    assert!(index.search(&over).is_ok());
    over.groups.insert("2".into(), missing.clone());
    let refused = index.search(&over).unwrap_err().to_string();
    assert!(refused.contains("16 filters"), "{refused}");

    // One list of 12 MB fits, two do not, also when buckets hold them.
    let list = |values| Metric {
        field: "k".into(),
        kind: MetricKind::Cardinality { values },
    };
    let mut request = Search {
        metrics: [("a".to_owned(), list(true))].into(),
        ..Default::default()
    };
    let found = index.search(&request).unwrap().metrics;
    assert_eq!(found["a"]["value"], 1500);
    let mut group = missing;
    group.metrics = [("c".to_owned(), list(true))].into();
    request.groups = [("g".to_owned(), group)].into();
    let refused = index.search(&request).unwrap_err().to_string();
    assert!(refused.contains("narrow the query"), "{refused}");
}

#[test]
fn bounds_of_a_period_are_whole_milliseconds_of_a_storable_date() {
    let dir = tempfile::tempdir().unwrap();
    let index = index(dir.path());
    index
        .put("a", json!({"at": "1970-01-01T00:00:00Z"}))
        .unwrap();
    let search = |from, to| {
        let range = NumberRange {
            key: "x".into(),
            from,
            to,
        };
        let group = GroupAggregation {
            field: "at".into(),
            by: GroupBy::DateRanges(vec![range]),
            metrics: Default::default(),
        };
        index.search(&Search {
            groups: [("g".to_owned(), group)].into(),
            ..Default::default()
        })
    };
    let found = search(Some(0.0), Some(1.0)).unwrap().metrics["g"]["buckets"][0].clone();
    assert_eq!(found["doc_count"], 1);
    assert_eq!(found["to_as_string"], "1970-01-01T00:00:00.001Z");
    assert!(search(Some(0.5), None).is_err());
    assert!(search(None, Some(1e300)).is_err());
    let first = json!("1677-09-21T00:12:44Z");
    let period = NumberRange::period(None, Some(&first), None).unwrap();
    assert!(search(period.from, None).is_ok());
}
