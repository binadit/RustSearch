//! Aggregations over several shards. A request is rewritten so that every
//! shard returns enough to compute the exact answer of one index. What
//! cannot be merged exactly is refused.
use crate::query::bucket::{Pipeline, Series};
use rustsearch_core::{Composite, GroupAggregation, GroupBy, MetricKind, NestedAggregation};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};

/// The limits of one request, as on a member.
const NAMES: usize = 16;
const LABELS: usize = 16 * 1024 * 1024;

/// The most buckets a member returns for one terms aggregation.
const TERMS: u64 = 10_000;
/// The same for the terms of nested objects.
const NESTED_TERMS: usize = 1000;

#[derive(Debug)]
pub enum Fault {
    /// The request cannot be answered exactly, for this reason.
    Refused(&'static str),
    /// The same, in the words of the code a member uses.
    Invalid(String),
    /// A shard's answer does not have the expected form.
    Unreadable,
}

#[derive(Debug)]
enum Kind {
    /// The buckets to show, and the name of a distinct count in each.
    Terms(usize, Option<String>),
    /// Histograms, with the smallest count of a bucket that is shown.
    Histogram(u64),
    /// Histograms that also show empty buckets, and what is computed inside.
    Filled(MetricKind, Option<Series>),
    Min,
    Max,
    Sum,
    Count,
    /// Asked as stats, because averages do not add up.
    Avg,
    Stats,
    Filter(Merge),
    /// Different values, which shards return as a list.
    Distinct,
    /// Ordered terms or ranges, with metrics in every bucket.
    Groups(GroupAggregation),
    /// Pages of keys in ascending order.
    Composite(Composite),
    /// Counts of objects inside the matching documents.
    Nested(NestedAggregation),
}

/// How to merge each result, and what to compute from the merged buckets.
#[derive(Debug, Default)]
pub struct Merge(BTreeMap<String, Kind>, Vec<Pipeline>);

fn refused(error: crate::ApiError) -> Fault {
    Fault::Invalid(error.2)
}

fn children(spec: &Map<String, Value>) -> Result<Option<(&str, &Value)>, Fault> {
    match (spec.get("aggs"), spec.get("aggregations")) {
        (Some(_), Some(_)) => Err(Fault::Refused("duplicate aggregations")),
        (Some(value), None) => Ok(Some(("aggs", value))),
        (None, Some(value)) => Ok(Some(("aggregations", value))),
        (None, None) => Ok(None),
    }
}

/// Split the aggregations of a request into what each shard is asked and
/// how the answers are put together.
pub fn prepare(aggs: &Value) -> Result<(Value, Merge), Fault> {
    let named = named(aggs)?;
    if named.len() > NAMES {
        return Err(Fault::Refused("expected at most 16 aggregations"));
    }
    let mut asked = Map::new();
    let (mut merge, mut remaining) = (Merge::default(), NAMES);
    for (name, agg) in named {
        // Shards never see a pipeline. It needs the counts of all of them.
        if let Some((kind, options)) = agg
            .as_object()
            .filter(|spec| spec.len() == 1)
            .and_then(|spec| spec.iter().next())
            && let Some(pipeline) = Pipeline::parse(name, kind, options, named).map_err(refused)?
        {
            merge.1.push(pipeline);
            continue;
        }
        let (part, kind) = one(name, agg, &mut remaining)?;
        asked.insert(name.clone(), part);
        merge.0.insert(name.clone(), kind);
    }
    Ok((Value::Object(asked), merge))
}

fn named(aggs: &Value) -> Result<&Map<String, Value>, Fault> {
    aggs.as_object()
        .ok_or(Fault::Refused("expected named aggregations"))
}

fn one(name: &str, agg: &Value, remaining: &mut usize) -> Result<(Value, Kind), Fault> {
    let unsupported = Fault::Refused(
        "the router merges terms, range, histogram, date_histogram, composite, nested, filter, filters, missing, min, max, sum, avg, stats, value_count and cardinality aggregations",
    );
    let spec = agg.as_object().ok_or(Fault::Refused(
        "expected one aggregation type with its options",
    ))?;
    if spec.contains_key("composite") {
        // The first keys behind the cursor on every shard contain the first
        // ones of all shards, each with everything a shard counted for it.
        let page = crate::query::composite(name, agg).map_err(refused)?;
        return Ok((agg.clone(), Kind::Composite(page)));
    }
    if spec.contains_key("nested") {
        let mut group = crate::query::nested_aggregation(name, agg).map_err(refused)?;
        let mut part = json!({"nested": {"path": group.path}});
        if let Some(terms) = &mut group.terms {
            part["aggs"] =
                json!({(&terms.name): {"terms": {"field": terms.field, "size": NESTED_TERMS}}});
        }
        return Ok((part, Kind::Nested(group)));
    }
    if let Some(group) = crate::query::group(agg, remaining).map_err(refused)? {
        // Every bucket of every shard is needed before the first can be
        // chosen, so the order is applied here. A shard gets one to check the
        // field by the same rules.
        let mut part = match &group.by {
            GroupBy::Terms { .. } => {
                json!({"terms": {"field": group.field, "size": TERMS, "order": {"_count": "desc"}}})
            }
            GroupBy::Ranges(_) => json!({"range": spec["range"]}),
            GroupBy::Filter(_) | GroupBy::Missing | GroupBy::Filters(_) => {
                let mut part = spec.clone();
                part.remove("aggs");
                part.remove("aggregations");
                Value::Object(part)
            }
            GroupBy::Histogram(_) => {
                let mut part = Map::new();
                for kind in ["histogram", "date_histogram"] {
                    let Some(options) = spec.get(kind) else {
                        continue;
                    };
                    let mut options = options.clone();
                    // A count can reach the least only over all shards.
                    if options["min_doc_count"].as_u64().unwrap_or(0) > 1 {
                        set(&mut options, "min_doc_count", 1)?;
                    }
                    part.insert(kind.to_owned(), options);
                }
                Value::Object(part)
            }
        };
        if !group.metrics.is_empty() {
            let children = group.metrics.iter().map(|(name, metric)| {
                let kind = scalar(metric.kind).1;
                let mut options = json!({"field": metric.field});
                if kind == "cardinality" {
                    options["rustsearch_values"] = json!(true);
                }
                (name.clone(), json!({ (kind): options }))
            });
            part["aggs"] = Value::Object(children.collect());
        }
        return Ok((part, Kind::Groups(group)));
    }
    let nested = children(spec)?;
    let mut types = spec
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "aggs" | "aggregations"));
    let (Some((kind, options)), None) = (types.next(), types.next()) else {
        return Err(Fault::Refused(
            "expected one aggregation type with its options",
        ));
    };
    if kind == "filter" {
        let mut part = Map::from_iter([("filter".to_owned(), options.clone())]);
        let mut merge = Merge::default();
        if let Some((key, inner)) = nested {
            let mut asked = Map::new();
            let inner = named(inner)?;
            *remaining = remaining.checked_sub(inner.len()).ok_or(Fault::Refused(
                "at most 16 filter and histogram child metrics combined",
            ))?;
            for (name, agg) in inner {
                let (part, kind) = one(name, agg, remaining)?;
                asked.insert(name.clone(), part);
                merge.0.insert(name.clone(), kind);
            }
            part.insert(key.to_owned(), Value::Object(asked));
        }
        return Ok((Value::Object(part), Kind::Filter(merge)));
    }
    let mut series = None;
    let distinct = match nested {
        None => None,
        Some((_, inner)) if kind == "histogram" => {
            series = Some(Series::parse(name, inner, remaining).map_err(refused)?);
            None
        }
        Some((_, inner)) if kind == "terms" => Some(distinct(inner)?),
        Some(_) => {
            return Err(Fault::Refused(
                "the router merges child aggregations only under filter, terms or histogram",
            ));
        }
    };
    let mut options = options.clone();
    let mut asked = kind.as_str();
    let kind = match asked {
        "terms" => {
            let size = match options.get("size") {
                None => 10,
                Some(size) => size
                    .as_u64()
                    .filter(|size| (1..=TERMS).contains(size))
                    .ok_or(Fault::Refused("invalid terms size"))?,
            };
            set(&mut options, "size", TERMS)?;
            if let Some((name, field)) = distinct {
                let child =
                    json!({ (name): {"cardinality": {"field": field, "rustsearch_values": true}} });
                return Ok((
                    json!({"terms": options, "aggs": child}),
                    Kind::Terms(size as usize, Some(name.to_owned())),
                ));
            }
            Kind::Terms(size as usize, None)
        }
        "histogram" | "date_histogram" => {
            let least = options.get("min_doc_count").and_then(Value::as_u64);
            if let Some(least) = least.filter(|least| *least >= 1) {
                if series.is_some() {
                    return Err(Fault::Refused(
                        "histogram pipelines require min_doc_count zero",
                    ));
                }
                set(&mut options, "min_doc_count", 1)?;
                Kind::Histogram(least)
            } else {
                // A shard fills its own range. The router fills the rest.
                let parsed = if asked == "histogram" {
                    crate::query::histogram(&options)
                } else {
                    crate::query::date_histogram(&options)
                };
                Kind::Filled(parsed.map_err(refused)?, series)
            }
        }
        "min" => Kind::Min,
        "max" => Kind::Max,
        "sum" => Kind::Sum,
        "value_count" => Kind::Count,
        "stats" => Kind::Stats,
        "cardinality" => {
            let options = options
                .as_object_mut()
                .filter(|options| options.get("field").is_some_and(Value::is_string))
                .ok_or(Fault::Refused("expected a field"))?;
            if options
                .insert("rustsearch_values".into(), json!(true))
                .is_some()
            {
                return Err(unsupported);
            }
            Kind::Distinct
        }
        "avg" => {
            asked = "stats";
            Kind::Avg
        }
        _ => return Err(unsupported),
    };
    Ok((json!({ (asked): options }), kind))
}

