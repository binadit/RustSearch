//! Aggregations over several shards. A request is rewritten so that every
//! shard returns enough to compute the exact answer of one index. What
//! cannot be merged exactly is refused.
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};

/// The most buckets a member returns for one terms aggregation.
const TERMS: u64 = 10_000;

#[derive(Debug)]
pub enum Fault {
    /// The request cannot be answered exactly, for this reason.
    Refused(&'static str),
    /// A shard's answer does not have the expected form.
    Unreadable,
}

#[derive(Debug)]
enum Kind {
    /// The buckets to show, and the name of a distinct count in each.
    Terms(usize, Option<String>),
    /// Histograms, with the smallest count of a bucket that is shown.
    Histogram(u64),
    Min,
    Max,
    Sum,
    Count,
    /// Asked as stats, because averages do not add up.
    Avg,
    Stats,
    Filter(Merge),
}

#[derive(Debug, Default)]
pub struct Merge(BTreeMap<String, Kind>);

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
    let aggs = aggs
        .as_object()
        .ok_or(Fault::Refused("expected named aggregations"))?;
    let (mut asked, mut merge) = (Map::new(), BTreeMap::new());
    for (name, agg) in aggs {
        let (part, kind) = one(agg)?;
        asked.insert(name.clone(), part);
        merge.insert(name.clone(), kind);
    }
    Ok((Value::Object(asked), Merge(merge)))
}

fn one(agg: &Value) -> Result<(Value, Kind), Fault> {
    let unsupported = Fault::Refused(
        "the router merges terms, histogram, date_histogram, filter, min, max, sum, avg, stats and value_count aggregations",
    );
    let spec = agg.as_object().ok_or(Fault::Refused(
        "expected one aggregation type with its options",
    ))?;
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
            let (asked, inner) = prepare(inner)?;
            part.insert(key.to_owned(), asked);
            merge = inner;
        }
        return Ok((Value::Object(part), Kind::Filter(merge)));
    }
    let distinct = match nested {
        None => None,
        Some((_, inner)) if kind == "terms" => Some(distinct(inner)?),
        Some(_) => {
            return Err(Fault::Refused(
                "the router merges child aggregations only under a filter or terms",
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
            // Empty buckets between two shards' ranges would be missing.
            let least = options
                .get("min_doc_count")
                .and_then(Value::as_u64)
                .filter(|least| *least >= 1)
                .ok_or(Fault::Refused(
                    "a histogram through the router requires min_doc_count of at least 1",
                ))?;
            set(&mut options, "min_doc_count", 1)?;
            Kind::Histogram(least)
        }
        "min" => Kind::Min,
        "max" => Kind::Max,
        "sum" => Kind::Sum,
        "value_count" => Kind::Count,
        "stats" => Kind::Stats,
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

fn set(options: &mut Value, name: &str, value: u64) -> Result<(), Fault> {
    options
        .as_object_mut()
        .ok_or(Fault::Refused("expected aggregation options"))?
        .insert(name.to_owned(), json!(value));
    Ok(())
}

/// The whole answer from the answers of all shards.
pub fn merge(plan: &Merge, parts: &[Value]) -> Result<Value, Fault> {
    let mut out = Map::new();
    for (name, kind) in &plan.0 {
        let parts = parts
            .iter()
            .map(|part| part.get(name).ok_or(Fault::Unreadable))
            .collect::<Result<Vec<_>, _>>()?;
        out.insert(name.clone(), combine(kind, &parts)?);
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

fn combine(kind: &Kind, parts: &[&Value]) -> Result<Value, Fault> {
    Ok(match kind {
        Kind::Terms(size, distinct) => {
            if total(parts, "sum_other_doc_count")? > 0 {
                return Err(Fault::Refused(
                    "a shard has more than 10000 terms, narrow the query",
                ));
            }
            let mut found = buckets(parts)?;
            // Stable, so equal counts stay in key order.
            found.sort_by_key(|(count, _)| std::cmp::Reverse(*count));
            let other: u64 = found.iter().skip(*size).map(|(count, _)| count).sum();
            let mut shown: Vec<_> = found.into_iter().take(*size).map(|(_, b)| b).collect();
            if let Some(name) = distinct {
                let mut values = values(parts, name)?;
                for bucket in &mut shown {
                    let key = bucket["key"].as_str().ok_or(Fault::Unreadable)?;
                    let count = values.remove(key).map_or(0, |values| values.len());
                    bucket[name] = json!({ "value": count });
                }
            }
            json!({"buckets": shown, "sum_other_doc_count": other})
        }
        Kind::Histogram(least) => {
            let shown: Vec<_> = buckets(parts)?
                .into_iter()
                .filter(|(count, _)| count >= least)
                .map(|(_, bucket)| bucket)
                .collect();
            json!({ "buckets": shown })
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
        merge(&prepare(&aggs)?.1, parts)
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
    fn what_cannot_be_merged_exactly_is_refused() {
        for agg in [
            json!({"cardinality":{"field":"k"}}),
            json!({"terms":{"field":"k"},"aggs":{}}),
            json!({"terms":{"field":"k"},"aggs":{"v":{"cardinality":{"field":"g"}},"w":{"cardinality":{"field":"g"}}}}),
            json!({"terms":{"field":"k"},"aggs":{"v":{"cardinality":{"field":"g","rustsearch_values":true}}}}),
            json!({"terms":{"field":"k"},"aggs":{"v":{"cardinality":{"field":7}}}}),
            json!({"terms":{"field":"k"},"aggs":{"v":{"min":{"field":"n"}}}}),
            json!({"terms":{"field":"k","size":0}}),
            json!({"terms":{"field":"k","size":10001}}),
            json!({"histogram":{"field":"n","interval":5}}),
            json!({"histogram":{"field":"n","interval":5,"min_doc_count":0}}),
            json!({"date_histogram":{"field":"at","calendar_interval":"day"}}),
            json!({"histogram":{"field":"n","interval":5,"min_doc_count":1},"aggs":{}}),
            json!({"composite":{"sources":[]}}),
            json!({"nested":{"path":"v"}}),
            json!({"sum_bucket":{"buckets_path":"h>_count"}}),
            json!({"filter":{"term":{"k":"a"}},"aggs":{"c":{"cardinality":{"field":"k"}}}}),
            json!({"filter":{"term":{"k":"a"}},"aggs":{},"aggregations":{}}),
            json!({"min":{"field":"n"},"max":{"field":"n"}}),
            json!({}),
            json!(7),
        ] {
            assert!(
                matches!(prepare(&json!({"x":agg})), Err(Fault::Refused(_))),
                "{agg}"
            );
        }
        assert!(prepare(&json!([])).is_err());
    }
}
