use rustsearch_core::{Error, FieldType, FilterAggregation, Index, Metric, MetricKind, Search};
use serde_json::json;
use std::cell::Cell;

#[test]
fn filter_intersection_handles_sparse_deleted_rows_and_child_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(
        dir.path(),
        [
            ("tag".into(), FieldType::Keyword),
            ("n".into(), FieldType::Long),
        ]
        .into(),
    )
    .unwrap();
    index
        .bulk(
            (0..1024)
                .map(|id| {
                    let tag = if id % 5 == 0 { "yes" } else { "no" };
                    (id.to_string(), Some(json!({"tag":tag,"n":vec![1;64]})))
                })
                .collect(),
        )
        .unwrap();
    index.delete("10").unwrap();
    index.put("15", json!({"tag":"no","n":100})).unwrap();
    let mut request = Search {
        filter_aggregations: [(
            "chosen".into(),
            FilterAggregation {
                field: "tag".into(),
                value: "yes".into(),
                metrics: Default::default(),
            },
        )]
        .into(),
        size: 0,
        ..Default::default()
    };
    let checks = Cell::new(0);
    let count = index
        .search_checked(&request, &|| {
            checks.set(checks.get() + 1);
            false
        })
        .unwrap();
    assert_eq!(count.total, 1023);
    assert_eq!(count.metrics["chosen"], json!({"doc_count":203}));
    request
        .filter_aggregations
        .get_mut("chosen")
        .unwrap()
        .metrics
        .insert(
            "sum".into(),
            Metric {
                field: "n".into(),
                kind: MetricKind::Sum,
            },
        );
    // Abort after the count-only path's checks, during child metric work.
    let stop = checks.get() + 3;
    checks.set(0);
    let result = index.search_checked(&request, &|| {
        checks.set(checks.get() + 1);
        checks.get() >= stop
    });
    assert!(matches!(result, Err(Error::Cancelled)));
    let full = index.search(&request).unwrap();
    assert_eq!(
        full.metrics["chosen"],
        json!({"doc_count":203,"sum":{"value":12992}})
    );
}
