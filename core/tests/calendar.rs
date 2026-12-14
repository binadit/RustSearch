use rustsearch_core::{DateInterval, Error, FieldType, Index, Metric, MetricKind, Search};
use serde_json::json;
use std::cell::Cell;

fn request(interval: DateInterval) -> Search {
    Search {
        size: 0,
        metrics: [(
            "when".into(),
            Metric {
                field: "at".into(),
                kind: MetricKind::DateHistogram {
                    interval,
                    min_doc_count: 0,
                },
            },
        )]
        .into(),
        ..Default::default()
    }
}

#[test]
fn signed_nanosecond_limits_and_utc_rounding() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("at".into(), FieldType::Date)].into()).unwrap();
    index
        .put(
            "n",
            json!({"at":["1969-12-31T23:59:59.999999999Z","1970-01-01T00:00:01.022Z"]}),
        )
        .unwrap();
    let ms = request(DateInterval::FixedMillis(1));
    let out = index.search(&ms).unwrap();
    let bins = out.metrics["when"]["buckets"].as_array().unwrap();
    assert_eq!(bins.len(), 1024);
    assert_eq!(bins[0]["key"], -1);
    assert_eq!(bins[1023]["key"], 1022);
    index
        .put("edge", json!({"at":"1970-01-01T00:00:01.023Z"}))
        .unwrap();
    assert!(matches!(index.search(&ms), Err(Error::Invalid(_))));
    index
        .put(
            "edges",
            json!({"at":["1677-09-21T00:12:43.145224192Z","2262-04-11T23:47:16.854775807Z"]}),
        )
        .unwrap();
    let out = index.search(&request(DateInterval::Year)).unwrap();
    let years = out.metrics["when"]["buckets"].as_array().unwrap();
    assert_eq!(
        years.first().unwrap()["key_as_string"],
        "1677-01-01T00:00:00.000Z"
    );
    assert_eq!(
        years.last().unwrap()["key_as_string"],
        "2262-01-01T00:00:00.000Z"
    );
}

#[test]
fn repeated_dates_can_be_cancelled_mid_document() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("at".into(), FieldType::Date)].into()).unwrap();
    index
        .put("a", json!({"at":vec!["2024-01-01";16_384]}))
        .unwrap();
    let query = request(DateInterval::Month);
    let polls = Cell::new(0);
    let stopped = index.search_checked(&query, &|| {
        polls.set(polls.get() + 1);
        polls.get() >= 32
    });
    assert!(matches!(stopped, Err(Error::Cancelled)));
    assert_eq!(
        index.search(&query).unwrap().metrics["when"]["buckets"][0]["doc_count"],
        1
    );
    for width in [0, -1, i64::MAX] {
        assert!(matches!(
            index.search(&request(DateInterval::FixedMillis(width))),
            Err(Error::Invalid(_))
        ));
    }
}
