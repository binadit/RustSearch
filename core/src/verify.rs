//! Offline, read-only segment verification for a trusted, stationary index.
use crate::{Error, Result};
use serde::Serialize;
use std::{collections::HashSet, path::Path};
use tantivy::index::SegmentComponent;

#[derive(Debug, Serialize)]
pub struct Verification {
    pub segments: usize,
    pub files: u64,
    pub bytes: u64,
}

/// Check the active generation only. The caller must prevent all concurrent
/// modifications, including direct writes outside the server's catalog lock.
pub fn verify_segments(dir: &Path) -> Result<Verification> {
    if !dir.symlink_metadata()?.is_dir() {
        return Err(Error::Corrupt);
    }
    for name in ["meta.json", ".managed.json"] {
        let info = dir.join(name).symlink_metadata()?;
        if !info.is_file() || !(1..=16 * 1024 * 1024).contains(&info.len()) {
            return Err(Error::Corrupt);
        }
    }
    // Never use the RustSearch writer, a search reader or garbage collection.
    let index = tantivy::Index::open_in_dir(dir).map_err(|_| Error::Corrupt)?;
    let directory = index.directory();
    let managed = directory.list_managed_files();
    if !managed.contains(Path::new("meta.json")) {
        return Err(Error::Corrupt);
    }
    let metadata = index.load_metas().map_err(|_| Error::Corrupt)?;
    if let Some(payload) = metadata.payload {
        crate::deletes::decode(&payload)?;
    }
    let segments = metadata.segments;
    let mut ids = HashSet::new();
    let mut report = Verification {
        segments: segments.len(),
        files: 0,
        bytes: 0,
    };
    for segment in segments {
        if !ids.insert(segment.id()) || segment.num_deleted_docs() > segment.max_doc() {
            return Err(Error::Corrupt);
        }
        // Index::validate_checksum only visits the intersection with the
        // manifest. Derive required names from committed segment IDs instead.
        for &component in SegmentComponent::iterator() {
            if component == SegmentComponent::Delete && !segment.has_deletes() {
                continue;
            }
            let path = segment.relative_path(component);
            let info = dir.join(&path).symlink_metadata()?;
            // The footer ends in two u32s. Reject short files before decoding.
            if !managed.contains(&path)
                || !info.is_file()
                || info.len() < 8
                || !directory
                    .validate_checksum(&path)
                    .map_err(|_| Error::Corrupt)?
            {
                return Err(Error::Corrupt);
            }
            report.bytes = report.bytes.checked_add(info.len()).ok_or(Error::Corrupt)?;
            report.files += 1;
        }
    }
    Ok(report)
}

#[test]
fn commit_payload_checked_without_rewriting_stationary_metadata() {
    use crate::{FieldType, Index};
    use serde_json::{Value, json};
    use std::fs;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let index = Index::create(dir, [("qty".to_owned(), FieldType::Long)].into()).unwrap();
    index.close().unwrap();
    let path = dir.join("meta.json");
    let mut meta: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(meta["payload"].is_null());
    verify_segments(dir).unwrap();
    let legacy = Index::open(dir).unwrap();
    legacy.put("a", json!({"qty":10})).unwrap();
    legacy.close().unwrap();
    meta = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(verify_segments(dir).unwrap().segments, 1);
    for invalid in [
        json!({"seq_no":1,"primary_term":0}),
        json!({"seq_no":1,"primary_term":1,"deleted":{"b":{"version":0,"expires_ms":0}}}),
    ] {
        meta["payload"] = Value::String(invalid.to_string());
        let bytes = serde_json::to_vec(&meta).unwrap();
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(verify_segments(dir), Err(Error::Corrupt)));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(matches!(Index::open(dir), Err(Error::Corrupt)));
    }
}
