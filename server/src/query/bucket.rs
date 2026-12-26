//! Pipeline calculations over already materialized histogram counts.
//! The parent request caps us at 16 aggregations and 1024 buckets per source.
use super::{ApiError, Object, Result, invalid, object, string};
use serde_json::{Value, json};

#[derive(Debug)]
enum Kind {
    Sum,
    Average,
    Stats,
    Minimum,
    Maximum,
}

#[derive(Debug)]
pub struct Pipeline {
    name: String,
    source: String,
    kind: Kind,
    date_source: bool,
}

impl Pipeline {
    pub(crate) fn parse(
        name: &str,
        kind: &str,
        options: &Value,
        siblings: &Object,
    ) -> Result<Option<Self>> {
        let kind = match kind {
            "sum_bucket" => Kind::Sum,
            "avg_bucket" => Kind::Average,
            "stats_bucket" => Kind::Stats,
            "min_bucket" => Kind::Minimum,
            "max_bucket" => Kind::Maximum,
            _ => return Ok(None),
        };
        object(options, &["buckets_path"])?;
        let source = string(&options["buckets_path"])?
            .strip_suffix(">_count")
            .filter(|s| valid_name(s))
            .ok_or_else(|| invalid("expected a direct histogram>_count path"))?;
        let sibling = siblings
            .get(source)
            .ok_or_else(|| invalid("missing bucket source"))?;
        let date_source = sibling.get("date_histogram").is_some();
        if !date_source && sibling.get("histogram").is_none() {
            return Err(invalid("bucket path requires a sibling histogram"));
        }
        Ok(Some(Self {
            name: name.to_owned(),
            source: source.to_owned(),
            kind,
            date_source,
        }))
    }
    pub(super) fn type_keys(&mut self) {
        self.source.insert_str(
            0,
            if self.date_source {
                "date_histogram#"
            } else {
                "histogram#"
            },
        );
        self.name.insert_str(
            0,
            match self.kind {
                Kind::Sum | Kind::Average => "simple_value#",
                Kind::Stats => "stats_bucket#",
                Kind::Minimum | Kind::Maximum => "bucket_metric_value#",
            },
        );
    }
    pub(crate) fn append(self, aggs: &mut Object) -> Result<()> {
        let buckets = aggs
            .get(&self.source)
            .and_then(|source| source["buckets"].as_array())
            .ok_or_else(ApiError::internal)?;
        let mut sum = 0u64;
        let mut bounds: Option<(u64, u64)> = None;
        let mut best = None;
        let mut keys = Vec::new();
        for bucket in buckets {
            let count = bucket["doc_count"]
                .as_u64()
                .ok_or_else(ApiError::internal)?;
            // Each bucket contains at most 100,000 matching documents.
            sum += count;
            let better = match self.kind {
                Kind::Sum | Kind::Average => continue,
                Kind::Stats => {
                    let (low, high) = bounds.get_or_insert((count, count));
                    *low = (*low).min(count);
                    *high = (*high).max(count);
                    continue;
                }
                Kind::Minimum => best.is_none_or(|n| count < n),
                Kind::Maximum => best.is_none_or(|n| count > n),
            };
            if better {
                keys.clear();
                best = Some(count);
            }
            if best == Some(count) {
                keys.push(if self.date_source {
                    bucket["key_as_string"]
                        .as_str()
                        .ok_or_else(ApiError::internal)?
                        .to_owned()
                } else {
                    label(bucket["key"].as_f64().ok_or_else(ApiError::internal)?)
                });
            }
        }
        let average = || (!buckets.is_empty()).then_some(sum as f64 / buckets.len() as f64);
        let value = match self.kind {
            Kind::Sum => json!({"value":sum as f64}),
            Kind::Average => json!({"value":average()}),
            Kind::Stats => json!({
                "count":buckets.len(),"sum":sum as f64,"avg":average(),
                "min":bounds.map(|(low,_)|low as f64),
                "max":bounds.map(|(_,high)|high as f64)
            }),
            Kind::Minimum | Kind::Maximum => json!({"value":best.map(|n|n as f64),"keys":keys}),
        };
        aggs.insert(self.name, value);
        Ok(())
    }
}

// Java-style double labels include a decimal point even on whole numbers.
pub(super) fn label(value: f64) -> String {
    if value == 0.0 || (0.001..10_000_000.).contains(&value.abs()) {
        return format!("{value:?}");
    }
    let raw = format!("{value:e}");
    let Some((mantissa, exponent)) = raw.split_once('e') else {
        return raw;
    };
    let suffix = if mantissa.contains('.') { "" } else { ".0" };
    format!("{mantissa}{suffix}E{exponent}")
}

fn valid_name(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[derive(Debug)]
pub struct Series {
    source: String,
    running: Option<String>,
    change: Option<String>,
}

impl Series {
    pub(crate) fn parse(source: &str, children: &Value, remaining: &mut usize) -> Result<Self> {
        let children = children
            .as_object()
            .filter(|v| (1..=2).contains(&v.len()))
            .ok_or_else(|| invalid("expected one or two histogram child metrics"))?;
        *remaining = remaining
            .checked_sub(children.len())
            .ok_or_else(|| invalid("at most 16 filter and histogram child metrics combined"))?;
        let mut series = Self {
            source: source.to_owned(),
            running: None,
            change: None,
        };
        for (name, child) in children {
            if !valid_name(name) || matches!(name.as_str(), "doc_count" | "key" | "key_as_string") {
                return Err(invalid("invalid histogram child name"));
            }
            let (kind, options) = super::single(child)?;
            object(options, &["buckets_path"])?;
            if options["buckets_path"] != "_count" {
                return Err(invalid("expected a direct _count path"));
            }
            match kind {
                "cumulative_sum" if series.running.is_none() => series.running = Some(name.clone()),
                "derivative" if series.change.is_none() => series.change = Some(name.clone()),
                _ => {
                    return Err(invalid(
                        "expected at most one cumulative_sum and one derivative",
                    ));
                }
            }
        }
        Ok(series)
    }

    pub(super) fn type_keys(&mut self) {
        self.source.insert_str(0, "histogram#");
        if let Some(name) = &mut self.running {
            name.insert_str(0, "simple_value#");
        }
        if let Some(name) = &mut self.change {
            name.insert_str(0, "derivative#");
        }
    }

    pub(crate) fn append(self, aggs: &mut Object, budget: &mut usize) -> Result<()> {
        let buckets = aggs
            .get_mut(&self.source)
            .and_then(|v| v.get_mut("buckets"))
            .and_then(Value::as_array_mut)
            .ok_or_else(ApiError::internal)?;
        let bytes = self.running.as_ref().map_or(0, String::len) * buckets.len()
            + self.change.as_ref().map_or(0, String::len) * buckets.len().saturating_sub(1);
        *budget = budget
            .checked_sub(bytes)
            .ok_or_else(|| invalid("bucket labels exceed 16 MiB, request fewer buckets"))?;
        // At most 1,024 buckets of 100,000 documents each, exact even as doubles.
        let mut total = 0i64;
        let mut previous = None;
        for row in buckets {
            let count = row["doc_count"].as_i64().ok_or_else(ApiError::internal)?;
            total += count;
            if let Some(name) = &self.running {
                row[name] = json!({"value":total as f64});
            }
            if let (Some(name), Some(prev)) = (&self.change, previous) {
                row[name] = json!({"value":(count-prev) as f64});
            }
            previous = Some(count);
        }
        Ok(())
    }
}