/// The name and field of one distinct count under terms. Counts of shards do
/// not add up, because a value can occur on several of them.
fn distinct(children: &Value) -> Result<(&str, &Value), Fault> {
    let refused = Fault::Refused("the router merges only one cardinality child under terms");
    let one = |value: &Value| value.as_object().is_some_and(|fields| fields.len() == 1);
    if !one(children) {
        return Err(refused);
    }
    let Some((name, child)) = children.as_object().and_then(|fields| fields.iter().next()) else {
        return Err(refused);
    };
    if !one(child) || !one(&child["cardinality"]) || !child["cardinality"]["field"].is_string() {
        return Err(refused);
    }
    Ok((name, &child["cardinality"]["field"]))
}

/// How a metric is merged, and what a shard is asked for it.
fn scalar(kind: MetricKind) -> (Kind, &'static str) {
    match kind {
        MetricKind::Min => (Kind::Min, "min"),
        MetricKind::Max => (Kind::Max, "max"),
        MetricKind::Sum => (Kind::Sum, "sum"),
        MetricKind::ValueCount => (Kind::Count, "value_count"),
        MetricKind::Avg => (Kind::Avg, "stats"),
        MetricKind::Cardinality { .. } => (Kind::Distinct, "cardinality"),
        _ => (Kind::Stats, "stats"),
    }
}

