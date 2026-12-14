use rustsearch_core::{Cursor, Error, FieldType, Index, Search, Sort};
use serde_json::json;
use std::cell::Cell;

#[test]
fn cursor_crosses_the_offset_limit_and_can_stop_before_decoding_hits() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("n".into(), FieldType::Long)].into()).unwrap();
    for range in [0..5001, 5001..10004] {
        index
            .bulk(
                range
                    .map(|id| (format!("{id:05}"), Some(json!({"n":1}))))
                    .collect(),
            )
            .unwrap();
    }
    let mut request = Search {
        sort: Some(Sort {
            field: "n".into(),
            desc: false,
        }),
        cursor: Some(Cursor {
            after: Some((1, "09999".into())),
        }),
        size: 2,
        ..Default::default()
    };
    let checks = Cell::new(0);
    let stopped = index.search_checked(&request, &|| {
        checks.set(checks.get() + 1);
        checks.get() > 9
    });
    assert!(matches!(stopped, Err(Error::Cancelled)));
    for expected in [["10000", "10001"], ["10002", "10003"]] {
        let page = index.search_checked(&request, &|| false).unwrap();
        assert_eq!(page.total, 10004);
        assert_eq!(
            page.hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
            expected
        );
        request.cursor = Some(Cursor {
            after: page.hits.last().unwrap().sort.clone(),
        });
    }
    let end = index.search(&request).unwrap();
    assert!(end.hits.is_empty());
    assert_eq!(end.total, 10004);
}
