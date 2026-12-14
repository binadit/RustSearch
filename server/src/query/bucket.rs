//! Sibling pipeline reductions over already materialized histogram counts.
//! The parent request caps us at 16 aggregations and 1024 buckets per source.
use super::{ApiError, Object, Result, invalid, object, string};
use serde_json::{Value, json};

enum Kind {
    Sum,
    Average,
    Minimum,
    Maximum,
}

pub struct Pipeline {
    name: String,
    source: String,
    kind: Kind,
}

impl Pipeline {
    pub(super) fn parse(
        name: &str,
        kind: &str,
        options: &Value,
        siblings: &Object,
    ) -> Result<Option<Self>> {
        let kind = match kind {
            "sum_bucket" => Kind::Sum,
            "avg_bucket" => Kind::Average,
            "min_bucket" => Kind::Minimum,
            "max_bucket" => Kind::Maximum,
            _ => return Ok(None),
        };
        object(options, &["buckets_path"])?;
        let source = string(&options["buckets_path"])?
            .strip_suffix(">_count")
            .filter(|s| {
                (1..=128).contains(&s.len())
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
            .ok_or_else(|| invalid("expected a direct histogram>_count path"))?;
        if siblings
            .get(source)
            .and_then(|v| v.get("histogram"))
            .is_none()
        {
            return Err(invalid("bucket path requires a sibling numeric histogram"));
        }
        Ok(Some(Self {
            name: name.to_owned(),
            source: source.to_owned(),
            kind,
        }))
    }
    pub(super) fn type_keys(&mut self) {
        self.source.insert_str(0, "histogram#");
        self.name.insert_str(
            0,
            match self.kind {
                Kind::Sum | Kind::Average => "simple_value#",
                Kind::Minimum | Kind::Maximum => "bucket_metric_value#",
            },
        );
    }
    pub(super) fn append(self, aggs: &mut Object) -> Result<()> {
        let buckets = aggs
            .get(&self.source)
            .and_then(|source| source["buckets"].as_array())
            .ok_or_else(ApiError::internal)?;
        let mut sum = 0u64;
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
                Kind::Minimum => best.is_none_or(|n| count < n),
                Kind::Maximum => best.is_none_or(|n| count > n),
            };
            if better {
                keys.clear();
                best = Some(count);
            }
            if best == Some(count) {
                let key = bucket["key"].as_f64().ok_or_else(ApiError::internal)?;
                keys.push(label(key));
            }
        }
        let value = match self.kind {
            Kind::Sum => json!({"value":sum as f64}),
            Kind::Average => {
                json!({"value":(!buckets.is_empty()).then(||sum as f64 / buckets.len() as f64)})
            }
            Kind::Minimum | Kind::Maximum => json!({"value":best.map(|n|n as f64),"keys":keys}),
        };
        aggs.insert(self.name, value);
        Ok(())
    }
}

// Java-style double labels include a decimal point even on whole numbers.
fn label(value: f64) -> String {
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
