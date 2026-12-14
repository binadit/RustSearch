//! Cursor paging for an explicit long sort followed by ascending document ID.
//! Keep only a page per segment and a page across segments, regardless of depth.
use super::{
    Cursor, Error, FieldType, Hit, Index, Result, Search, cancel::Cancellation, validate_id,
};
use std::{collections::BinaryHeap, ops::Bound};
use tantivy::{
    COLLECT_BLOCK_BUFFER_LEN, DocAddress, DocSet, Searcher,
    query::{EnableScoring, Query},
};

fn retain<T: Ord>(heap: &mut BinaryHeap<T>, item: T, limit: usize) {
    if heap.len() < limit {
        heap.push(item);
    } else if heap.peek().is_some_and(|last| item < *last) {
        heap.pop();
        heap.push(item);
    }
}

impl Index {
    pub(super) fn cursor_page(
        &self,
        request: &Search,
        cursor: &Cursor,
        searcher: &Searcher,
        query: &dyn Query,
        cancel: Cancellation<'_>,
    ) -> Result<(usize, Vec<Hit>)> {
        let sort = request
            .sort
            .as_ref()
            .ok_or_else(|| Error::Invalid("cursor requires a sort field".into()))?;
        if request.from != 0 || self.field(&sort.field)?.1 != FieldType::Long {
            return Err(Error::Invalid(
                "cursor requires a long field and from=0".into(),
            ));
        }
        if let Some((_, id)) = &cursor.after {
            validate_id(id)?;
        }
        // Bitwise inversion reverses the complete signed range without overflow.
        // MIN in descending order thus shares the MAX key used for absent values.
        let order = |value: i64| if sort.desc { !value } else { value };
        let weight = query.weight(EnableScoring::disabled_from_searcher(searcher))?;
        let mut total = 0;
        let mut page = BinaryHeap::new();
        let size = request.size;
        for (segment, reader) in searcher.segment_readers().iter().enumerate() {
            cancel.check()?;
            if reader.num_docs() == 0 {
                continue;
            }
            let mut scorer = weight.scorer(reader, 1.0)?;
            let alive = reader.alive_bitset();
            let ids = reader.fast_fields().str("_id")?.ok_or(Error::Corrupt)?;
            let values = reader.fast_fields().column_opt::<i64>(&sort.field)?;
            // Translate the exclusive ID boundary once per segment. The cursor
            // may come from another segment or an already deleted document.
            let boundary = if let Some((key, id)) = &cursor.after {
                let (bound, _) = ids
                    .dictionary()
                    .term_bounds_to_ord(Bound::Excluded(id.as_bytes()), Bound::Unbounded)?;
                let start = match bound {
                    Bound::Included(ord) => ord,
                    Bound::Excluded(ord) => ord.saturating_add(1),
                    Bound::Unbounded => return Err(Error::Corrupt),
                };
                Some((order(*key), start))
            } else {
                None
            };
            let mut local = BinaryHeap::new();
            let mut block = [0; COLLECT_BLOCK_BUFFER_LEN];
            loop {
                cancel.check()?;
                let count = scorer.fill_buffer(&mut block);
                for &doc in &block[..count] {
                    if alive.is_some_and(|bits| !bits.is_alive(doc)) {
                        continue;
                    }
                    total += 1;
                    if size == 0 {
                        continue;
                    }
                    let mut key = i64::MAX;
                    if let Some(column) = &values {
                        for (i, value) in column.values_for_doc(doc).enumerate() {
                            if i != 0 && i.is_multiple_of(256) {
                                cancel.check()?;
                            }
                            key = key.min(order(value));
                        }
                    }
                    let ord = ids.ords().first(doc).ok_or(Error::Corrupt)?;
                    if boundary.is_none_or(|start| (key, ord) >= start) {
                        retain(&mut local, (key, ord, doc), size);
                    }
                }
                if count < block.len() {
                    break;
                }
            }
            // Only page candidates need to decode IDs for cross-segment ordering.
            for (key, ord, doc) in local {
                cancel.check()?;
                let mut id = String::new();
                if !ids.ord_to_str(ord, &mut id)? {
                    return Err(Error::Corrupt);
                }
                retain(
                    &mut page,
                    (key, id, DocAddress::new(segment as u32, doc)),
                    size,
                );
            }
        }
        let mut remaining = 16 * 1024 * 1024;
        let mut hits = Vec::with_capacity(page.len());
        for (key, id, address) in page.into_sorted_vec() {
            cancel.check()?;
            let mut hit = self.hit(searcher, address, 0., Some(&mut remaining))?;
            if hit.id != id {
                return Err(Error::Corrupt);
            }
            hit.sort = Some((order(key), id));
            hits.push(hit);
        }
        Ok((total, hits))
    }
}
