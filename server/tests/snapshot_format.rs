use rustsearch_server::restore_snapshot;
use serde_json::{Value, json};
use std::fs;

fn snapshot(rows: &[Value]) -> String {
    let mut data = String::new();
    for row in rows {
        data.push_str(&row.to_string());
        data.push('\n');
    }
    let crc = crc32fast::hash(data.as_bytes());
    format!("{data}{crc}\n")
}

#[test]
fn versioned_snapshots_require_valid_versions_and_one_history_per_index() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("input");
    let dst = tmp.path().join("output");
    let id = json!(["rs2-12345678901234567890"]);
    let schema = json!(["books",{"n":"long"},false]);
    let end = json!([null, {}]);
    let doc = json!([null,"a",{"n":1},5]);
    for body in [
        vec![doc.clone()],
        vec![schema.clone(), end.clone()],
        vec![end.clone(), end.clone()],
        vec![json!([null,"a",{"n":1}]), end.clone()],
        vec![json!([null,"a",{"n":1},-1]), end.clone()],
        vec![
            json!([null,"a",{"n":1},9223372036854775808u64]),
            end.clone(),
        ],
        vec![json!([null,{"gone":{}}])],
    ] {
        let mut rows = vec![id.clone(), schema.clone()];
        rows.extend(body);
        fs::write(&path, snapshot(&rows)).unwrap();
        assert!(restore_snapshot(&path, &dst).is_err());
        assert!(!dst.exists());
    }
    fs::write(&path, snapshot(&[id, schema, doc, end])).unwrap();
    restore_snapshot(&path, &dst).unwrap();
    let index = rustsearch_core::Index::open(dst.join("index-books")).unwrap();
    assert_eq!(index.get_revision("a").unwrap().unwrap().2, 5);
}
