//! Buckets with numeric metrics of their own: the most common keywords,
//! fixed numeric ranges or the steps of a histogram, over the already matched, live document set.
use super::{
    BTreeMap, Cancellation, Deserialize, DocAddress, Error, FieldType, Index, Metric, MetricKind,
    Result, Searcher, Serialize, Value, json,
};
use crate::{Boolean, Clause, mapping::MAX_KEYWORD_BYTES};
use std::{cmp::Ordering, collections::HashMap};
use tantivy::query::{EnableScoring, Query};

const MAX_TERMS: usize = 10_000;
const MAX_RANGES: usize = 64;
/// Keys and metric names of the buckets that are returned.
const LABELS: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GroupAggregation {
    /// Empty for filters, which name their own fields.
    #[serde(default)]
    pub field: String,
    pub by: GroupBy,
    #[serde(default)]
    pub metrics: BTreeMap<String, Metric>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum GroupBy {
    /// One bucket per value of a keyword field.
    Terms { size: usize, order: BucketOrder },
    /// One bucket per range of a long or double field, also when empty.
    Ranges(Vec<NumberRange>),
    /// The same on a date field, with bounds in whole milliseconds.
    DateRanges(Vec<NumberRange>),
    /// The buckets of a numeric or date histogram.
    Histogram(MetricKind),
    /// The one bucket of documents that match, without a list around it.
    Filter(Boolean),
    /// The one bucket of documents without a value for the field.
    Missing,
    /// One named bucket per query. A document can be in several.
    Filters(BTreeMap<String, Boolean>),
}

/// Contains `from` and not `to`. At least one of them is given.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NumberRange {
    pub key: String,
    pub from: Option<f64>,
    pub to: Option<f64>,
}

impl NumberRange {
    fn contains(&self, value: f64) -> bool {
        self.from.is_none_or(|from| value >= from) && self.to.is_none_or(|to| value < to)
    }

    /// A period between two dates, given as in a query.
    pub fn period(key: Option<&str>, from: Option<&Value>, to: Option<&Value>) -> Result<Self> {
        let bound = |value: Option<&Value>| -> Result<Option<i64>> {
            let Some(value) = value else { return Ok(None) };
            let nanos = crate::date(value).map(|at| at.into_timestamp_nanos());
            match nanos {
                Some(nanos) if nanos % 1_000_000 == 0 => Ok(Some(nanos / 1_000_000)),
                _ => Err(Error::Invalid(
                    "expected a date or RFC 3339 time in whole milliseconds".into(),
                )),
            }
        };
        let (from, to) = (bound(from)?, bound(to)?);
        let shown = |bound: Option<i64>| bound.map_or(Ok("*".to_owned()), moment);
        Ok(Self {
            key: match key {
                Some(key) => key.to_owned(),
                None => format!("{}-{}", shown(from)?, shown(to)?),
            },
            // Milliseconds of every storable date are exact in a double.
            from: from.map(|bound| bound as f64),
            to: to.map(|bound| bound as f64),
        })
    }

    fn contains_nanos(&self, value: i64) -> bool {
        let value = i128::from(value);
        let bound = |bound: f64| bound as i128 * 1_000_000;
        self.from.is_none_or(|from| value >= bound(from))
            && self.to.is_none_or(|to| value < bound(to))
    }

    /// Without rounding the value, as a double holds no long beyond 2^53.
    fn contains_long(&self, value: i64) -> bool {
        let value = i128::from(value);
        self.from.is_none_or(|from| value >= from.ceil() as i128)
            && self.to.is_none_or(|to| value < to.ceil() as i128)
    }
}

