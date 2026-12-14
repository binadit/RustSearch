use rustsearch_core::{Error, FieldType, Index, Sort};
use serde_json::json;

#[test]
fn shared_page_budget_counts_winners_only_and_scans_are_cancellable() {
    let root = tempfile::tempdir().unwrap();
    let make = |name: &str| {
        let idx = Index::create(
            root.path().join(name),
            [("n".into(), FieldType::Long), ("s".into(), FieldType::Text)].into(),
        )
        .unwrap();
        let source = json!({"n":1,"s":".".repeat(1024*1024)});
        idx.bulk(
            (0..9)
                .map(|id| (format!("{id}"), Some(source.clone())))
                .collect(),
        )
        .unwrap();
        idx
    };
    let first = make("a");
    let second = make("b");
    let targets = [("a", &first), ("b", &second)];
    let sort = Sort {
        field: "n".into(),
        desc: false,
    };
    assert!(matches!(
        Index::multi_match_all(&targets, &sort, 0, 10, &|| true),
        Err(Error::Cancelled)
    ));
    let (total, hits) = Index::multi_match_all(&targets, &sort, 16, 2, &|| false).unwrap();
    assert_eq!(total, 18);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].0, "a");
    assert_eq!(hits[1].0, "b");
    assert!(
        matches!(Index::multi_match_all(&targets,&sort,0,17,&||false),Err(Error::Invalid(reason)) if reason.contains("16 MiB"))
    );
}
