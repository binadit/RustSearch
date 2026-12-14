use rustsearch_core::{Error, FieldType, Index};
use serde_json::json;
use std::cell::Cell;

#[test]
fn bounded_candidates_dictionary_and_cooperative_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create(dir.path(), [("label".into(), FieldType::Text)].into()).unwrap();
    // Every suffix differs in exactly two positions.
    let neighbors = (0u8..129)
        .map(|id| {
            format!(
                "car{}{}",
                (b'a' + id / 16) as char,
                (b'a' + id % 16) as char
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    index.put("n", json!({"label":neighbors})).unwrap();
    assert!(
        matches!(index.suggest_term("label","carzz",5,2,1,&||false),Err(Error::Invalid(reason)) if reason.contains("128 candidates"))
    );
    let labels = (0..4100)
        .map(|i| format!("brazil{i:04}"))
        .collect::<Vec<_>>()
        .join(" ");
    index.put("d", json!({"label":labels})).unwrap();
    let checks = Cell::new(0);
    let cancelled = index.suggest_term("label", "braille", 5, 1, 1, &|| {
        checks.set(checks.get() + 1);
        checks.get() > 12
    });
    assert!(matches!(cancelled, Err(Error::Cancelled)));
    assert!(
        matches!(index.suggest_term("label","braille",5,1,1,&||false),Err(Error::Invalid(reason)) if reason.contains("4096 term visits"))
    );
    // A known live word bypasses dictionary expansion.
    assert!(
        index
            .suggest_term("label", "brazil0020", 5, 1, 1, &|| false)
            .unwrap()
            .options
            .is_empty()
    );
}