fn moment(millis: i64) -> Result<String> {
    use time::{OffsetDateTime, macros::format_description};
    let shown =
        format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z");
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis) * 1_000_000)
        .ok()
        .and_then(|at| at.format(&shown).ok())
        .ok_or_else(|| Error::Invalid("date out of range".into()))
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BucketOrder {
    pub by: OrderBy,
    #[serde(default)]
    pub desc: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum OrderBy {
    Count,
    Key,
    /// A metric of the bucket, and which number of a stats metric.
    Metric(String, Option<String>),
}

impl BucketOrder {
    /// Check the order against the metrics of the buckets.
    pub fn validate(&self, metrics: &BTreeMap<String, Metric>) -> Result<()> {
        let OrderBy::Metric(name, part) = &self.by else {
            return Ok(());
        };
        let known = metrics.get(name).is_some_and(|metric| {
            match (matches!(metric.kind, MetricKind::Stats), part.as_deref()) {
                (true, Some("count" | "min" | "max" | "sum" | "avg")) => true,
                (stats, None) => !stats,
                _ => false,
            }
        });
        if known {
            Ok(())
        } else {
            Err(Error::Invalid(
                "expected an order by _count, _key, a child metric or one number of child stats"
                    .into(),
            ))
        }
    }

    /// Compare two finished buckets. Equal ones follow in ascending order of
    /// key, and one without a value comes last in both directions.
    pub fn compare(&self, a: &Value, b: &Value) -> Ordering {
        let number = |a: &Value, b: &Value| match (a.as_i64(), b.as_i64()) {
            (Some(a), Some(b)) => a.cmp(&b),
            _ => (a.as_f64().partial_cmp(&b.as_f64())).unwrap_or(Ordering::Equal),
        };
        let directed = |order: Ordering| if self.desc { order.reverse() } else { order };
        let key = || a["key"].as_str().cmp(&b["key"].as_str());
        match &self.by {
            OrderBy::Key => directed(key()),
            OrderBy::Count => directed(number(&a["doc_count"], &b["doc_count"])).then_with(key),
            OrderBy::Metric(name, part) => {
                let part = part.as_deref().unwrap_or("value");
                let (a, b) = (&a[name][part], &b[name][part]);
                (a.is_null().cmp(&b.is_null()))
                    .then_with(|| directed(number(a, b)))
                    .then_with(key)
            }
        }
    }
}

struct Bucket {
    row: Value,
    count: usize,
    docs: Vec<DocAddress>,
}

impl GroupAggregation {
    fn validate(&self, index: &Index) -> Result<()> {
        for (name, metric) in &self.metrics {
            if name.trim().is_empty()
                || matches!(
                    name.as_str(),
                    "key" | "key_as_string" | "doc_count" | "from" | "to"
                )
                || matches!(self.by, GroupBy::DateRanges(_))
                    && matches!(name.as_str(), "from_as_string" | "to_as_string")
                || metric.kind.histogram()?.is_some()
            {
                return Err(Error::Invalid(
                    "expected a named numeric child metric".into(),
                ));
            }
        }
        let filters: Vec<_> = match &self.by {
            GroupBy::Filter(filter) => vec![filter],
            GroupBy::Filters(filters) => filters.values().collect(),
            _ => Vec::new(),
        };
        if !filters.is_empty() {
            for filter in filters {
                filter.inner_clauses()?;
            }
            return Ok(());
        }
        let kind = index.field(&self.field)?.1;
        match &self.by {
            // The query on the field checks its type.
            GroupBy::Missing => Ok(()),
            GroupBy::Filter(_) | GroupBy::Filters(_) => {
                Err(Error::Invalid("expected 1 to 16 filters".into()))
            }
            GroupBy::Histogram(kind) if kind.histogram()?.is_some() => Ok(()),
            GroupBy::Histogram(_) => Err(Error::Invalid("expected a histogram".into())),
            GroupBy::Terms { size, order } => {
                if kind != FieldType::Keyword || !(1..=MAX_TERMS).contains(size) {
                    return Err(Error::Invalid(
                        "terms with an order or metrics require a keyword field and size 1 to 10000"
                            .into(),
                    ));
                }
                order.validate(&self.metrics)
            }
            GroupBy::Ranges(ranges) | GroupBy::DateRanges(ranges) => {
                let dates = matches!(self.by, GroupBy::DateRanges(_));
                let valid = |range: &NumberRange| {
                    // A date is stored in nanoseconds, in 64 bits.
                    let limit = (i64::MAX / 1_000_000) as f64;
                    let finite = |bound: Option<f64>| {
                        bound.is_none_or(|bound| {
                            bound.is_finite()
                                && (!dates || (bound.fract() == 0.0 && bound.abs() <= limit))
                        })
                    };
                    (1..=128).contains(&range.key.len())
                        && (range.from.is_some() || range.to.is_some())
                        && finite(range.from)
                        && finite(range.to)
                        && !matches!((range.from, range.to), (Some(from), Some(to)) if from > to)
                };
                let fits = match kind {
                    FieldType::Long | FieldType::Double => !dates,
                    FieldType::Date => dates,
                    _ => false,
                };
                if !fits || !(1..=MAX_RANGES).contains(&ranges.len()) || !ranges.iter().all(valid) {
                    return Err(Error::Invalid(
                        "range requires a long or double field, date_range a date field, and both 1 to 64 ranges with from <= to"
                            .into(),
                    ));
                }
                Ok(())
            }
        }
    }

    /// The filters and their clauses, which a request may hold a limited
    /// number of, because each filter is compiled for the whole index.
    pub(crate) fn filters(&self) -> Result<(usize, usize)> {
        match &self.by {
            GroupBy::Filter(filter) => Ok((1, filter.inner_clauses()?)),
            GroupBy::Missing => Ok((1, 1)),
            GroupBy::Filters(filters) => {
                let clauses = filters.values().map(Boolean::inner_clauses);
                Ok((filters.len(), clauses.sum::<Result<_>>()?))
            }
            _ => Ok((0, 0)),
        }
    }

    /// The documents of every keyword. Values of one document are visited
    /// together, so a repeated value is seen at the end of its bucket.
    fn terms(
        &self,
        searcher: &Searcher,
        addresses: &[DocAddress],
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<Vec<Bucket>> {
        let mut groups = HashMap::<String, Vec<DocAddress>>::new();
        for docs in addresses.chunk_by(|a, b| a.segment_ord == b.segment_ord) {
            cancel.check()?;
            let fast = searcher.segment_reader(docs[0].segment_ord).fast_fields();
            let Some(column) = fast.str(&self.field)? else {
                continue;
            };
            let mut found = BTreeMap::<u64, Vec<DocAddress>>::new();
            let mut work = 0usize;
            for &doc in docs {
                for ordinal in column.term_ords(doc.doc_id) {
                    if work.is_multiple_of(256) {
                        cancel.check()?;
                    }
                    work += 1;
                    let bucket = found.entry(ordinal).or_default();
                    if bucket.last() != Some(&doc) {
                        charge(remaining, 16)?;
                        bucket.push(doc);
                    }
                }
            }
            for (at, (ordinal, mut docs)) in found.into_iter().enumerate() {
                if at.is_multiple_of(256) {
                    cancel.check()?;
                }
                let mut key = String::new();
                if !column.ord_to_str(ordinal, &mut key)? || key.len() > MAX_KEYWORD_BYTES {
                    return Err(Error::Corrupt);
                }
                charge(remaining, 128 + key.len())?;
                groups.entry(key).or_default().append(&mut docs);
            }
        }
        Ok(groups
            .into_iter()
            .map(|(key, docs)| Bucket {
                row: json!({"key": key, "doc_count": docs.len()}),
                count: docs.len(),
                docs,
            })
            .collect())
    }

    fn ranges(
        &self,
        ranges: &[NumberRange],
        kind: FieldType,
        searcher: &Searcher,
        addresses: &[DocAddress],
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<Vec<Bucket>> {
        let mut ranges: Vec<_> = ranges.iter().map(|range| (range, Vec::new())).collect();
        let low = |range: &NumberRange| range.from.unwrap_or(f64::NEG_INFINITY);
        let high = |range: &NumberRange| range.to.unwrap_or(f64::INFINITY);
        ranges.sort_by(|(a, _), (b, _)| {
            (low(a).total_cmp(&low(b))).then(high(a).total_cmp(&high(b)))
        });
        let mut work = 0usize;
        for docs in addresses.chunk_by(|a, b| a.segment_ord == b.segment_ord) {
            cancel.check()?;
            let fast = searcher.segment_reader(docs[0].segment_ord).fast_fields();
            let mut record =
                |doc: DocAddress, inside: &dyn Fn(&NumberRange) -> bool| -> Result<()> {
                    if work.is_multiple_of(256) {
                        cancel.check()?;
                    }
                    work += 1;
                    charge(remaining, 8)?;
                    for (range, docs) in &mut ranges {
                        if inside(range) && docs.last() != Some(&doc) {
                            charge(remaining, 8)?;
                            docs.push(doc);
                        }
                    }
                    Ok(())
                };
            if kind == FieldType::Long {
                let column = fast.i64(&self.field)?;
                for &doc in docs {
                    for value in column.values_for_doc(doc.doc_id) {
                        record(doc, &|range| range.contains_long(value))?;
                    }
                }
            } else if kind == FieldType::Date {
                let column = fast.date(&self.field)?;
                for &doc in docs {
                    for value in column.values_for_doc(doc.doc_id) {
                        let nanos = value.into_timestamp_nanos();
                        record(doc, &|range| range.contains_nanos(nanos))?;
                    }
                }
            } else {
                let column = fast.f64(&self.field)?;
                for &doc in docs {
                    for value in column.values_for_doc(doc.doc_id) {
                        record(doc, &|range| range.contains(value))?;
                    }
                }
            }
        }
        ranges
            .into_iter()
            .map(|(range, docs)| {
                let mut row = json!({"key": range.key, "doc_count": docs.len()});
                for (name, bound) in [("from", range.from), ("to", range.to)] {
                    if let Some(bound) = bound {
                        row[name] = json!(bound);
                        if kind == FieldType::Date {
                            row[format!("{name}_as_string")] = json!(moment(bound as i64)?);
                        }
                    }
                }
                Ok(Bucket {
                    row,
                    count: docs.len(),
                    docs,
                })
            })
            .collect()
    }

    fn histogram(
        &self,
        kind: MetricKind,
        field: FieldType,
        searcher: &Searcher,
        addresses: &[DocAddress],
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<Vec<Bucket>> {
        let mut histogram = kind.histogram()?.ok_or(Error::Corrupt)?;
        histogram.members = Some(BTreeMap::new());
        let mut found =
            histogram.collect(&self.field, field, searcher, addresses, remaining, cancel)?;
        let (Value::Array(rows), Some(mut members)) =
            (found["buckets"].take(), histogram.members.take())
        else {
            return Err(Error::Corrupt);
        };
        Ok(histogram
            .emitted()
            .zip(rows)
            .map(|((bin, _), row)| {
                let docs = members.remove(&bin).unwrap_or_default();
                Bucket {
                    row,
                    count: docs.len(),
                    docs,
                }
            })
            .collect())
    }
}

fn charge(remaining: &mut usize, bytes: usize) -> Result<()> {
    *remaining = remaining
        .checked_sub(bytes)
        .ok_or_else(|| Error::Invalid("too many bucket values, narrow the query".into()))?;
    Ok(())
}

impl Index {
    pub(crate) fn group_aggregation(
        &self,
        group: &GroupAggregation,
        searcher: &Searcher,
        addresses: &[DocAddress],
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<Value> {
        group.validate(self)?;
        let mut other = None;
        let mut measured = false;
        let mut buckets = match &group.by {
            GroupBy::Filter(filter) => {
                vec![self.matching("", filter, searcher, addresses, remaining, cancel)?]
            }
            GroupBy::Missing => {
                let filter = Boolean {
                    must_not: vec![Clause::Exists(group.field.clone())],
                    ..Boolean::default()
                };
                vec![self.matching("", &filter, searcher, addresses, remaining, cancel)?]
            }
            GroupBy::Filters(filters) => filters
                .iter()
                .map(|(name, filter)| {
                    self.matching(name, filter, searcher, addresses, remaining, cancel)
                })
                .collect::<Result<_>>()?,
            GroupBy::Ranges(ranges) | GroupBy::DateRanges(ranges) => {
                let kind = self.field(&group.field)?.1;
                group.ranges(ranges, kind, searcher, addresses, remaining, cancel)?
            }
            GroupBy::Histogram(kind) => {
                let field = self.field(&group.field)?.1;
                group.histogram(*kind, field, searcher, addresses, remaining, cancel)?
            }
            GroupBy::Terms { size, order } => {
                let mut found = group.terms(searcher, addresses, remaining, cancel)?;
                // An order by metric needs that of every bucket.
                measured = matches!(order.by, OrderBy::Metric(..));
                if measured {
                    self.measure(group, &mut found, searcher, remaining, cancel)?;
                }
                cancel.check()?;
                found.sort_by(|a, b| order.compare(&a.row, &b.row));
                let rest = found.iter().skip(*size);
                other = Some(rest.map(|bucket| bucket.count).sum::<usize>());
                found.truncate(*size);
                found
            }
        };
        if !measured {
            self.measure(group, &mut buckets, searcher, remaining, cancel)?;
        }
        let names: usize = group.metrics.keys().map(String::len).sum();
        let labels = |bucket: &Bucket| names + bucket.row["key"].as_str().map_or(0, str::len);
        if buckets.iter().map(labels).sum::<usize>() > LABELS {
            return Err(Error::Invalid(
                "bucket labels exceed 16 MiB, request fewer buckets".into(),
            ));
        }
        let mut rows: Vec<_> = buckets.into_iter().map(|bucket| bucket.row).collect();
        if matches!(
            group.by,
            GroupBy::Filter(_) | GroupBy::Missing | GroupBy::Filters(_)
        ) {
            let mut named = serde_json::Map::new();
            for row in &mut rows {
                let key = row.as_object_mut().and_then(|row| row.remove("key"));
                let key = key.as_ref().and_then(Value::as_str).unwrap_or_default();
                named.insert(key.to_owned(), row.take());
            }
            return Ok(match group.by {
                GroupBy::Filter(_) | GroupBy::Missing => named.remove("").ok_or(Error::Corrupt)?,
                _ => json!({ "buckets": named }),
            });
        }
        let mut result = json!({ "buckets": rows });
        if let Some(other) = other {
            result["sum_other_doc_count"] = json!(other);
        }
        Ok(result)
    }

    /// The documents that also match a filter, by seeking to each of them.
    fn matching(
        &self,
        name: &str,
        filter: &Boolean,
        searcher: &Searcher,
        addresses: &[DocAddress],
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<Bucket> {
        let query = self.boolean(filter, searcher, cancel)?;
        let weight = query.weight(EnableScoring::disabled_from_searcher(searcher))?;
        let mut found = Vec::new();
        for docs in addresses.chunk_by(|a, b| a.segment_ord == b.segment_ord) {
            cancel.check()?;
            let mut scorer = weight.scorer(searcher.segment_reader(docs[0].segment_ord), 1.0)?;
            for (at, &doc) in docs.iter().enumerate() {
                if at.is_multiple_of(256) {
                    cancel.check()?;
                }
                if scorer.doc() < doc.doc_id {
                    scorer.seek(doc.doc_id);
                }
                if scorer.doc() == doc.doc_id {
                    charge(remaining, 8)?;
                    found.push(doc);
                }
            }
        }
        Ok(Bucket {
            row: json!({"key": name, "doc_count": found.len()}),
            count: found.len(),
            docs: found,
        })
    }

    fn measure(
        &self,
        group: &GroupAggregation,
        buckets: &mut [Bucket],
        searcher: &Searcher,
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<()> {
        for bucket in buckets {
            cancel.check()?;
            let docs = std::mem::take(&mut bucket.docs);
            for (name, value) in self.metrics(&group.metrics, searcher, &docs, remaining, cancel)? {
                bucket.row[name] = value;
            }
        }
        Ok(())
    }
}
