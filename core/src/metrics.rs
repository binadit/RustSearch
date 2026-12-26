//! Numeric aggregations read fast fields, independently of stored source and pagination.
mod calendar;
mod filter;
mod group;
mod histogram;
use super::{BTreeMap, Error, FieldType, Index, Result, Value, cancel::Cancellation};
pub use calendar::{DateInterval, DayZone};
pub use filter::FilterAggregation;
pub use group::{BucketOrder, GroupAggregation, GroupBy, NumberRange, OrderBy};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeSet, HashSet};
use tantivy::{DocAddress, Searcher};

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum MetricKind {
    Avg,
    Min,
    Max,
    Sum,
    ValueCount,
    Stats,
    /// The exact number of different values of a keyword or long field. The
    /// values themselves let a caller combine several indexes.
    Cardinality {
        #[serde(default)]
        values: bool,
    },
    DateHistogram {
        interval: DateInterval,
        #[serde(default)]
        min_doc_count: u64,
    },
    DateHistogramNamedDay {
        zone: DayZone,
        #[serde(default)]
        min_doc_count: u64,
    },
    DateHistogramOffset {
        interval: DateInterval,
        #[serde(default)]
        min_doc_count: u64,
        offset_minutes: i16,
    },
    Histogram {
        interval: f64,
        #[serde(default)]
        min_doc_count: u64,
        #[serde(default)]
        extended_bounds: Option<[f64; 2]>,
    },
}

impl MetricKind {
    fn histogram(&self) -> Result<Option<histogram::Histogram>> {
        Ok(match *self {
            MetricKind::Histogram {
                interval,
                min_doc_count,
                extended_bounds,
            } => Some(histogram::Histogram::new(
                interval,
                min_doc_count,
                extended_bounds,
            )?),
            MetricKind::DateHistogram {
                interval,
                min_doc_count,
            } => Some(histogram::Histogram::dates(interval, min_doc_count, 0)?),
            MetricKind::DateHistogramNamedDay {
                zone,
                min_doc_count,
            } => Some(histogram::Histogram::named_days(zone, min_doc_count)?),
            MetricKind::DateHistogramOffset {
                interval,
                min_doc_count,
                offset_minutes,
            } => Some(histogram::Histogram::dates(
                interval,
                min_doc_count,
                offset_minutes,
            )?),
            _ => None,
        })
    }