/// A metric of an empty bucket. A sum of doubles stays a double.
fn nothing(kind: MetricKind, other: Option<&Value>) -> Value {
    let zero = |name: &str| match other {
        Some(other) if other[name].is_f64() => json!(0.0),
        _ => json!(0),
    };
    match kind {
        MetricKind::ValueCount | MetricKind::Cardinality { .. } => json!({"value": 0}),
        MetricKind::Sum => json!({"value": zero("value")}),
        MetricKind::Stats => {
            json!({"count": 0, "min": null, "max": null, "avg": null, "sum": zero("sum")})
        }
        _ => json!({ "value": null }),
    }
}

fn groups(group: &GroupAggregation, parts: &[&Value]) -> Result<Value, Fault> {
    let rows = |part: &'_ Value| part["buckets"].as_array().cloned().ok_or(Fault::Unreadable);
    let add = |rows: &[&Value]| -> Result<Value, Fault> {
        let mut row = rows.first().copied().cloned().ok_or(Fault::Unreadable)?;
        row["doc_count"] = json!(total(rows, "doc_count")?);
        for (name, metric) in &group.metrics {
            let own: Vec<_> = rows.iter().map(|row| &row[name]).collect();
            row[name] = combine(scalar(metric.kind).0, &own)?;
        }
        Ok(row)
    };
    match &group.by {
        GroupBy::Filter(_) | GroupBy::Missing => return add(parts),
        GroupBy::Filters(filters) => {
            let mut named = Map::new();
            for name in filters.keys() {
                let own: Vec<_> = parts.iter().map(|part| &part["buckets"][name]).collect();
                named.insert(name.clone(), add(&own)?);
            }
            return Ok(json!({ "buckets": named }));
        }
        _ => {}
    }
    let mut found = Vec::<Vec<Value>>::new();
    if let GroupBy::Ranges(ranges) = &group.by {
        // Every shard returns all ranges in the same order.
        found.resize_with(ranges.len(), Vec::new);
        for part in parts {
            let rows = rows(part)?;
            if rows.len() != ranges.len() {
                return Err(Fault::Unreadable);
            }
            for (all, row) in found.iter_mut().zip(rows) {
                if all.first().is_some_and(|first| first["key"] != row["key"]) {
                    return Err(Fault::Unreadable);
                }
                all.push(row);
            }
        }
    } else {
        let mut keys = BTreeMap::<String, Vec<Value>>::new();
        for part in parts {
            for row in rows(part)? {
                keys.entry(row["key"].to_string()).or_default().push(row);
            }
        }
        found.extend(keys.into_values());
    }
    let mut merged = Vec::with_capacity(found.len());
    for rows in &found {
        let rows: Vec<_> = rows.iter().collect();
        merged.push(add(&rows)?);
    }
    let (size, order) = match &group.by {
        GroupBy::Terms { size, order } => (size, order),
        GroupBy::Histogram(kind) => {
            let mut rows = kind
                .fill(&merged)
                .map_err(|error| Fault::Invalid(error.to_string()))?;
            let mut known: BTreeMap<_, _> = merged
                .iter()
                .map(|row| (row["key"].to_string(), row))
                .collect();
            for row in &mut rows {
                let found = known.remove(&row["key"].to_string());
                for (name, metric) in &group.metrics {
                    row[name] = match found {
                        Some(found) => found[name].clone(),
                        // No shard has this bucket, as it is empty.
                        None => nothing(metric.kind, merged.first().map(|row| &row[name])),
                    };
                }
            }
            return Ok(json!({ "buckets": rows }));
        }
        _ => return Ok(json!({ "buckets": merged })),
    };
    if total(parts, "sum_other_doc_count")? > 0 {
        return Err(Fault::Refused(
            "a shard has more than 10000 terms, narrow the query",
        ));
    }
    merged.sort_by(|a, b| order.compare(a, b));
    let rest = merged
        .iter()
        .skip(*size)
        .map(|row| count(&row["doc_count"]));
    let other = rest.sum::<Result<u64, _>>()?;
    merged.truncate(*size);
    Ok(json!({"buckets": merged, "sum_other_doc_count": other}))
}

fn set(options: &mut Value, name: &str, value: u64) -> Result<(), Fault> {
    options
        .as_object_mut()
        .ok_or(Fault::Refused("expected aggregation options"))?
        .insert(name.to_owned(), json!(value));
    Ok(())
}

