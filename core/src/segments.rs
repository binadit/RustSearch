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
    /// Rewrite all committed segments as one without deleted rows. Documents,
    /// versions and revisions stay the same. Writes wait until it is done and
    /// a started merge runs to its end. Returns false when merges that were
    /// already running in the background did not finish within `patience`.
    pub fn force_merge(
        &self,
        patience: std::time::Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool> {
        let deadline = std::time::Instant::now() + patience;
        let mut guard = self.writer.lock().map_err(|_| Error::WriterUnavailable)?;
        let writer = guard.as_mut().ok_or(Error::WriterUnavailable)?;
        loop {
            Cancellation(Some(cancelled)).check()?;
            let segments = self.engine.searchable_segment_metas()?;
            let done = match segments.as_slice() {
                [] => true,
                [one] => one.num_deleted_docs() == 0,
                _ => false,
            };
            if done {
                self.reader.reload()?;
                return Ok(true);
            }
            let ids: Vec<_> = segments.iter().map(|segment| segment.id()).collect();
            // A segment in a background merge cannot be claimed. Its merge
            // ends by itself, and no commit can add a segment meanwhile.
            if let Err(error) = writer.inner.merge(&ids).wait() {
                let current = self.engine.searchable_segment_ids()?;
                let claimed = matches!(error, tantivy::TantivyError::InvalidArgument(_));
                if !claimed && current == ids {
                    return Err(error.into());
                }
                if std::time::Instant::now() >= deadline {
                    return Ok(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }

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
