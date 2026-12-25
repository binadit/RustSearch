//! Bounded match-all export. Only the opening scan holds a Tantivy reader.
use super::{
    Cursor, Error, FieldType, Hit, Index, Result, SearchResult, Sort, cancel::Cancellation,
    validate_id,
};
use tantivy::{
    DocAddress, Searcher, TantivyDocument,
    schema::{Field, Value as _},
};

pub struct Capture {
    reader: Searcher,
    fields: Vec<String>,
    id: Field,
    source: Field,
}

struct Row {
    id: Box<str>,
    source: Box<[u8]>,
}

pub struct Snapshot {
    rows: Vec<Row>,
    fields: Vec<String>,
    // Consecutive pairs of (minimum, maximum) for every row and sortable field.
    keys: Vec<(i64, i64)>,
}

impl Index {
    /// Capture the reader and field identities together under the generation lock.
    pub fn pit_capture(&self) -> Capture {
        Capture {
            reader: self.reader.searcher(),
            fields: self
                .types
                .iter()
                .filter(|(k, t)| **t == FieldType::Long && !self.nested.contains_key(*k))
                .map(|(k, _)| k.clone())
                .collect(),
            id: self.id,
            source: self.source,
        }
    }
}

impl Capture {
    /// The caller can release all catalog locks before reading any document.
    pub fn freeze(self, cancelled: &dyn Fn() -> bool) -> Result<Snapshot> {
        let check = Cancellation(Some(cancelled));
        check.check()?;
        if self.fields.is_empty() {
            return Err(Error::Invalid("PIT requires a sortable long field".into()));
        }
        let n = self.reader.num_docs();
        if n > 20_000
            || n as usize * self.fields.len() > 65536
            || self.reader.segment_readers().len() > 256
        {
            return Err(Error::Invalid(
                "PIT exceeds 20000 documents, 65536 long keys or 256 segments".into(),
            ));
        }
        let mut rows = Vec::with_capacity(n as usize);
        let mut keys = Vec::with_capacity(n as usize * self.fields.len());
        let mut remaining = 8 * 1024 * 1024usize;
        for (segment, reader) in self.reader.segment_readers().iter().enumerate() {
            check.check()?;
            if reader.num_docs() == 0 {
                continue;
            }
            let columns = self
                .fields
                .iter()
                .map(|name| reader.fast_fields().column_opt::<i64>(name))
                .collect::<tantivy::Result<Vec<_>>>()?;
            for doc_id in reader.doc_ids_alive() {
                check.check()?;
                let doc: TantivyDocument =
                    self.reader.doc(DocAddress::new(segment as u32, doc_id))?;
                let id = doc
                    .get_first(self.id)
                    .and_then(|v| v.as_str())
                    .ok_or(Error::Corrupt)?;
                let source = doc
                    .get_first(self.source)
                    .and_then(|v| v.as_bytes())
                    .ok_or(Error::Corrupt)?;
                validate_id(id)?;
                if source.len() > 65536 {
                    return Err(Error::Invalid("PIT document exceeds 64 KiB".into()));
                }
                remaining = remaining
                    .checked_sub(id.len() + source.len())
                    .ok_or_else(|| Error::Invalid("PIT sources and IDs exceed 8 MiB".into()))?;
                for column in &columns {
                    let mut pair = (i64::MAX, i64::MIN);
                    if let Some(column) = column {
                        for (i, key) in column.values_for_doc(doc_id).enumerate() {
                            if i != 0 && i.is_multiple_of(256) {
                                check.check()?;
                            }
                            pair = (pair.0.min(key), pair.1.max(key));
                        }
                    }
                    keys.push(pair);
                }
                rows.push(Row {
                    id: id.into(),
                    source: source.into(),
                });
            }
        }
        check.check()?;
        Ok(Snapshot {
            rows,
            fields: self.fields,
            keys,
        })
    }
}

impl Snapshot {
    pub fn page(
        &self,
        sort: &Sort,
        cursor: &Cursor,
        size: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<SearchResult> {
        let check = Cancellation(Some(cancelled));
        check.check()?;
        let column = self
            .fields
            .iter()
            .position(|k| k == &sort.field)
            .ok_or_else(|| Error::Invalid("expected a long field in the PIT mapping".into()))?;
        if size > 10000 {
            return Err(Error::Invalid("maximum page size 10000".into()));
        }
        if let Some((_, id)) = &cursor.after {
            validate_id(id)?;
        }
        let order = |k: i64| if sort.desc { !k } else { k };
        let boundary = cursor
            .after
            .as_ref()
            .map(|(k, id)| (order(*k), id.as_str()));
        let mut page = Vec::with_capacity(self.rows.len());
        for (i, row) in self.rows.iter().enumerate() {
            if i.is_multiple_of(256) {
                check.check()?;
            }
            let (low, high) = self.keys[i * self.fields.len() + column];
            let key = order(if sort.desc { high } else { low });
            if boundary.is_none_or(|after| (key, row.id.as_ref()) > after) {
                page.push((key, row.id.as_ref(), i));
            }
        }
        page.sort_unstable();
        check.check()?;
        let mut remaining = 1024 * 1024usize;
        let mut hits = Vec::with_capacity(page.len().min(size));
        for (key, id, i) in page.into_iter().take(size) {
            check.check()?;
            let source = &self.rows[i].source;
            remaining = remaining
                .checked_sub(source.len() + id.len())
                .ok_or_else(|| {
                    Error::Invalid("PIT page exceeds 1 MiB, request fewer hits".into())
                })?;
            hits.push(Hit {
                id: id.into(),
                source: serde_json::from_slice(source).map_err(|_| Error::Corrupt)?,
                sort: Some((order(key), id.into())),
                sort_value: None,
                collapse_key: None,
                members: None,
                // A frozen view does not keep them.
                stored: (0, None),
                score: 0.,
            });
        }
        check.check()?;
        Ok(SearchResult {
            hits,
            total: self.rows.len(),
            facets: Default::default(),
            variant_facets: Default::default(),
            distinct_values: Default::default(),
            metrics: Default::default(),
        })
    }
}
