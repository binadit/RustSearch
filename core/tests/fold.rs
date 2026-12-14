use rustsearch_core::{FieldType, Index};
use serde_json::{Value, json};
use std::fs;

#[test]
fn keep_folded_schema_during_extension_and_reject_analyzer_or_marker_drift() {
    let dir = tempfile::tempdir().unwrap();
    let types = [
        ("name".to_owned(), FieldType::FoldedText),
        ("plain".to_owned(), FieldType::Text),
    ]
    .into();
    let index = Index::create(dir.path(), types).unwrap();
    let stage = tempfile::tempdir().unwrap();
    let mut next = index.schema().clone();
    next.insert("price".into(), FieldType::Long);
    assert_eq!(
        index.rebuild(stage.path(), next.clone()).unwrap().schema(),
        &next
    );
    next.insert("name".into(), FieldType::Text);
    assert!(index.rebuild(stage.path(), next).is_err());
    drop(index);

    let path = dir.path().join("meta.json");
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut altered = original.clone();
    altered["schema"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v["name"] != "_rs_fold_v1");
    assert_ne!(original, altered);
    fs::write(&path, altered.to_string()).unwrap();
    assert!(Index::open(dir.path()).is_err());
    let mut altered = original.clone();
    let name = altered["schema"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|f| f["name"] == "name")
        .unwrap();
    assert_eq!(name["options"]["indexing"]["tokenizer"], "rs_fold_v1");
    name["options"]["indexing"]["tokenizer"] = json!("unknown");
    fs::write(&path, altered.to_string()).unwrap();
    assert!(Index::open(dir.path()).is_err());
    fs::write(&path, original.to_string()).unwrap();
    assert_eq!(
        Index::open(dir.path()).unwrap().schema()["name"],
        FieldType::FoldedText
    );
}