/// The whole answer from the answers of all shards.
pub fn merge(plan: Merge, parts: &[Value]) -> Result<Value, Fault> {
    let mut out = Map::new();
    let mut labels = LABELS;
    for (name, kind) in plan.0 {
        let parts = parts
            .iter()
            .map(|part| part.get(&name).ok_or(Fault::Unreadable))
            .collect::<Result<Vec<_>, _>>()?;
        let (kind, series) = match kind {
            Kind::Filled(kind, series) => (Kind::Filled(kind, None), series),
            kind => (kind, None),
        };
        out.insert(name, combine(kind, &parts)?);
        if let Some(series) = series {
            series.append(&mut out, &mut labels).map_err(refused)?;
        }
    }
    for pipeline in plan.1 {
        pipeline.append(&mut out).map_err(refused)?;
    }
    Ok(Value::Object(out))
}

fn count(value: &Value) -> Result<u64, Fault> {
    value.as_u64().ok_or(Fault::Unreadable)
}

fn total(parts: &[&Value], name: &str) -> Result<u64, Fault> {
    parts.iter().map(|part| count(&part[name])).sum()
}

/// The smallest or largest value. Shards without one answer null.
fn extreme(parts: &[&Value], name: &str, largest: bool) -> Value {
    let values = parts
        .iter()
        .map(|part| &part[name])
        .filter(|value| !value.is_null());
    let found = if largest {
        values.max_by(|a, b| super::compare(a, b))
    } else {
        values.min_by(|a, b| super::compare(a, b))
    };
    found.cloned().unwrap_or(Value::Null)
}

/// Long sums stay exact. Sums of doubles are added in shard order.
fn sum(parts: &[&Value], name: &str) -> Result<Value, Fault> {
    let overflow = Fault::Refused("numeric aggregation overflow");
    let values: Vec<_> = parts.iter().map(|part| &part[name]).collect();
    if values.iter().all(|value| value.is_i64()) {
        let sum: i128 = values
            .iter()
            .filter_map(|value| value.as_i64())
            .map(i128::from)
            .sum();
        return i64::try_from(sum).map(Value::from).map_err(|_| overflow);
    }
    let mut sum = 0f64;
    for value in values {
        sum += value.as_f64().ok_or(Fault::Unreadable)?;
    }
    if sum.is_finite() {
        Ok(Value::from(sum))
    } else {
        Err(overflow)
    }
}

fn average(sum: &Value, count: u64) -> Result<Value, Fault> {
    if count == 0 {
        return Ok(Value::Null);
    }
    Ok(Value::from(
        sum.as_f64().ok_or(Fault::Unreadable)? / count as f64,
    ))
}

/// All buckets by key, with the counts of equal keys added.
fn buckets(parts: &[&Value]) -> Result<Vec<(u64, Value)>, Fault> {
    let mut all: Vec<(u64, Value)> = Vec::new();
    for part in parts {
        for bucket in part["buckets"].as_array().ok_or(Fault::Unreadable)? {
            all.push((count(&bucket["doc_count"])?, bucket.clone()));
        }
    }
    all.sort_by(|a, b| super::compare(&a.1["key"], &b.1["key"]));
    let mut merged: Vec<(u64, Value)> = Vec::new();
    for (count, bucket) in all {
        match merged.last_mut() {
            Some(last) if last.1["key"] == bucket["key"] => last.0 += count,
            _ => merged.push((count, bucket)),
        }
    }
    for (count, bucket) in &mut merged {
        bucket["doc_count"] = json!(count);
    }
    Ok(merged)
}

/// The distinct values of every bucket, over all shards.
fn values<'a>(
    parts: &[&'a Value],
    name: &str,
) -> Result<BTreeMap<&'a str, HashSet<&'a str>>, Fault> {
    let mut all = BTreeMap::<_, HashSet<_>>::new();
    for part in parts {
        for bucket in part["buckets"].as_array().ok_or(Fault::Unreadable)? {
            let key = bucket["key"].as_str().ok_or(Fault::Unreadable)?;
            let found = bucket[name]["values"].as_array();
            let values = all.entry(key).or_default();
            for value in found.ok_or(Fault::Unreadable)? {
                values.insert(value.as_str().ok_or(Fault::Unreadable)?);
            }
        }
    }
    Ok(all)
}

