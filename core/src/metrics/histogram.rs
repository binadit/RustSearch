//! Numeric and date document histograms over the same fast fields and snapshot as stats.
use super::{
    BTreeMap, Cancellation, DateInterval, DocAddress, Error, FieldType, Result, Searcher, Value,
    json,
};

const LIMIT: i64 = 1024;
const MAX_LONG: u64 = (1 << 53) - 1;

#[derive(Clone)]
enum Interval {
    Number(f64),
    Date(DateInterval, time::UtcOffset),
    NamedDay(jiff::tz::TimeZone),
}

pub(super) struct Histogram {
    interval: Interval,
    min_doc_count: u64,
    span: Option<(i64, i64)>,
    counts: BTreeMap<i64, (u64, Option<DocAddress>)>,
    /// The documents of every bin, when metrics on them follow.
    pub(super) members: Option<BTreeMap<i64, Vec<DocAddress>>>,
}

impl Histogram {
    pub(super) fn new(interval: f64, min_doc_count: u64, bounds: Option<[f64; 2]>) -> Result<Self> {
        if !interval.is_finite() || interval <= 0.0 || min_doc_count > i64::MAX as u64 {
            return Err(Error::Invalid(
                "invalid histogram interval or minimum count".into(),
            ));
        }
        let mut hist = Self {
            interval: Interval::Number(interval),
            min_doc_count,
            span: None,
            counts: BTreeMap::new(),
            members: None,
        };
        if let Some([min, max]) = bounds {
            if min > max || min_doc_count != 0 {
                return Err(Error::Invalid(
                    "extended_bounds require min <= max and min_doc_count zero".into(),
                ));
            }
            hist.include(Self::numeric_bin(min, interval)?)?;
            hist.include(Self::numeric_bin(max, interval)?)?;
        }
        Ok(hist)
    }

    pub(super) fn dates(
        interval: DateInterval,
        min_doc_count: u64,
        offset_minutes: i16,
    ) -> Result<Self> {
        if !(-1080..=1080).contains(&offset_minutes) {
            return Err(Error::Invalid(
                "date histogram offset exceeds 18 hours".into(),
            ));
        }
        let offset = time::UtcOffset::from_whole_seconds(i32::from(offset_minutes) * 60)
            .map_err(|_| Error::Invalid("invalid date histogram offset".into()))?;
        interval.validate()?;
        Self::date_histogram(Interval::Date(interval, offset), min_doc_count)
    }

    pub(super) fn named_days(zone: super::DayZone, min_doc_count: u64) -> Result<Self> {
        Self::date_histogram(Interval::NamedDay(zone.load()?), min_doc_count)
    }

    fn date_histogram(interval: Interval, min_doc_count: u64) -> Result<Self> {
        if min_doc_count > i64::MAX as u64 {
            return Err(Error::Invalid("invalid minimum document count".into()));
        }
        Ok(Self {
            interval,
            min_doc_count,
            span: None,
            counts: BTreeMap::new(),
            members: None,
        })
    }

    fn numeric_bin(value: f64, interval: f64) -> Result<i64> {
        let quotient = value / interval;
        let ordinal = quotient.floor();
        // Keep adjacent keys distinct and span arithmetic safe even for tiny intervals.
        if !ordinal.is_finite()
            || ordinal.abs() >= (1_u64 << 52) as f64
            || (quotient == 0.0 && value != 0.0)
            || !(ordinal * interval).is_finite()
        {
            return Err(Error::Invalid("histogram key out of range".into()));
        }
        Ok(ordinal as i64)
    }

    fn include(&mut self, bin: i64) -> Result<i64> {
        let (lo, hi) = self.span.get_or_insert((bin, bin));
        *lo = (*lo).min(bin);
        *hi = (*hi).max(bin);
        if *hi - *lo >= LIMIT {
            return Err(Error::Invalid(
                "histogram spans more than 1024 buckets".into(),
            ));
        }
        Ok(bin)
    }

