use rustsearch_core::{
    DateInterval, FieldType, GroupAggregation, GroupBy, Index, Metric, MetricKind, NumberRange,
    Search,
};
use serde_json::{Value, json};

fn index(dir: &std::path::Path) -> Index {
    let schema = [
        ("n".to_owned(), FieldType::Long),
        ("at".to_owned(), FieldType::Date),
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
