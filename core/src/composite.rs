//! Ascending keyword pages, using the same reader and document set as hits.
use super::{
    BTreeMap, Error, FieldType, Index, Result, Search, Value, cancel::Cancellation,
    mapping::MAX_KEYWORD_BYTES,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tantivy::{DocAddress, Searcher};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Composite {
    pub name: String,
    pub source: String,
    pub field: String,
    pub size: usize,
    pub after: Option<String>,
}

impl Composite {
    pub(super) fn validate(&self, index: &Index, request: &Search) -> Result<()> {
        if request.uses_candidates()
            || request.distinct_by.is_some()
            || request.cardinality.is_some()
            || !request.metrics.is_empty()
            || !request.facets.is_empty()
            || !request.filter_aggregations.is_empty()
            || !request.groups.is_empty()
        {
            return Err(Error::Invalid(
                "composite needs one standalone aggregation and an exact query".into(),
            ));
        }
        if self.name.trim().is_empty()
            || self.name.len() > 128 + "composite#".len()
            || self.source.trim().is_empty()
            || self.source.len() > 128
            || self.field.len() > 128
            || index.field(&self.field)?.1 != FieldType::Keyword
            || !(1..=1000).contains(&self.size)
            || self
                .after
                .as_ref()
                .is_some_and(|s| s.len() > MAX_KEYWORD_BYTES)
        {
            return Err(Error::Invalid("expected a single named keyword source, size 1 to 1000 and an optional keyword cursor".into()));
        }
        Ok(())
    }

    pub(super) fn collect(
        &self,
        searcher: &Searcher,
        addresses: &[DocAddress],
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<Value> {
        let mut page = BTreeMap::<String, (u64, DocAddress)>::new();
        let mut key = String::new();
        for docs in addresses.chunk_by(|a, b| a.segment_ord == b.segment_ord) {
            cancel.check()?;
            let fast = searcher.segment_reader(docs[0].segment_ord).fast_fields();
            let Some(column) = fast.str(&self.field)? else {
                continue;
            };
            for &doc in docs {
                cancel.check()?;
                for ordinal in column.term_ords(doc.doc_id) {
                    cancel.check()?;
                    key.clear();
                    if !column.ord_to_str(ordinal, &mut key)? || key.len() > MAX_KEYWORD_BYTES {
                        return Err(Error::Corrupt);
                    }
                    *remaining = remaining.checked_sub(128 + key.len()).ok_or_else(|| {
                        Error::Invalid("too many composite values, narrow the query".into())
                    })?;
                    if self.after.as_ref().is_some_and(|after| &key <= after) {
                        continue;
                    }
                    // All values of a document are contiguous. Deduplicate even
                    // non-adjacent occurrences without a per-document hash set.
                    if let Some((count, last)) = page.get_mut(&key) {
                        if *last != doc {
                            *count += 1;
                            *last = doc;
                        }
                        continue;
                    }
                    // Once full, the largest retained key can only decrease.
                    // An evicted key can never be needed again on this page.
                    if page.len() == self.size {
                        if page.last_key_value().is_some_and(|(last, _)| &key > last) {
                            continue;
                        }
                        page.pop_last();
                    }
                    page.insert(key.clone(), (1, doc));
                }
            }
        }
        self.output(page, cancel)
    }

    fn output(
        &self,
        page: BTreeMap<String, (u64, DocAddress)>,
        cancel: Cancellation<'_>,
    ) -> Result<Value> {
        let mut output = json!({"buckets":[]});
        if let Some((key, _)) = page.last_key_value() {
            output["after_key"] = json!({(self.source.as_str()):key});
        }
        let length = |v: &Value| {
            serde_json::to_vec(v)
                .map(|row| row.len())
                .map_err(|_| Error::Corrupt)
        };
        let mut remaining = 1024 * 1024 - length(&output)?;
        let buckets = output["buckets"].as_array_mut().ok_or(Error::Corrupt)?;
        for (key, (count, _)) in page {
            cancel.check()?;
            let row = json!({"key":{(self.source.as_str()):key},"doc_count":count});
            remaining = remaining
                .checked_sub(length(&row)? + usize::from(!buckets.is_empty()))
                .ok_or_else(|| {
                    Error::Invalid("composite page exceeds 1 MiB, request fewer buckets".into())
                })?;
            buckets.push(row);
        }
        Ok(output)
    }
}

#[test]
fn composite_checks_cancellation_and_charges_skipped_and_repeated_values() {
    use std::cell::Cell;
    let temp = tempfile::tempdir().unwrap();
    let index = Index::create(
        temp.path(),
        BTreeMap::from([("sku".into(), FieldType::Keyword)]),
    )
    .unwrap();
    index.put("a", json!({"sku":["a","z","a","b"]})).unwrap();
    let page = Composite {
        name: "items".into(),
        source: "tag".into(),
        field: "sku".into(),
        size: 1,
        after: Some("a".into()),
    };
    let reader = index.reader.searcher();
    let addresses = [DocAddress::new(0, 0)];
    let mut budget = 4 * 129;
    let result = page
        .collect(&reader, &addresses, &mut budget, Cancellation(None))
        .unwrap();
    assert_eq!(
        result["buckets"],
        json!([{"key":{"tag":"b"},"doc_count":1}])
    );
    assert_eq!(budget, 0);
    let mut short = 4 * 129 - 1;
    assert!(matches!(
        page.collect(&reader, &addresses, &mut short, Cancellation(None)),
        Err(Error::Invalid(_))
    ));
    let counter = Cell::new(0);
    let stop = || {
        counter.set(counter.get() + 1);
        counter.get() == 4
    };
    let mut budget = 4 * 129;
    assert!(matches!(
        page.collect(&reader, &addresses, &mut budget, Cancellation(Some(&stop))),
        Err(Error::Cancelled)
    ));
    assert_eq!(budget, 3 * 129);
}
