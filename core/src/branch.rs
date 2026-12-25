//! Continue a copy of an index from its own committed files. Segment files
//! never change once written, so a second directory can hold hard links to
//! them and go its own way from there.
use super::{Error, Exact, Index, Result, Revision, deletes};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};
use tantivy::{Term, index::SegmentComponent};

impl Index {
    /// Link the committed state of the index in directory `from` into the
    /// new directory `to` and return its clock. Later writes to either one
    /// do not reach the other. Both must be on one file system.
    pub fn branch(&self, from: &Path, to: &Path) -> Result<Revision> {
        // No commit can start. A merge can still publish and remove files.
        let _writer = self.writer.lock().map_err(|_| Error::WriterUnavailable)?;
        for attempt in 0.. {
            fs::create_dir(to)?;
            match self.link(from, to) {
                Err(Error::Io(error))
                    if error.kind() == std::io::ErrorKind::NotFound && attempt < 5 =>
                {
                    fs::remove_dir_all(to)?;
                }
                result => return result,
            }
        }
        Err(Error::Corrupt)
    }

    fn link(&self, from: &Path, to: &Path) -> Result<Revision> {
        let metas = self.engine.load_metas()?;
        let payload = metas.payload.as_deref().ok_or(Error::Corrupt)?;
        let (clock, _) = deletes::decode(payload)?;
        // Sorted, so the same state always gives the same bytes.
        let mut managed: BTreeSet<PathBuf> = ["meta.json".into()].into();
        for segment in &metas.segments {
            for &component in SegmentComponent::iterator() {
                if component == SegmentComponent::Delete && !segment.has_deletes() {
                    continue;
                }
                let path = segment.relative_path(component);
                fs::hard_link(from.join(&path), to.join(&path))?;
                managed.insert(path);
            }
        }
        let managed = serde_json::to_vec(&managed).map_err(|_| Error::Corrupt)?;
        let metas = serde_json::to_vec(&metas).map_err(|_| Error::Corrupt)?;
        for (name, bytes) in [(".managed.json", managed), ("meta.json", metas)] {
            let mut file = File::create_new(to.join(name))?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        Ok(clock)
    }

    /// Bring a branch forward to a later clock of the same index. Keeps the
    /// documents that `keep` accepts, by ID, source, version and sequence
    /// number, and removes all others. Then `Exact::add` supplies what
    /// changed since. Discard the directory unless `Exact::finish` succeeds.
    pub fn advance(
        path: &Path,
        clock: Revision,
        mut keep: impl FnMut(&str, &[u8], u64, u64) -> bool,
    ) -> Result<Exact> {
        let mut index = Self::open(path)?;
        if index.term != clock.primary_term
            || index.next.load(Ordering::Relaxed) > clock.seq_no
            || clock.seq_no > i64::MAX as u64
        {
            return Err(Error::Corrupt);
        }
        let mut count = 0;
        let view = index.freeze()?;
        {
            let guard = index
                .writer
                .get_mut()
                .map_err(|_| Error::WriterUnavailable)?;
            let writer = guard.as_mut().ok_or(Error::WriterUnavailable)?;
            view.visit(|id, source, version, seq_no| {
                if keep(id, source, version, seq_no) {
                    count += 1;
                } else {
                    writer.inner.delete_term(Term::from_field_text(view.id, id));
                }
                Ok(())
            })?;
            writer.can_restore = false;
        }
        index.next.store(clock.seq_no, Ordering::Relaxed);
        Ok(Exact { index, count })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FieldType, verify::verify_segments};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::collections::HashSet;

    type Rows = BTreeMap<String, (Vec<u8>, u64, u64)>;

    fn rows(index: &Index) -> Rows {
        let mut rows = Rows::new();
        index
            .freeze()
            .unwrap()
            .visit(|id, source, version, seq_no| {
                let row = (source.to_vec(), version, seq_no);
                assert!(rows.insert(id.to_owned(), row).is_none());
                Ok(())
            })
            .unwrap();
        rows
    }

    fn write(index: &Index, changes: Vec<(String, Option<Value>)>) {
        let changes = changes.into_iter().map(|(id, value)| (id, value, None));
        index.write_changes(changes, false).unwrap();
    }

    #[test]
    fn a_branch_catches_up_and_leaves_its_origin_alone() {
        let root = tempfile::tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        let types: BTreeMap<_, _> = [
            ("n".to_owned(), FieldType::Long),
            ("t".to_owned(), FieldType::Text),
        ]
        .into();
        let behind = Index::create_with_term(at("behind"), types.clone(), 7).unwrap();
        let ahead = Index::create_with_term(at("ahead"), types, 7).unwrap();
        let doc = |n: u64| Some(json!({"n": n, "t": format!("word{}", n % 5)}));
        // Both follow the same batches, each with its own segments.
        for round in 0..12u64 {
            let batch: Vec<_> = (0..9)
                .map(|n| ((round * 5 + n * 3) % 40, round * 10 + n))
                .map(|(id, n)| (format!("d{id}"), (n % 7 != 0).then(|| doc(n)).flatten()))
                .collect();
            write(&behind, batch.clone());
            write(&ahead, batch);
        }
        let old = rows(&behind);
        assert_eq!(old, rows(&ahead));
        let base = behind.branch(&at("behind"), &at("copy")).unwrap();
        assert_eq!(base, behind.clock());
        verify_segments(&at("copy")).unwrap();
        // The leader goes on, and so does the member that branched.
        write(
            &ahead,
            (0..15)
                .map(|n| (format!("d{}", n * 2), doc(n + 900)))
                .collect(),
        );
        write(&ahead, vec![("d1".into(), None), ("new".into(), doc(1))]);
        write(&behind, vec![("d3".into(), None), ("own".into(), doc(2))]);
        let own = rows(&behind);
        let target = rows(&ahead);
        let live: HashSet<u64> = target.values().map(|row| row.2).collect();
        let view = ahead.freeze().unwrap();
        let mut kept = 0;
        let mut exact = Index::advance(&at("copy"), view.clock, |_, _, _, seq_no| {
            let keep = live.contains(&seq_no);
            kept += u64::from(keep);
            keep
        })
        .unwrap();
        assert!(kept > 0 && kept < target.len() as u64);
        for (id, (source, version, seq_no)) in &target {
            if *seq_no >= base.seq_no {
                let source = serde_json::from_slice(source).unwrap();
                exact.add(id, source, *version, *seq_no).unwrap();
            }
        }
        let copy = exact.finish(view.history.clone()).unwrap();
        assert_eq!(rows(&copy), target);
        assert_eq!(copy.clock(), ahead.clock());
        assert_eq!(copy.freeze().unwrap().history, view.history);
        // It goes on like the leader, also after a reopen and a merge.
        for index in [&copy, &ahead] {
            write(index, vec![("d1".into(), doc(5)), ("new".into(), None)]);
        }
        copy.close().unwrap();
        verify_segments(&at("copy")).unwrap();
        let copy = Index::open(at("copy")).unwrap();
        assert_eq!(rows(&copy), rows(&ahead));
        copy.close().unwrap();
        // Nothing of this reached the index it came from.
        assert_eq!(rows(&behind), own);
        behind.close().unwrap();
        verify_segments(&at("behind")).unwrap();
        assert_eq!(rows(&Index::open(at("behind")).unwrap()), own);
    }

    #[test]
    fn a_branch_refuses_another_term_and_an_earlier_clock() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let types = BTreeMap::from([("n".to_owned(), FieldType::Long)]);
        let index = Index::create_with_term(&from, types, 7).unwrap();
        write(&index, vec![("a".into(), Some(json!({"n": 1})))]);
        for (n, (seq_no, primary_term)) in [(0, 7), (1, 8)].into_iter().enumerate() {
            let to = root.path().join(n.to_string());
            index.branch(&from, &to).unwrap();
            let clock = Revision {
                seq_no,
                primary_term,
            };
            assert!(Index::advance(&to, clock, |_, _, _, _| true).is_err());
            // A place that is taken is left alone.
            assert!(index.branch(&from, &to).is_err());
            verify_segments(&to).unwrap();
        }
    }
}