    pub(super) fn collect(
        &mut self,
        field: &str,
        kind: FieldType,
        searcher: &Searcher,
        addresses: &[DocAddress],
        remaining: &mut usize,
        cancel: Cancellation<'_>,
    ) -> Result<Value> {
        let interval = self.interval.clone();
        match (&interval, kind) {
            (Interval::Number(_), FieldType::Long | FieldType::Double)
            | (Interval::Date(..) | Interval::NamedDay(_), FieldType::Date) => {}
            (Interval::Number(_), _) => {
                return Err(Error::Invalid(
                    "histograms require a long or double field".into(),
                ));
            }
            _ => {
                return Err(Error::Invalid(
                    "date histograms require a date field".into(),
                ));
            }
        }
        for docs in addresses.chunk_by(|a, b| a.segment_ord == b.segment_ord) {
            cancel.check()?;
            let fast = searcher.segment_reader(docs[0].segment_ord).fast_fields();
            let dates = (kind == FieldType::Date)
                .then(|| fast.date(field))
                .transpose()?;
            let longs = (kind == FieldType::Long)
                .then(|| fast.i64(field))
                .transpose()?;
            let doubles = (kind == FieldType::Double)
                .then(|| fast.f64(field))
                .transpose()?;
            for (i, &doc) in docs.iter().enumerate() {
                if i.is_multiple_of(256) {
                    cancel.check()?;
                }
                // All values of one document are visited together. Remember one
                // address per bucket, regardless of array length or element order.
                let mut record = |bin: i64| -> Result<()> {
                    if remaining.is_multiple_of(2048) {
                        cancel.check()?;
                    }
                    *remaining = remaining.checked_sub(8).ok_or_else(|| {
                        Error::Invalid("too many histogram values, narrow the query".into())
                    })?;
                    let key = self.include(bin)?;
                    let (count, last) = self.counts.entry(key).or_default();
                    if *last != Some(doc) {
                        *count += 1;
                        *last = Some(doc);
                        if let Some(members) = &mut self.members {
                            members.entry(key).or_default().push(doc);
                        }
                    }
                    Ok(())
                };
                if let (Some(column), Interval::Date(unit, offset)) = (&dates, &interval) {
                    for value in column.values_for_doc(doc.doc_id) {
                        record(unit.ordinal(value, *offset))?;
                    }
                }
                if let (Some(column), Interval::NamedDay(zone)) = (&dates, &interval) {
                    for value in column.values_for_doc(doc.doc_id) {
                        record(super::calendar::local_day(zone, value)?)?;
                    }
                }
                if let (Some(column), Interval::Number(width)) = (&longs, &interval) {
                    for value in column.values_for_doc(doc.doc_id) {
                        if value.unsigned_abs() > MAX_LONG {
                            return Err(Error::Invalid(
                                "histogram long exceeds exact double range".into(),
                            ));
                        }
                        record(Self::numeric_bin(value as f64, *width)?)?;
                    }
                }
                if let (Some(column), Interval::Number(width)) = (&doubles, &interval) {
                    for value in column.values_for_doc(doc.doc_id) {
                        record(Self::numeric_bin(value, *width)?)?;
                    }
                }
            }
        }
        self.buckets(cancel)
    }

    /// The bin that starts at this key.
    fn bin(&self, key: &Value) -> Result<i64> {
        let unknown = || Error::Invalid("histogram key out of range".into());
        let bin = match &self.interval {
            Interval::Number(width) => {
                let key = key.as_f64().ok_or_else(unknown)?;
                // Dividing a product can land just below its own ordinal.
                let bin = (key / width).round();
                if !bin.is_finite() || bin.abs() >= (1_u64 << 52) as f64 {
                    return Err(unknown());
                }
                bin as i64
            }
            calendar => {
                let nanos = key.as_i64().and_then(|ms| ms.checked_mul(1_000_000));
                let at = tantivy::DateTime::from_timestamp_nanos(nanos.ok_or_else(unknown)?);
                match calendar {
                    Interval::Date(unit, offset) => unit.ordinal(at, *offset),
                    Interval::NamedDay(zone) => super::calendar::local_day(zone, at)?,
                    Interval::Number(_) => return Err(unknown()),
                }
            }
        };
        if self.bucket(bin, 0)?["key"] != *key {
            return Err(unknown());
        }
        Ok(bin)
    }

    /// Put buckets that were counted elsewhere in one series with the empty
    /// buckets between them.
    pub(super) fn fill(mut self, counted: &[Value]) -> Result<Vec<Value>> {
        let unreadable = || Error::Invalid("unreadable histogram bucket".into());
        for bucket in counted {
            let bin = self.bin(&bucket["key"])?;
            let bin = self.include(bin)?;
            let count = bucket["doc_count"].as_u64().ok_or_else(unreadable)?;
            self.counts.entry(bin).or_default().0 += count;
        }
        match self.buckets(Cancellation::default())?["buckets"].take() {
            Value::Array(buckets) => Ok(buckets),
            _ => Err(unreadable()),
        }
    }

    fn bucket(&self, bin: i64, count: u64) -> Result<Value> {
        match &self.interval {
            Interval::Number(width) => Ok(json!({"key":bin as f64*width,"doc_count":count})),
            Interval::Date(unit, offset) => unit.bucket(bin, count, *offset),
            Interval::NamedDay(zone) => super::calendar::day_bucket(zone, bin, count),
        }
    }

    /// The bins that are shown, in order, with their counts.
    pub(super) fn emitted(&self) -> impl Iterator<Item = (i64, u64)> {
        self.span
            .into_iter()
            .flat_map(|(lo, hi)| lo..=hi)
            .map(|bin| (bin, self.counts.get(&bin).map_or(0, |v| v.0)))
            .filter(|(_, count)| *count >= self.min_doc_count)
    }

    fn buckets(&self, cancel: Cancellation<'_>) -> Result<Value> {
        let mut buckets = Vec::new();
        for (at, (bin, count)) in self.emitted().enumerate() {
            if at.is_multiple_of(256) {
                cancel.check()?;
            }
            buckets.push(self.bucket(bin, count)?);
        }
        let mut result = json!({});
        result["buckets"] = Value::Array(buckets);
        Ok(result)
    }
}