fn combine(kind: Kind, parts: &[&Value]) -> Result<Value, Fault> {
    Ok(match kind {
        Kind::Distinct => {
            let mut all = HashSet::new();
            for part in parts {
                for value in part["values"].as_array().ok_or(Fault::Unreadable)? {
                    all.insert(value.as_str().ok_or(Fault::Unreadable)?);
                }
            }
            json!({"value": all.len()})
        }
        Kind::Groups(group) => groups(&group, parts)?,
        Kind::Terms(size, distinct) => {
            if total(parts, "sum_other_doc_count")? > 0 {
                return Err(Fault::Refused(
                    "a shard has more than 10000 terms, narrow the query",
                ));
            }
            let mut found = buckets(parts)?;
            // Stable, so equal counts stay in key order.
            found.sort_by_key(|(count, _)| std::cmp::Reverse(*count));
            let other: u64 = found.iter().skip(size).map(|(count, _)| count).sum();
            let mut shown: Vec<_> = found.into_iter().take(size).map(|(_, b)| b).collect();
            if let Some(name) = distinct {
                let mut values = values(parts, &name)?;
                for bucket in &mut shown {
                    let key = bucket["key"].as_str().ok_or(Fault::Unreadable)?;
                    let count = values.remove(key).map_or(0, |values| values.len());
                    bucket[&name] = json!({ "value": count });
                }
            }
            json!({"buckets": shown, "sum_other_doc_count": other})
        }
        Kind::Histogram(least) => {
            let shown: Vec<_> = buckets(parts)?
                .into_iter()
                .filter(|(count, _)| *count >= least)
                .map(|(_, bucket)| bucket)
                .collect();
            json!({ "buckets": shown })
        }
        Kind::Filled(kind, _) => {
            let counted: Vec<_> = buckets(parts)?.into_iter().map(|(_, b)| b).collect();
            let filled = kind.fill(&counted);
            json!({ "buckets": filled.map_err(|e| Fault::Invalid(e.to_string()))? })
        }
        Kind::Composite(page) => {
            let mut counts = BTreeMap::<&str, u64>::new();
            for part in parts {
                for bucket in part["buckets"].as_array().ok_or(Fault::Unreadable)? {
                    let key = bucket["key"][&page.source].as_str();
                    *counts.entry(key.ok_or(Fault::Unreadable)?).or_default() +=
                        count(&bucket["doc_count"])?;
                }
            }
            let key = |key: &str| json!({ (&page.source): key });
            let shown: Vec<_> = counts.into_iter().take(page.size).collect();
            let mut out = json!({"buckets": shown
                .iter()
                .map(|(name, count)| json!({"key": key(name), "doc_count": count}))
                .collect::<Vec<_>>()});
            if let Some((last, _)) = shown.last() {
                out["after_key"] = key(last);
            }
            out
        }
        Kind::Nested(group) => {
            let mut out = json!({"doc_count": total(parts, "doc_count")?});
            if let Some(terms) = group.terms {
                let inner: Vec<_> = parts.iter().map(|part| &part[&terms.name]).collect();
                if total(&inner, "sum_other_doc_count")? > 0 {
                    return Err(Fault::Refused(
                        "a shard has more than 1000 nested terms, narrow the query",
                    ));
                }
                let mut found = combine(Kind::Terms(terms.size, None), &inner)?;
                found["doc_count_error_upper_bound"] = json!(0);
                out[&terms.name] = found;
            }
            out
        }
        Kind::Min => json!({"value": extreme(parts, "value", false)}),
        Kind::Max => json!({"value": extreme(parts, "value", true)}),
        Kind::Sum => json!({"value": sum(parts, "value")?}),
        Kind::Count => json!({"value": total(parts, "value")?}),
        Kind::Avg => {
            json!({"value": average(&sum(parts, "sum")?, total(parts, "count")?)?})
        }
        Kind::Stats => {
            let (sum, count) = (sum(parts, "sum")?, total(parts, "count")?);
            json!({
                "count": count,
                "min": extreme(parts, "min", false),
                "max": extreme(parts, "max", true),
                "avg": average(&sum, count)?,
                "sum": sum,
            })
        }
        Kind::Filter(inner) => {
            let owned: Vec<Value> = parts.iter().map(|part| (*part).clone()).collect();
            let mut out = merge(inner, &owned)?;
            out["doc_count"] = json!(total(parts, "doc_count")?);
            out
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(aggs: Value, parts: &[Value]) -> Result<Value, Fault> {
        merge(prepare(&aggs)?.1, parts)
    }

    #[test]
    fn a_term_outside_every_shards_own_top_is_still_counted() {
        let aggs = json!({"k":{"terms":{"field":"k","size":1}}});
        let (asked, _) = prepare(&aggs).unwrap();
        assert_eq!(asked, json!({"k":{"terms":{"field":"k","size":10000}}}));
        let part = |own: &str| json!({"k":{"buckets":[{"key":own,"doc_count":5},{"key":"z","doc_count":4}],"sum_other_doc_count":0}});
        assert_eq!(
            run(aggs.clone(), &[part("a"), part("b")]).unwrap(),
            json!({"k":{"buckets":[{"key":"z","doc_count":8}],"sum_other_doc_count":10}})
        );
        let cut = json!({"k":{"buckets":[],"sum_other_doc_count":1}});
        assert!(matches!(
            run(aggs, &[part("a"), cut]),
            Err(Fault::Refused(_))
        ));
    }

    #[test]
    fn a_value_on_two_shards_counts_once() {
        let aggs = json!({"k":{"terms":{"field":"k","size":2},"aggregations":{"p":{"cardinality":{"field":"g"}}}}});
        let (asked, _) = prepare(&aggs).unwrap();
        assert_eq!(
            asked,
            json!({"k":{"terms":{"field":"k","size":10000},
                "aggs":{"p":{"cardinality":{"field":"g","rustsearch_values":true}}}}})
        );
        let part = |rows: &[(&str, u64, &[&str])]| {
            let buckets: Vec<_> = rows
                .iter()
                .map(|(key, n, values)| json!({"key":key,"doc_count":n,"p":{"value":values.len(),"values":values}}))
                .collect();
            json!({"k":{"buckets":buckets,"sum_other_doc_count":0}})
        };
        let one = part(&[("a", 3, &["x", "y"]), ("b", 2, &[]), ("c", 1, &["x"])]);
        let two = part(&[("a", 2, &["y", "z"])]);
        assert_eq!(
            run(aggs.clone(), &[one.clone(), two]).unwrap(),
            json!({"k":{"buckets":[{"key":"a","doc_count":5,"p":{"value":3}},
                {"key":"b","doc_count":2,"p":{"value":0}}],"sum_other_doc_count":1}})
        );
        // A member that returned only a count cannot be merged.
        let old = json!({"k":{"buckets":[{"key":"a","doc_count":1,"p":{"value":1}}],"sum_other_doc_count":0}});
        assert!(matches!(run(aggs, &[one, old]), Err(Fault::Unreadable)));
    }

    #[test]
    fn long_sums_are_exact_and_overflow_is_refused() {
        let aggs = json!({"s":{"sum":{"field":"n"}}});
        let part = |n: i64| json!({"s":{"value":n}});
        // Beyond the integers a double can hold.
        assert_eq!(
            run(aggs.clone(), &[part(9_007_199_254_740_993), part(2)]).unwrap(),
            json!({"s":{"value":9_007_199_254_740_995i64}})
        );
        assert!(matches!(
            run(aggs, &[part(i64::MAX), part(1)]),
            Err(Fault::Refused(_))
        ));
    }

    #[test]
    fn a_shard_without_values_does_not_change_the_answer() {
        let aggs = json!({"a":{"avg":{"field":"p"}},"s":{"stats":{"field":"p"}},"m":{"min":{"field":"p"}}});
        let (asked, _) = prepare(&aggs).unwrap();
        assert_eq!(asked["a"], json!({"stats":{"field":"p"}}));
        let some = json!({"count":3,"min":-1.5,"max":4.0,"sum":6.0,"avg":2.0});
        let none = json!({"count":0,"min":null,"max":null,"sum":0.0,"avg":null});
        let part = |stats: &Value| json!({"a":stats,"s":stats,"m":{"value":stats["min"]}});
        assert_eq!(
            run(aggs.clone(), &[part(&none), part(&some)]).unwrap(),
            json!({"a":{"value":2.0},"s":some,"m":{"value":-1.5}})
        );
        assert_eq!(
            run(aggs, &[part(&none), part(&none)]).unwrap(),
            json!({"a":{"value":null},"s":none,"m":{"value":null}})
        );
    }

    #[test]
    fn gaps_between_shards_are_filled_before_anything_is_computed() {
        let aggs = json!({"h":{"histogram":{"field":"n","interval":0.1},
                "aggs":{"run":{"cumulative_sum":{"buckets_path":"_count"}},"step":{"derivative":{"buckets_path":"_count"}}}},
            "all":{"stats_bucket":{"buckets_path":"h>_count"}},"low":{"min_bucket":{"buckets_path":"h>_count"}}});
        let (asked, _) = prepare(&aggs).unwrap();
        assert_eq!(
            asked,
            json!({"h":{"histogram":{"field":"n","interval":0.1}}})
        );
        // 3 * 0.1 is not 0.3, and its bucket must still be recognised.
        let part = |rows: &[(i64, u64)]| {
            json!({"h":{"buckets":rows.iter().map(|(bin, n)|
            json!({"key":*bin as f64 * 0.1,"doc_count":n})).collect::<Vec<_>>()}})
        };
        let answer = run(
            aggs.clone(),
            &[part(&[(3, 2), (4, 1)]), part(&[(1, 1)]), part(&[(3, 2)])],
        );
        let answer = answer.unwrap();
        let rows: Vec<_> = answer["h"]["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                (
                    b["doc_count"].as_u64().unwrap(),
                    b["run"]["value"].as_f64().unwrap(),
                    b["step"]["value"].as_f64(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (1, 1.0, None),
                (0, 1.0, Some(-1.0)),
                (4, 5.0, Some(4.0)),
                (1, 6.0, Some(-3.0))
            ]
        );
        assert_eq!(
            answer["all"],
            json!({"count":4,"sum":6.0,"avg":1.5,"min":0.0,"max":4.0})
        );
        assert_eq!(answer["low"], json!({"value":0.0,"keys":["0.2"]}));
        // No document anywhere, a span no single index accepts, and a key
        // that is not one of this histogram.
        let none = run(aggs.clone(), &[part(&[]), part(&[])]).unwrap();
        assert_eq!(
            (&none["h"], &none["low"]),
            (&json!({"buckets":[]}), &json!({"value":null,"keys":[]}))
        );
        assert!(run(aggs.clone(), &[part(&[(0, 1)]), part(&[(1023, 1)])]).is_ok());
        assert!(matches!(
            run(aggs.clone(), &[part(&[(0, 1)]), part(&[(1024, 1)])]),
            Err(Fault::Invalid(_))
        ));
        let odd = json!({"h":{"buckets":[{"key":0.15,"doc_count":1}]}});
        assert!(matches!(run(aggs, &[odd]), Err(Fault::Invalid(_))));
    }

    #[test]
    fn a_page_of_keys_is_complete_and_continues_behind_its_last_key() {
        let aggs = json!({"c":{"composite":{"size":2,"sources":[{"s":{"terms":{"field":"k"}}}]}}});
        assert_eq!(prepare(&aggs).unwrap().0, aggs);
        let part = |rows: &[(&str, u64)]| {
            json!({"c":{"buckets":rows.iter()
            .map(|(key, n)| json!({"key":{"s":key},"doc_count":n})).collect::<Vec<_>>()}})
        };
        let parts = [part(&[("b", 1), ("c", 5)]), part(&[("", 2), ("b", 3)])];
        assert_eq!(
            run(aggs.clone(), &parts).unwrap()["c"],
            json!({"buckets":[{"key":{"s":""},"doc_count":2},{"key":{"s":"b"},"doc_count":4}],"after_key":{"s":"b"}})
        );
        assert_eq!(
            run(aggs, &[part(&[]), part(&[])]).unwrap()["c"],
            json!({"buckets":[]})
        );
    }

    #[test]
    fn nested_objects_and_their_terms_add_up() {
        let aggs =
            json!({"v":{"nested":{"path":"v"},"aggs":{"t":{"terms":{"field":"v.k","size":1}}}}});
        let (asked, _) = prepare(&aggs).unwrap();
        assert_eq!(asked["v"]["aggs"]["t"]["terms"]["size"], 1000);
        let part = |objects: u64, rows: &[(&str, u64)], other: u64| {
            json!({"v":{"doc_count":objects,"t":{"doc_count_error_upper_bound":0,"sum_other_doc_count":other,
            "buckets":rows.iter().map(|(key, n)| json!({"key":key,"doc_count":n})).collect::<Vec<_>>()}}})
        };
        assert_eq!(
            run(
                aggs.clone(),
                &[part(5, &[("a", 3), ("z", 2)], 0), part(2, &[("z", 2)], 0)]
            )
            .unwrap()["v"],
            json!({"doc_count":7,"t":{"doc_count_error_upper_bound":0,"sum_other_doc_count":3,"buckets":[{"key":"z","doc_count":4}]}})
        );
        assert!(matches!(
            run(aggs, &[part(1, &[], 0), part(9, &[("a", 1)], 8)]),
            Err(Fault::Refused(reason)) if reason.contains("1000 nested")
        ));
        let alone = json!({"v":{"nested":{"path":"v"}}});
        assert_eq!(
            run(
                alone,
                &[json!({"v":{"doc_count":1}}), json!({"v":{"doc_count":2}})]
            )
            .unwrap(),
            json!({"v":{"doc_count":3}})
        );
    }

    #[test]
    fn every_ordinal_is_found_again_from_its_key() {
        for width in [0.1, 0.3, 1.7, 1e-9, 7.0, 1e300] {
            let kind = MetricKind::Histogram {
                interval: width,
                min_doc_count: 0,
                extended_bounds: None,
            };
            for bin in (-2000..2000).chain([(1i64 << 52) - 1, 1 - (1 << 52), (1 << 51) + 1]) {
                let key = bin as f64 * width;
                if !key.is_finite() {
                    continue;
                }
                let row = json!({"key":key,"doc_count":1});
                assert_eq!(
                    kind.fill(std::slice::from_ref(&row)).unwrap(),
                    [row],
                    "{width} {bin}"
                );
            }
        }
    }

    #[test]
    fn at_most_sixteen_results_and_child_metrics() {
        let source = json!({"histogram":{"field":"n","interval":1}});
        let sum = json!({"sum_bucket":{"buckets_path":"h>_count"}});
        let request = |sums: usize| {
            let mut aggs = Map::from_iter([("h".to_owned(), source.clone())]);
            aggs.extend((0..sums).map(|n| (format!("s{n}"), sum.clone())));
            Value::Object(aggs)
        };
        assert!(prepare(&request(15)).is_ok());
        assert!(prepare(&request(16)).is_err());
        let children = |count: usize| {
            let inner: Map<_, _> = (0..count)
                .map(|n| (format!("m{n}"), json!({"min":{"field":"n"}})))
                .collect();
            json!({"f":{"filter":{"term":{"k":"a"}},"aggs":inner},
                "h":{"histogram":{"field":"n","interval":1},"aggs":{"r":{"cumulative_sum":{"buckets_path":"_count"}}}}})
        };
        assert!(prepare(&children(15)).is_ok());
        assert!(prepare(&children(16)).is_err());
    }

    #[test]
    fn ordered_groups_are_chosen_after_all_shards_are_added() {
        let aggs = json!({"k":{"terms":{"field":"k","size":2,"order":{"m":"desc"}},"aggs":{"m":{"avg":{"field":"n"}}}}});
        let (asked, _) = prepare(&aggs).unwrap();
        assert_eq!(
            asked,
            json!({"k":{"terms":{"field":"k","size":10000,"order":{"_count":"desc"}},"aggs":{"m":{"stats":{"field":"n"}}}}})
        );
        let part = |rows: &[(&str, u64, i64)]| {
            json!({"k":{"sum_other_doc_count":0,"buckets":rows.iter().map(|(key, n, sum)|
            json!({"key":key,"doc_count":n,"m":{"count":n,"sum":sum,"min":0,"max":0,"avg":null}})).collect::<Vec<_>>()}})
        };
        let parts = [
            part(&[("a", 1, 100), ("b", 1, 60)]),
            part(&[("a", 4, 0), ("b", 1, 60), ("c", 2, 40)]),
        ];
        assert_eq!(
            run(aggs, &parts).unwrap()["k"],
            json!({"buckets":[{"key":"b","doc_count":2,"m":{"value":60.0}},
                {"key":"a","doc_count":5,"m":{"value":20.0}}],"sum_other_doc_count":2})
        );
        let aggs = json!({"r":{"range":{"field":"n","ranges":[{"to":5},{"from":5}]}}});
        assert_eq!(prepare(&aggs).unwrap().0, aggs);
        let part = |low: u64, high: u64| json!({"r":{"buckets":[{"key":"*-5.0","to":5.0,"doc_count":low},{"key":"5.0-*","from":5.0,"doc_count":high}]}});
        assert_eq!(
            run(aggs.clone(), &[part(1, 2), part(3, 0)]).unwrap(),
            part(4, 2)
        );
        let odd = json!({"r":{"buckets":[]}});
        assert!(matches!(
            run(aggs, &[part(1, 2), odd]),
            Err(Fault::Unreadable)
        ));
    }

    #[test]
    fn distinct_values_of_all_shards_count_once_in_every_place() {
        let aggs = json!({"d":{"cardinality":{"field":"g"}},
            "f":{"filters":{"filters":{"x":{"range":{"n":{"gt":1}}}}},"aggs":{"d":{"cardinality":{"field":"g"}}}},
            "m":{"missing":{"field":"g"}}});
        let (asked, _) = prepare(&aggs).unwrap();
        let list = json!({"cardinality":{"field":"g","rustsearch_values":true}});
        assert_eq!((&asked["d"], &asked["f"]["aggs"]["d"]), (&list, &list));
        let part = |values: &[&str], n: u64| {
            let found = json!({"value":values.len(),"values":values});
            json!({"d":found,"f":{"buckets":{"x":{"doc_count":n,"d":found}}},"m":{"doc_count":n}})
        };
        assert_eq!(
            run(aggs.clone(), &[part(&["a", "b"], 2), part(&["b", "c"], 3)]).unwrap(),
            json!({"d":{"value":3},"f":{"buckets":{"x":{"doc_count":5,"d":{"value":3}}}},"m":{"doc_count":5}})
        );
        let old = json!({"d":{"value":1},"f":{"buckets":{}},"m":{"doc_count":0}});
        assert!(matches!(run(aggs, &[old]), Err(Fault::Unreadable)));
    }

    #[test]
    fn what_cannot_be_merged_exactly_is_refused() {
        for agg in [
            json!({"cardinality":{"field":"k","rustsearch_values":true}}),
            json!({"cardinality":{}}),
            json!({"missing":{}}),
            json!({"filters":{"filters":[{"term":{"k":"a"}}]}}),
            json!({"filter":{"prefix":{}}}),
            json!({"terms":{"field":"k"},"aggs":{}}),
            json!({"terms":{"field":"k"},"aggs":{"v":{"cardinality":{"field":"g","rustsearch_values":true}}}}),
            json!({"terms":{"field":"k"},"aggs":{"v":{"cardinality":{"field":7}}}}),
            json!({"terms":{"field":"k","order":{"v":"asc"}}}),
            json!({"range":{"field":"n","ranges":[]}}),
            json!({"terms":{"field":"k","size":0}}),
            json!({"terms":{"field":"k","size":10001}}),
            json!({"histogram":{"field":"n","interval":5},"aggs":{"c":{"min":{"field":"n"}},"d":{"derivative":{"buckets_path":"_count"}}}}),
            json!({"histogram":{"field":"n","interval":5,"min_doc_count":1},"aggs":{"c":{"derivative":{"buckets_path":"_count"}}}}),
            json!({"histogram":{"field":"n"}}),
            json!({"histogram":{"field":"n","interval":5,"min_doc_count":-1}}),
            json!({"date_histogram":{"field":"at","calendar_interval":"day"},"aggs":{"c":{"derivative":{"buckets_path":"_count"}}}}),
            json!({"date_histogram":{"field":"at","calendar_interval":"decade"}}),
            json!({"filter":{"term":{"k":"a"}},"aggs":{"c":{"sum_bucket":{"buckets_path":"x>_count"}}}}),
            json!({"histogram":{"field":"n","interval":5,"min_doc_count":1},"aggs":{}}),
            json!({"composite":{"sources":[]}}),
            json!({"nested":{"path":7}}),
            json!({"nested":{"path":"v"},"aggs":{"c":{"terms":{"field":"v.k","size":1001}}}}),
            json!({"sum_bucket":{"buckets_path":"h>_count"}}),
            json!({"filter":{"term":{"k":"a"}},"aggs":{},"aggregations":{}}),
            json!({"min":{"field":"n"},"max":{"field":"n"}}),
            json!({}),
            json!(7),
        ] {
            assert!(
                matches!(
                    prepare(&json!({"x":agg})),
                    Err(Fault::Refused(_) | Fault::Invalid(_))
                ),
                "{agg}"
            );
        }
        assert!(prepare(&json!([])).is_err());
    }
}
