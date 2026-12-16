//! Cursor paging for an explicit long sort followed by ascending document ID.
//! Keep only a page per segment and a page across segments, regardless of depth.
use super::{
    Cursor, Error, FieldType, Hit, Index, Result, Search, Sort, cancel::Cancellation, validate_id,
};
use std::{collections::BinaryHeap, ops::Bound};
use tantivy::{
    COLLECT_BLOCK_BUFFER_LEN, DocAddress, DocSet, Searcher, Term,
    query::{AllQuery, EnableScoring, Query, TermQuery},
    schema::IndexRecordOption,
};

pub(super) fn retain<T: Ord>(heap: &mut BinaryHeap<T>, item: T, limit: usize) {
    if heap.len() < limit {
        heap.push(item);
    } else if heap.peek().is_some_and(|last| item < *last) {
        heap.pop();
        heap.push(item);
    }
}

type Page = BinaryHeap<(i64, String, DocAddress)>;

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
        if (request.cursor.is_some() && request.from != 0)
            || self.field(&sort.field)?.1 != FieldType::Long
        {
            return Err(Error::Invalid(
                "cursor requires a long field and from=0".into(),
            ));
        }
        if let Some((_, id)) = &cursor.after {
            validate_id(id)?;
        }
        let (total, page) = Self::candidates(
            sort,
            cursor,
            if request.size == 0 {
                0
            } else {
                request.from + request.size
            },
            searcher,
            query,
            cancel,
            false,
        )?;
        let mut remaining = 16 * 1024 * 1024;
        let mut hits = Vec::with_capacity(page.len().saturating_sub(request.from));
        for (key, id, address) in page.into_sorted_vec().into_iter().skip(request.from) {
            cancel.check()?;
            let hit = self.cursor_hit(searcher, address, ordered(sort, key), id, &mut remaining)?;
            hits.push(hit);
        }
        Ok((total, hits))
    }

    /// Merge match-all pages for 1..16 physical indexes with distinct names.
    /// Each reader is pinned for the request, without a common commit boundary.
    /// Ties use ascending document ID and then ascending index name.
    pub fn multi_match_all<'a>(
        targets: &[(&'a str, &Self)],
        sort: &Sort,
        from: usize,
        size: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(usize, Vec<(&'a str, Hit)>)> {
        Self::merged(targets, sort, from, size, cancelled, false, None)
    }

    /// Match all generation readers with a mandatory, single UTC timestamp.
    /// Sort keys are epoch milliseconds with ties broken by ID and backing.
    pub fn stream_time_page<'a>(
        targets: &[(&'a str, &Self)],
        sort: &Sort,
        from: usize,
        size: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(usize, Vec<(&'a str, Hit)>)> {
        if sort.field != "@timestamp" {
            return Err(Error::Invalid("expected @timestamp".into()));
        }
        Self::merged(targets, sort, from, size, cancelled, true, None)
    }

    /// Match a single exact keyword value across all sorted readers. With
    /// timestamp sorting use the same stream contract as stream_time_page.
    pub fn multi_keyword_page<'a>(
        targets: &[(&'a str, &Self)],
        sort: &Sort,
        from: usize,
        size: usize,
        term: (&str, &str),
        timestamp: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(usize, Vec<(&'a str, Hit)>)> {
        if timestamp && sort.field != "@timestamp" {
            return Err(Error::Invalid("expected @timestamp".into()));
        }
        let (field, value) = term;
        if field.len() > 128
            || value.len() > crate::mapping::MAX_KEYWORD_BYTES
            || value.trim().is_empty()
        {
            return Err(Error::Invalid(
                "expected a non-blank keyword term of up to 8192 UTF-8 bytes".into(),
            ));
        }
        Self::merged(targets, sort, from, size, cancelled, timestamp, Some(term))
    }

    fn merged<'a>(
        targets: &[(&'a str, &Self)],
        sort: &Sort,
        from: usize,
        size: usize,
        cancelled: &dyn Fn() -> bool,
        timestamp: bool,
        term: Option<(&str, &str)>,
    ) -> Result<(usize, Vec<(&'a str, Hit)>)> {
        let cancel = Cancellation(Some(cancelled));
        cancel.check()?;
        let limit = from.saturating_add(size);
        if !(1..=16).contains(&targets.len()) || limit > 1000 {
            return Err(Error::Invalid(
                "expected 1 to 16 indexes and from + size <= 1000".into(),
            ));
        }
        // Resolve local field IDs independently before scanning any target.
        let mut terms = Vec::new();
        for (i, (name, index)) in targets.iter().enumerate() {
            cancel.check()?;
            if let Some((field, value)) = term {
                let (id, kind) = index.field(field)?;
                if kind != FieldType::Keyword {
                    return Err(Error::Invalid(
                        "term requires keyword mapping on every target".into(),
                    ));
                }
                terms.push(TermQuery::new(
                    Term::from_field_text(id, value),
                    IndexRecordOption::Basic,
                ));
            }
            if name.is_empty()
                || targets[..i].iter().any(|(other, _)| other == name)
                || index.field(&sort.field)?.1
                    != if timestamp {
                        FieldType::Date
                    } else {
                        FieldType::Long
                    }
            {
                return Err(Error::Invalid(
                    "expected distinct indexes with the same sort field type".into(),
                ));
            }
        }
        let readers: Vec<_> = targets
            .iter()
            .map(|(_, index)| index.reader.searcher())
            .collect();
        let mut total = 0usize;
        let mut page = BinaryHeap::new();
        // Keep document addresses until the global window is known. Discarded
        // candidates never consume the shared page source budget.
        let k = if size == 0 { 0 } else { limit };
        for (i, reader) in readers.iter().enumerate() {
            cancel.check()?;
            let query: &dyn Query = if term.is_some() {
                terms.get(i).ok_or(Error::Corrupt)?
            } else {
                &AllQuery
            };
            let (count, local) = Self::candidates(
                sort,
                &Cursor::default(),
                k,
                reader,
                query,
                cancel,
                timestamp,
            )?;
            total = total.checked_add(count).ok_or(Error::Corrupt)?;
            for (key, id, addr) in local {
                retain(&mut page, (key, id, targets[i].0, i, addr), k);
            }
        }
        let mut hits = Vec::with_capacity(size);
        let mut remaining = 16 * 1024 * 1024;
        for (key, id, name, i, addr) in page.into_sorted_vec().into_iter().skip(from) {
            cancel.check()?;
            let hit = targets[i].1.cursor_hit(
                &readers[i],
                addr,
                ordered(sort, key),
                id,
                &mut remaining,
            )?;
            hits.push((name, hit));
        }
        cancel.check()?;
        Ok((total, hits))
    }

    pub(super) fn cursor_hit(
        &self,
        reader: &Searcher,
        addr: DocAddress,
        key: i64,
        id: String,
        remaining: &mut usize,
    ) -> Result<Hit> {
        let mut hit = self.hit(reader, addr, 0., Some(remaining))?;
        if hit.id != id {
            return Err(Error::Corrupt);
        }
        hit.sort = Some((key, id));
        Ok(hit)
    }
    fn candidates(
        sort: &Sort,
        cursor: &Cursor,
        size: usize,
        searcher: &Searcher,
        query: &dyn Query,
        cancel: Cancellation<'_>,
        timestamp: bool,
    ) -> Result<(usize, Page)> {
        let order = |value| ordered(sort, value);
        let weight = query.weight(EnableScoring::disabled_from_searcher(searcher))?;
        let mut total = 0;
        let mut page = BinaryHeap::new();

        for (segment, reader) in searcher.segment_readers().iter().enumerate() {
            cancel.check()?;
            if reader.num_docs() == 0 {
                continue;
            }
            let mut scorer = weight.scorer(reader, 1.0)?;
            let alive = reader.alive_bitset();
            let ids = reader.fast_fields().str("_id")?.ok_or(Error::Corrupt)?;
            let (values, dates) = if timestamp {
                let dates = reader.fast_fields().date("@timestamp")?;
                if dates.get_cardinality() != tantivy::columnar::Cardinality::Full
                    || dates.num_docs() != reader.num_docs()
                {
                    return Err(Error::Corrupt);
                }
                (None, Some(dates))
            } else {
                (reader.fast_fields().column_opt::<i64>(&sort.field)?, None)
            };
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
                    if let Some(column) = &dates {
                        key = order(
                            column
                                .first(doc)
                                .ok_or(Error::Corrupt)?
                                .into_timestamp_nanos()
                                .div_euclid(1_000_000),
                        );
                    } else if let Some(column) = &values {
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

        Ok((total, page))
    }
}

// Bitwise inversion reverses the signed range without overflow. Missing
// values share the maximum sort key with MAX ascending and MIN descending.
pub(super) fn ordered(sort: &Sort, value: i64) -> i64 {
    if sort.desc { !value } else { value }
}
