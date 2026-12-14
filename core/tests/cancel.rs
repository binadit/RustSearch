use rustsearch_core::{
    Boolean, Clause, Error, FieldType::*, Index, Metric, MetricKind, Search, Sort,
};
use serde_json::json;
use std::cell::Cell;

fn after(probes: &Cell<usize>, limit: usize) -> bool {
    probes.set(probes.get() + 1);
    probes.get() > limit
}

#[test]
fn stops_while_scanning_a_single_segment_and_keeps_index_usable() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("n".into(), Long)].into()).unwrap();
    index
        .bulk(
            (0..4096)
                .map(|id| (id.to_string(), Some(json!({"n":id}))))
                .collect(),
        )
        .unwrap();
    for sort in [
        None,
        Some(Sort {
            field: "n".into(),
            desc: true,
        }),
    ] {
        let q = Search {
            size: 0,
            sort,
            ..Default::default()
        };
        let probes = Cell::new(0);
        let full = index
            .search_checked(&q, &|| after(&probes, usize::MAX))
            .unwrap();
        assert_eq!(full.total, 4096);
        assert!(probes.get() >= 16);
        probes.set(0);
        let stopped = index.search_checked(&q, &|| after(&probes, 7));
        assert!(matches!(stopped, Err(Error::Cancelled)));
        assert_eq!(probes.get(), 8);
        assert_eq!(index.search(&q).unwrap().total, 4096);
    }
}

#[test]
fn score_order_deletions_filters_and_aggregations_match_the_standard_path() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(
        dir.path(),
        [
            ("text".into(), Text),
            ("k".into(), Keyword),
            ("n".into(), Long),
            ("d".into(), Double),
            ("at".into(), Date),
        ]
        .into(),
    )
    .unwrap();
    for batch in 0..3 {
        index.bulk((0..80).map(|id|(format!("{batch}-{id}"),Some(json!({"text":if id%3==0 {"red red shoe"} else {"blue shoe"},"k":if id%2==0 {"A"}else{"B"},"n":id,"d":id as f64/3.0,"at":"2026-04-04"})))).collect()).unwrap();
    }
    index.delete("0-0").unwrap();
    index.put("1-1", json!({"text":"shoe","k":"A"})).unwrap();
    for field in ["", "n", "d", "at", "k"] {
        let q = Search {
            boolean: Some(Boolean {
                must: vec![Clause::Match(vec!["text".into()], "shoe".into())],
                filter: vec![Clause::Condition("n".into(), json!({"gte":0}))],
                should: vec![Clause::Match(vec!["text".into()], "red".into())],
                ..Default::default()
            }),
            sort: (!field.is_empty()).then(|| Sort {
                field: field.into(),
                desc: true,
            }),
            from: 3,
            size: 67,
            facets: vec!["k".into()],
            metrics: [(
                "stats".into(),
                Metric {
                    field: "d".into(),
                    kind: MetricKind::Stats,
                },
            )]
            .into(),
            ..Default::default()
        };
        let expected = index.search(&q).unwrap();
        assert_eq!(expected.total, 238);
        let actual = index.search_checked(&q, &|| false).unwrap();
        assert_eq!(json!(actual), json!(expected));
    }
}

#[test]
fn large_arrays_can_stop_during_metric_and_facet_processing() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(
        dir.path(),
        [("n".into(), Long), ("k".into(), Keyword)].into(),
    )
    .unwrap();
    index
        .put("only", json!({"n":vec![1;16384],"k":vec!["a";16384]}))
        .unwrap();
    let metric = Search {
        metrics: [(
            "stats".into(),
            Metric {
                field: "n".into(),
                kind: MetricKind::Stats,
            },
        )]
        .into(),
        ..Default::default()
    };
    let facet = Search {
        facets: vec!["k".into()],
        ..Default::default()
    };
    let mut histogram = metric.clone();
    histogram.metrics.get_mut("stats").unwrap().kind = MetricKind::Histogram {
        interval: 1.0,
        min_doc_count: 0,
        extended_bounds: None,
    };
    for q in [metric, facet, histogram] {
        let probes = Cell::new(0);
        let result = index.search_checked(&q, &|| after(&probes, 30));
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(index.search_checked(&q, &|| false).unwrap().total, 1);
    }
}