    /// Join the buckets of this histogram that several indexes counted for
    /// different documents. The answer is the one a single index gives,
    /// with the same limit on the span and with its empty buckets.
    pub fn fill(&self, counted: &[Value]) -> Result<Vec<Value>> {
        self.histogram()?
            .ok_or_else(|| Error::Invalid("expected a histogram".into()))?
            .fill(counted)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Metric {
    pub field: String,
    pub kind: MetricKind,
}

enum Accumulator {
    Long {
        min: i64,
        max: i64,
        sum: i128,
    },
    Double {
        min: f64,
        max: f64,
        sum: f64,
        correction: f64,
    },
}

struct Stats {
    count: u64,
    values: Accumulator,
}

impl Stats {
    fn new(kind: FieldType) -> Result<Self> {
        let values = match kind {
            FieldType::Long => Accumulator::Long {
                min: i64::MAX,
                max: i64::MIN,
                sum: 0,
            },
            FieldType::Double => Accumulator::Double {
                min: f64::INFINITY,
                max: f64::NEG_INFINITY,
                sum: 0.,
                correction: 0.,
            },
            _ => {
                return Err(Error::Invalid(
                    "metrics require a long or double field".into(),
                ));
            }
        };
        Ok(Self { count: 0, values })
    }

    fn collect(
        &mut self,
        searcher: &Searcher,
        field: &str,
        addresses: &[DocAddress],
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<()> {
        for docs in addresses.chunk_by(|a, b| a.segment_ord == b.segment_ord) {
            cancel.check()?;
            let fast = searcher.segment_reader(docs[0].segment_ord).fast_fields();
            let mut record = || -> Result<()> {
                if self.count.is_multiple_of(256) {
                    cancel.check()?;
                }
                *remaining = remaining.checked_sub(8).ok_or_else(|| {
                    Error::Invalid("too many metric values, narrow the query".into())
                })?;
                self.count += 1;
                Ok(())
            };
            match &mut self.values {
                Accumulator::Long { min, max, sum } => {
                    let column = fast.i64(field)?;
                    for v in docs
                        .iter()
                        .flat_map(|doc| column.values_for_doc(doc.doc_id))
                    {
                        record()?;
                        *min = (*min).min(v);
                        *max = (*max).max(v);
                        // The accounting limit bounds the sum to fewer than 2^23 i64 values.
                        *sum += i128::from(v);
                    }
                }
                Accumulator::Double {
                    min,
                    max,
                    sum,
                    correction,
                } => {
                    let column = fast.f64(field)?;
                    for v in docs
                        .iter()
                        .flat_map(|doc| column.values_for_doc(doc.doc_id))
                    {
                        record()?;
                        *min = min.min(v);
                        *max = max.max(v);
                        // Neumaier summation retains small residuals across cancellation.
                        let next = *sum + v;
                        *correction += if sum.abs() >= v.abs() {
                            (*sum - next) + v
                        } else {
                            (v - next) + *sum
                        };
                        *sum = next;
                    }
                }
            }
        }
        Ok(())
    }

    fn output(&self, kind: MetricKind) -> Result<Value> {
        use MetricKind::*;
        let overflow = || Error::Invalid("numeric aggregation overflow".into());
        let count = self.count;
        let (min, max, floating_sum, sum) = match self.values {
            Accumulator::Long { min, max, sum } => (
                json!(min),
                json!(max),
                sum as f64,
                i64::try_from(sum).ok().map(Value::from),
            ),
            Accumulator::Double {
                min,
                max,
                sum,
                correction,
            } => {
                let total = sum + correction;
                (
                    json!(min),
                    json!(max),
                    total,
                    total.is_finite().then(|| Value::from(total)),
                )
            }
        };
        let present = |v: Value| if count == 0 { Value::Null } else { v };
        let average = || -> Result<Value> {
            if count == 0 {
                return Ok(Value::Null);
            }
            if !floating_sum.is_finite() {
                return Err(overflow());
            }
            Ok(Value::from(floating_sum / count as f64))
        };
        Ok(match kind {
            Cardinality { .. }
            | Histogram { .. }
            | DateHistogram { .. }
            | DateHistogramOffset { .. }
            | DateHistogramNamedDay { .. } => {
                return Err(Error::Invalid("expected a scalar metric".into()));
            }
            ValueCount => json!({"value":count}),
            Min => json!({"value":present(min)}),
            Max => json!({"value":present(max)}),
            Avg => json!({"value":average()?}),
            Sum => json!({"value":sum.ok_or_else(overflow)?}),
            Stats => {
                json!({"count":count,"min":present(min),"max":present(max),"sum":sum.ok_or_else(overflow)?,"avg":average()?})
            }
        })
    }
}

impl Index {
    fn distinct(
        &self,
        name: &str,
        searcher: &Searcher,
        addresses: &[DocAddress],
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<BTreeSet<String>> {
        let kind = self.field(name)?.1;
        if !matches!(kind, FieldType::Keyword | FieldType::Long) {
            return Err(Error::Invalid(
                "cardinality requires a keyword or long field".into(),
            ));
        }
        let mut charge = |bytes: usize| -> Result<()> {
            *remaining = remaining.checked_sub(bytes).ok_or_else(|| {
                Error::Invalid("too many distinct values, narrow the query".into())
            })?;
            Ok(())
        };
        let mut all = BTreeSet::new();
        for docs in addresses.chunk_by(|a, b| a.segment_ord == b.segment_ord) {
            let fast = searcher.segment_reader(docs[0].segment_ord).fast_fields();
            let mut step = 0usize;
            let mut visit = || {
                step += 1;
                if step % 256 == 1 {
                    cancel.check()
                } else {
                    Ok(())
                }
            };
            if kind == FieldType::Long {
                let column = fast.i64(name)?;
                for value in docs
                    .iter()
                    .flat_map(|doc| column.values_for_doc(doc.doc_id))
                {
                    visit()?;
                    charge(8)?;
                    let value = value.to_string();
                    if !all.contains(&value) {
                        charge(128)?;
                        all.insert(value);
                    }
                }
            } else if let Some(column) = fast.str(name)? {
                // Every word is read once per segment, not once per document.
                let mut words = HashSet::new();
                for word in docs.iter().flat_map(|doc| column.term_ords(doc.doc_id)) {
                    visit()?;
                    charge(8)?;
                    words.insert(word);
                }
                for word in words {
                    visit()?;
                    let mut value = String::new();
                    if !column.ord_to_str(word, &mut value)? {
                        return Err(Error::Corrupt);
                    }
                    charge(128 + value.len())?;
                    all.insert(value);
                }
            }
        }
        Ok(all)
    }

    pub(super) fn metrics(
        &self,
        metrics: &BTreeMap<String, Metric>,
        searcher: &Searcher,
        addresses: &[DocAddress],
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<BTreeMap<String, Value>> {
        let mut fields = BTreeMap::new();
        let mut output = BTreeMap::new();
        for (name, metric) in metrics {
            let field = metric.field.as_str();
            let histogram = metric.kind.histogram()?;
            if let Some(mut histogram) = histogram {
                let result = histogram.collect(
                    field,
                    self.field(field)?.1,
                    searcher,
                    addresses,
                    remaining,
                    cancel,
                )?;
                output.insert(name.clone(), result);
                continue;
            }
            if let MetricKind::Cardinality { values } = metric.kind {
                let found = self.distinct(field, searcher, addresses, remaining, cancel)?;
                let mut result = json!({"value": found.len()});
                if values {
                    // Four times their size in JSON, so that all lists of a
                    // request together stay below 16 MB.
                    for (at, value) in found.iter().enumerate() {
                        if at.is_multiple_of(256) {
                            cancel.check()?;
                        }
                        let size = json!(value).to_string().len() + 1;
                        *remaining = remaining.checked_sub(4 * size).ok_or_else(|| {
                            Error::Invalid("distinct values exceed 16 MB, narrow the query".into())
                        })?;
                    }
                    result["values"] = json!(found);
                }
                output.insert(name.clone(), result);
                continue;
            }
            let stats = match fields.entry(field) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    let mut stats = Stats::new(self.field(field)?.1)?;
                    stats.collect(searcher, field, addresses, remaining, cancel)?;
                    slot.insert(stats)
                }
                std::collections::btree_map::Entry::Occupied(slot) => slot.into_mut(),
            };
            output.insert(name.clone(), stats.output(metric.kind)?);
        }
        Ok(output)
    }
}
