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

/// Stored terms never change by themselves. An engine upgrade that stems
/// differently would lose matches in every existing index without an error,
/// so it needs new analyzer versions instead of new results here.
#[test]
fn version_one_stems_never_change() {
    use rustsearch_core::analyze::{Analyzer, global};
    for (dutch, words) in [
        (
            true,
            "boom bom abdomen abdom gezelligheid gezell boeken boek",
        ),
        (
            false,
            "abdomen abdomen addedly ad aerologist aerologist boxes box",
        ),
    ] {
        let words: Vec<&str> = words.split(' ').collect();
        for pair in words.chunks(2) {
            let analyzer = if dutch {
                Analyzer::DutchV1
            } else {
                Analyzer::EnglishV1
            };
            let found = global(analyzer, pair[0]).unwrap();
            assert_eq!(found.tokens[0].token, pair[1], "{}", pair[0]);
        }
    }
}
