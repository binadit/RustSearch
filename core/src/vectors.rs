//! Exact squared-L2 retrieval over one committed generation. Keep coordinates
//! in a single fast-field byte string, since numeric arrays lose their order.
use super::{Error, FieldType, Index, Result, SearchResult, Value, cancel::Cancellation, search};
use std::collections::{BTreeMap, BinaryHeap};
use tantivy::{
    DocAddress, Order, TERMINATED, TantivyDocument,
    collector::{
        TopDocs,
        sort_key::{SortBySimilarityScore, SortByString},
    },
    query::{AllQuery, BooleanQuery, ConstScoreQuery, EnableScoring, Query},
    schema::{Field, Schema},
};

const PREFIX: &str = "_rs_v_";
const MAX_DOCS: usize = 100_000;
const MAX_COMPONENTS: usize = 8 * 1024 * 1024;
pub(super) type Fields = Vec<(String, Field, u16)>;

pub(super) fn column(name: &str, dimension: u16) -> String {
    format!("{PREFIX}{dimension}_{name}")
}

pub(super) fn parse_column(name: &str) -> Result<(&str, u16)> {
    let (n, field) = name
        .strip_prefix(PREFIX)
        .and_then(|s| s.split_once('_'))
        .ok_or(Error::Corrupt)?;
    Ok((field, n.parse().map_err(|_| Error::Corrupt)?))
}

pub(super) fn fields(schema: &Schema, types: &BTreeMap<String, FieldType>) -> Result<Fields> {
    let mut fields = Vec::new();
    for (name, kind) in types {
        if let FieldType::Vector(n) = kind {
            fields.push((name.clone(), schema.get_field(&column(name, *n))?, *n));
        }
    }
    Ok(fields)
}

pub(super) fn validate(types: &BTreeMap<String, FieldType>) -> Result<()> {
    let mut count = 0;
    for (name, kind) in types {
        if let FieldType::Vector(n) = kind {
            count += 1;
            if count > 4 || name.contains('.') || !(1..=2048).contains(n) {
                return Err(Error::Invalid(
                    "expected up to four top-level vectors with dimension 1 to 2048".into(),
                ));
            }
        }
    }
    Ok(())
}

fn coordinates(value: &Value, n: u16) -> Result<impl Iterator<Item = Result<f32>> + '_> {
    let array = value
        .as_array()
        .filter(|v| v.len() == usize::from(n))
        .ok_or_else(|| Error::Invalid(format!("expected a vector with {n} coordinates")))?;
    Ok(array.iter().map(|x| {
        x.as_f64()
            .map(|v| v as f32)
            .filter(|v| v.is_finite())
            .ok_or_else(|| Error::Invalid("expected finite float32 vector coordinates".into()))
    }))
}

pub struct Knn<'a> {
    pub field: &'a str,
    pub vector: &'a Value,
    pub k: usize,
    pub size: usize,
    pub filter: Option<(&'a str, &'a Value)>,
}

impl Index {
    pub(super) fn index_vectors(&self, doc: &mut TantivyDocument, source: &Value) -> Result<()> {
        for (name, field, n) in &self.vectors {
            let Some(point) = source.get(name).filter(|v| !v.is_null()) else {
                continue;
            };
            let mut bytes = Vec::with_capacity(usize::from(*n) * 4);
            for x in coordinates(point, *n)? {
                bytes.extend_from_slice(&x?.to_le_bytes());
            }
            doc.add_bytes(*field, &bytes);
        }
        Ok(())
    }

    /// Exhaustive scoring within explicit scan limits. Never return partial neighbors.
    pub fn knn_checked(&self, req: Knn<'_>, cancelled: &dyn Fn() -> bool) -> Result<SearchResult> {
        self.vector_scan(
            req,
            None,
            Cancellation(Some(cancelled)),
            MAX_DOCS,
            MAX_COMPONENTS,
        )
    }

    /// Fuse the top k from both branches on one searcher, sharing the term filter.
    pub fn rrf_checked(
        &self,
        req: Knn<'_>,
        text: (&str, &str),
        cancelled: &dyn Fn() -> bool,
    ) -> Result<SearchResult> {
        self.vector_scan(
            req,
            Some(text),
            Cancellation(Some(cancelled)),
            MAX_DOCS,
            MAX_COMPONENTS,
        )
    }

