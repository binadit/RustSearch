use rustsearch_core::{FieldType, Index};
use serde_json::{Value, json};
use std::fs;

#[test]
fn language_markers_and_nested_slots_survive_extension_and_reject_drift() {
    let dir = tempfile::tempdir().unwrap();
    let types = [
        ("title".into(), FieldType::DutchText),
        ("summary".into(), FieldType::EnglishText),
        ("offers".into(), FieldType::Nested),
        ("offers.sku".into(), FieldType::Keyword),
    ]
    .into();
    let index = Index::create(dir.path(), types).unwrap();
    let mut next = index.schema().clone();
    next.insert("price".into(), FieldType::Long);
    let stage = tempfile::tempdir().unwrap();
    assert_eq!(
        index.rebuild(stage.path(), next.clone()).unwrap().schema(),
        &next
    );
    next.insert("title".into(), FieldType::EnglishText);
    assert!(index.rebuild(stage.path(), next).is_err());
    drop(index);
    let path = dir.path().join("meta.json");
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for marker in ["_rs_nl_stem_v1", "_rs_en_stem_v1"] {
        let mut changed = original.clone();
        changed["schema"]
            .as_array_mut()
            .unwrap()
            .retain(|v| v["name"] != marker);
        assert_ne!(original, changed);
        fs::write(&path, changed.to_string()).unwrap();
        assert!(Index::open(dir.path()).is_err());
    }
    let mut changed = original.clone();
    let entry = changed["schema"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|f| f["name"] == "title")
        .unwrap();
    entry["options"]["indexing"]["tokenizer"] = json!("rs_en_stem_v1");
    fs::write(&path, changed.to_string()).unwrap();
    assert!(Index::open(dir.path()).is_err());
    fs::write(&path, original.to_string()).unwrap();
    assert_eq!(
        Index::open(dir.path()).unwrap().schema()["title"],
        FieldType::DutchText
    );
}
