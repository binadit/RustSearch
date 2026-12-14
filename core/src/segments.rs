//! Searchable segments from a single live reader, independent of the latest disk manifest.
use super::{Error, Index, Result, cancel::Cancellation};

#[derive(Debug)]
pub struct SegmentStats {
    pub id: String,
    pub num_docs: u32,
    pub deleted_docs: u32,
    /// Logical Tantivy component usage, not filesystem allocation.
    pub size_in_bytes: u64,
}

impl Index {
    /// At most 128 segment summaries, without retrieving document sources.
    pub fn segment_stats(&self, cancelled: &dyn Fn() -> bool) -> Result<Vec<SegmentStats>> {
        let cancel = Cancellation(Some(cancelled));
        cancel.check()?;
        let searcher = self.reader.searcher();
        summarize(searcher.segment_readers(), cancel)
    }
}

fn summarize(
    segments: &[tantivy::SegmentReader],
    cancel: Cancellation<'_>,
) -> Result<Vec<SegmentStats>> {
    if segments.len() > 128 {
        return Err(Error::Invalid(
            "segment inventory exceeds 128 segments for one reader".into(),
        ));
    }
    let mut rows = Vec::with_capacity(segments.len());
    for segment in segments {
        cancel.check()?;
        rows.push(SegmentStats {
            id: segment.segment_id().uuid_string(),
            num_docs: segment.num_docs(),
            deleted_docs: segment.num_deleted_docs(),
            size_in_bytes: segment.space_usage()?.total().get_bytes(),
        });
    }
    cancel.check()?;
    Ok(rows)
}

#[test]
fn segment_summary_aborts_even_after_collecting_one_segment() {
    use std::{cell::Cell, collections::BTreeMap};
    let temp = tempfile::tempdir().unwrap();
    let index = Index::create(
        temp.path(),
        BTreeMap::from([("rank".into(), super::FieldType::Long)]),
    )
    .unwrap();
    index.put("a", serde_json::json!({"rank":1})).unwrap();
    let checks = Cell::new(0);
    assert!(matches!(
        index.segment_stats(&|| {
            checks.set(checks.get() + 1);
            checks.get() == 3
        }),
        Err(Error::Cancelled)
    ));
    let rows = index.segment_stats(&|| false).unwrap();
    assert_eq!(rows.len(), 1);
    let searcher = index.reader.searcher();
    let segment = &searcher.segment_readers()[0];
    assert_eq!(segment.segment_id().uuid_string(), rows[0].id);
    let many = vec![segment.clone(); 129];
    assert!(matches!(
        summarize(&many, Cancellation(None)),
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        summarize(&many[..128], Cancellation(None)).unwrap().len(),
        128
    );
    assert_eq!(
        segment.space_usage().unwrap().total().get_bytes(),
        rows[0].size_in_bytes
    );
}