    fn vector_scan(
        &self,
        req: Knn<'_>,
        text: Option<(&str, &str)>,
        cancel: Cancellation<'_>,
        max_docs: usize,
        mut remaining: usize,
    ) -> Result<SearchResult> {
        cancel.check()?;
        let Some(&FieldType::Vector(n)) = self.types.get(req.field) else {
            return Err(Error::Invalid("expected a mapped knn_vector field".into()));
        };
        if !(1..=100).contains(&req.k) || req.size > req.k {
            return Err(Error::Invalid(
                "expected 1 to 100 neighbors and size <= k".into(),
            ));
        }
        let target = coordinates(req.vector, n)?.collect::<Result<Vec<_>>>()?;
        let filter: Box<dyn Query> = if let Some((name, value)) = req.filter {
            let (field, kind) = self.field(name)?;
            if !matches!(
                kind,
                FieldType::Keyword | FieldType::Long | FieldType::Boolean
            ) || value.is_object()
                || value.is_array()
            {
                return Err(Error::Invalid(
                    "expected a keyword, long or boolean term".into(),
                ));
            }
            search::filter(field, kind, value)?
        } else {
            Box::new(AllQuery)
        };
        let lexical = text
            .map(|(field, q)| {
                if q.trim().is_empty() {
                    return Err(Error::Invalid("expected non-empty text".into()));
                }
                self.text_query(q, &[field.to_owned()], None, true)
            })
            .transpose()?;
        let searcher = self.reader.searcher();
        let weight = filter.weight(EnableScoring::disabled_from_searcher(&searcher))?;
        let column = column(req.field, n);
        let mut bytes = Vec::with_capacity(target.len() * 4);
        let mut best: BinaryHeap<(u64, String, DocAddress)> = BinaryHeap::with_capacity(req.k + 1);
        let mut scanned = 0usize;

        for (ord, reader) in searcher.segment_readers().iter().enumerate() {
            cancel.check()?;
            let Some(vectors) = reader.fast_fields().bytes(&column)? else {
                continue;
            };
            let ids = reader.fast_fields().str("_id")?.ok_or(Error::Corrupt)?;
            let mut scorer = weight.scorer(reader, 1.0)?;
            while scorer.doc() != TERMINATED {
                if scanned.is_multiple_of(128) {
                    cancel.check()?;
                }
                scanned += 1;
                if scanned > max_docs {
                    return Err(Error::Invalid(
                        "vector scan exceeds 100000 candidates".into(),
                    ));
                }
                let doc = scorer.doc();
                scorer.advance();
                if reader.is_deleted(doc) {
                    continue;
                }
                let Some(term) = vectors.term_ords(doc).next() else {
                    continue;
                };
                remaining = remaining.checked_sub(target.len()).ok_or_else(|| {
                    Error::Invalid("vector scan exceeds 8388608 coordinates".into())
                })?;
                if !vectors.ord_to_bytes(term, &mut bytes)? || bytes.len() != target.len() * 4 {
                    return Err(Error::Corrupt);
                }
                let mut sum = 0.0;
                for (chunk, q) in bytes.as_chunks::<4>().0.iter().zip(&target) {
                    let x = f32::from_le_bytes(*chunk);
                    let delta = f64::from(x) - f64::from(*q);
                    sum += delta * delta;
                }
                if !sum.is_finite() {
                    return Err(Error::Corrupt);
                }
                // Non-negative, finite doubles sort in unsigned bit order.
                let distance = sum.to_bits();
                if best.len() == req.k && best.peek().is_some_and(|top| distance > top.0) {
                    continue;
                }
                let mut id = String::new();
                let id_ord = ids.term_ords(doc).next().ok_or(Error::Corrupt)?;
                if !ids.ord_to_str(id_ord, &mut id)? {
                    return Err(Error::Corrupt);
                }
                best.push((distance, id, DocAddress::new(ord as u32, doc)));
                if best.len() > req.k {
                    best.pop();
                }
            }
        }
        let ranked = if let Some(lexical) = lexical {
            // The identical filter constrains both branches, without adding lexical score.
            let query = BooleanQuery::intersection(vec![
                lexical,
                Box::new(ConstScoreQuery::new(filter, 0.0)),
            ]);
            let top = TopDocs::with_limit(req.k).order_by((
                (SortBySimilarityScore, Order::Desc),
                (SortByString::for_field("_id"), Order::Asc),
            ));
            let docs = cancel.collect(&searcher, &query, &top)?;
            let mut candidates = BTreeMap::new();
            let credit = |i: usize| 1.0 / (61 + i) as f64;
            for (i, (_, id, addr)) in best.into_sorted_vec().into_iter().enumerate() {
                candidates.insert(id, (credit(i), addr));
            }
            for (i, ((_, id), addr)) in docs.into_iter().enumerate() {
                let entry = candidates
                    .entry(id.ok_or(Error::Corrupt)?)
                    .or_insert((0.0, addr));
                if entry.1 != addr {
                    return Err(Error::Corrupt);
                }
                entry.0 += credit(i);
            }
            // Stable score sort retains the ascending ID order of the map on ties.
            let mut rows: Vec<_> = candidates.into_values().collect();
            rows.sort_by(|a, b| b.0.total_cmp(&a.0));
            rows
        } else {
            best.into_sorted_vec()
                .into_iter()
                .map(|(distance, _, addr)| (1.0 / (1.0 + f64::from_bits(distance)), addr))
                .collect()
        };
        let total = ranked.len();
        let mut budget = 16 * 1024 * 1024;
        let mut hits = Vec::with_capacity(req.size);
        for (score, addr) in ranked.into_iter().take(req.size) {
            cancel.check()?;
            let score = score as f32;
            hits.push(self.hit(&searcher, addr, score, Some(&mut budget))?);
        }
        cancel.check()?;
        Ok(SearchResult {
            hits,
            total,
            facets: BTreeMap::new(),
            variant_facets: BTreeMap::new(),
            distinct_values: BTreeMap::new(),
            metrics: BTreeMap::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    #[test]
    fn fail_closed_on_exhausted_scan_budgets_and_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let index = Index::create(
            dir.path(),
            BTreeMap::from([("v".into(), FieldType::Vector(2))]),
        )
        .unwrap();
        index
            .bulk(
                (0..256)
                    .map(|i| (i.to_string(), Some(json!({"v":[i,1]}))))
                    .collect(),
            )
            .unwrap();
        let q = json!([0, 1]);
        let request = || Knn {
            field: "v",
            vector: &q,
            k: 1,
            size: 1,
            filter: None,
        };
        for (docs, coords) in [(255, 512), (256, 511)] {
            assert!(matches!(
                index.vector_scan(request(), None, Cancellation::default(), docs, coords),
                Err(Error::Invalid(_))
            ));
        }
        let count = Cell::new(0);
        let cancel = || {
            count.set(count.get() + 1);
            count.get() >= 4
        };
        assert!(matches!(
            index.knn_checked(request(), &cancel),
            Err(Error::Cancelled)
        ));
        assert_eq!(
            index
                .vector_scan(request(), None, Cancellation::default(), 256, 512)
                .unwrap()
                .hits[0]
                .id,
            "0"
        );
    }
}
