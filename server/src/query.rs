//! Translate the supported request shapes. An ignored condition would silently broaden results.
use super::{ApiError, Result, invalid};
use rustsearch_core::{Boolean, Clause, FieldType, Metric, MetricKind, Search, SearchResult, Sort};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub type Schema = BTreeMap<String, FieldType>;
pub type Object = Map<String, Value>;

pub fn object<'a>(value: &'a Value, allowed: &[&str]) -> Result<&'a Object> {
    let map = value
        .as_object()
        .ok_or_else(|| invalid("expected object"))?;
    if map.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid("unsupported parameter"));
    }
    Ok(map)
}

pub fn single(value: &Value) -> Result<(&str, &Value)> {
    let map = value
        .as_object()
        .filter(|v| v.len() == 1)
        .ok_or_else(|| invalid("expected exactly one field"))?;
    map.iter()
        .next()
        .map(|(k, v)| (k.as_str(), v))
        .ok_or_else(|| invalid("missing field"))
}

pub fn string(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid("expected a non-empty string"))
}

fn number(value: &Value) -> Result<usize> {
    value
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| invalid("invalid count"))
}

pub fn mappings(value: &Value) -> Result<Schema> {
    object(value, &["mappings"])?;
    object(&value["mappings"], &["properties"])?;
    let mut schema = Schema::new();
    add_properties(&mut schema, "", &value["mappings"]["properties"])?;
    Ok(schema)
}

fn add_properties(schema: &mut Schema, prefix: &str, properties: &Value) -> Result<()> {
    let fields = properties
        .as_object()
        .filter(|v| !v.is_empty() && v.len() <= 256)
        .ok_or_else(|| invalid("expected 1 to 256 properties"))?;
    for (name, spec) in fields {
        let path = format!("{prefix}{name}");
        if path.len() > 128 || path.split('.').count() > 16 || name.is_empty() {
            return Err(invalid("invalid property path"));
        }
        if spec.get("properties").is_some() {
            let item = object(spec, &["type", "properties"])?;
            if item.get("type").is_some_and(|v| v != "object") {
                return Err(invalid("expected object mapping"));
            }
            add_properties(schema, &format!("{path}."), &spec["properties"])?;
        } else {
            let item = object(spec, &["type", "fields"])?;
            let kind = serde_json::from_value(spec["type"].clone())
                .map_err(|_| invalid("unsupported field type"))?;
            if let Some(sub) = item.get("fields")
                && (kind != FieldType::Text
                    || sub != &json!({"keyword":{"type":"keyword"}})
                    || schema
                        .insert(format!("{path}.keyword"), FieldType::Keyword)
                        .is_some())
            {
                return Err(invalid("expected unique keyword subfield on text"));
            }
            if schema.insert(path, kind).is_some() || schema.len() > 256 {
                return Err(invalid("expected at most 256 unique fields"));
            }
        }
    }
    Ok(())
}

pub fn describe(schema: &Schema) -> Value {
    let mut mapping = json!({"properties":{}});
    for (name, kind) in schema {
        let mut current = &mut mapping;
        let mut path = name.split('.').peekable();
        while let Some(part) = path.next() {
            let branch = if current.get("type").is_some() {
                "fields"
            } else {
                "properties"
            };
            current = &mut current[branch][part];
            if path.peek().is_none() {
                *current = json!({"type":kind});
            }
        }
    }
    mapping
}

fn leaf(clause: &Value) -> Result<Clause> {
    let (kind, body) = single(clause)?;
    if kind == "match_all" {
        object(body, &[])?;
        return Ok(Clause::All);
    }
    if kind == "multi_match" {
        object(body, &["fields", "query"])?;
        let fields = body["fields"]
            .as_array()
            .filter(|v| (1..=256).contains(&v.len()))
            .ok_or_else(|| invalid("expected 1 to 256 fields"))?;
        return Ok(Clause::Match(
            fields
                .iter()
                .map(|v| string(v).map(str::to_owned))
                .collect::<Result<_>>()?,
            string(&body["query"])?.to_owned(),
        ));
    }
    let (field, value) = single(body)?;
    match kind {
        "match" => return Ok(Clause::Match(vec![field.into()], string(value)?.into())),
        "match_phrase" | "prefix" | "wildcard" => {
            let key = if kind == "match_phrase" {
                "query"
            } else {
                "value"
            };
            let text = if value.is_object() {
                object(value, &[key])?;
                string(&value[key])?
            } else {
                string(value)?
            };
            return Ok(match kind {
                "match_phrase" => Clause::Phrase(field.into(), text.into()),
                "prefix" => Clause::Prefix(field.into(), text.into()),
                _ => Clause::Wildcard(field.into(), text.into()),
            });
        }
        "ids" if field == "values" && value.is_array() => {}
        "terms" if value.is_array() => {}
        "term" if value.is_string() || value.is_boolean() || value.is_number() => {}
        "range" if !object(value, &["lt", "gt", "lte", "gte"])?.is_empty() => {}
        _ => return Err(invalid("unsupported leaf query or invalid parameters")),
    }
    let name = if kind == "ids" { "_id" } else { field };
    Ok(Clause::Condition(name.into(), value.clone()))
}

fn boolean(q: &Value) -> Result<Boolean> {
    let ("bool", body) = single(q)? else {
        return Ok(Boolean {
            must: vec![leaf(q)?],
            ..Boolean::default()
        });
    };
    let body = object(
        body,
        &[
            "must",
            "filter",
            "must_not",
            "should",
            "minimum_should_match",
        ],
    )?;
    let group = |name: &str| -> Result<Vec<Clause>> {
        match body.get(name) {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) if (1..=32).contains(&items.len()) => {
                items.iter().map(leaf).collect()
            }
            Some(Value::Array(_)) => Err(invalid("expected 1 to 32 clauses")),
            Some(item) => Ok(vec![leaf(item)?]),
        }
    };
    Ok(Boolean {
        must: group("must")?,
        filter: group("filter")?,
        should: group("should")?,
        must_not: group("must_not")?,
        minimum_should_match: body.get("minimum_should_match").map(number).transpose()?,
    })
}

pub struct Terms {
    pub name: String,
    pub field: String,
    pub size: usize,
    cardinality_name: Option<String>,
}

fn aggregations(body: &Object) -> Result<Option<&Value>> {
    match (body.get("aggs"), body.get("aggregations")) {
        (Some(_), Some(_)) => Err(invalid("duplicate aggregations")),
        (short, long) => Ok(short.or(long)),
    }
}

// One shared grouping field keeps all bucket counts on the same reader generation.
fn cardinality(agg: &Object, search: &mut Search) -> Result<Option<String>> {
    let Some(nested) = aggregations(agg)? else {
        return Ok(None);
    };
    let (name, spec) = single(nested)?;
    if matches!(name, "key" | "key_as_string" | "doc_count") || name.trim().is_empty() {
        return Err(invalid("invalid sub-aggregation name"));
    }
    object(spec, &["cardinality"])?;
    object(&spec["cardinality"], &["field"])?;
    let group = string(&spec["cardinality"]["field"])?;
    if search.distinct_by.is_some() {
        return Err(invalid("cannot combine distinct_by and cardinality"));
    }
    if search
        .cardinality
        .as_deref()
        .is_some_and(|field| field != group)
    {
        return Err(invalid("only one cardinality field is supported per query"));
    }
    search.cardinality = Some(group.to_owned());
    Ok(Some(name.to_owned()))
}

pub fn parse(input: &Value, count: bool) -> Result<(Search, Vec<Terms>)> {
    let allowed: &[&str] = if count {
        &["query"]
    } else {
        &[
            "query",
            "from",
            "size",
            "sort",
            "aggs",
            "aggregations",
            "distinct_by",
        ]
    };
    let body = object(input, allowed)?;
    let mut search = Search {
        boolean: body.get("query").map(boolean).transpose()?,
        ..Search::default()
    };
    search.size = if count {
        0
    } else {
        body.get("size").map(number).transpose()?.unwrap_or(10)
    };
    search.from = body.get("from").map(number).transpose()?.unwrap_or(0);
    search.distinct_by = body
        .get("distinct_by")
        .map(string)
        .transpose()?
        .map(str::to_owned);
    if let Some(sort) = body.get("sort") {
        let item = match sort.as_array() {
            Some(v) if v.len() == 1 => &v[0],
            Some(_) => return Err(invalid("expected one sort field")),
            None => sort,
        };
        let (field, direction) = single(item)?;
        let order = if direction.is_object() {
            object(direction, &["order"])?;
            string(&direction["order"])?
        } else {
            string(direction)?
        };
        let desc = match order {
            "asc" => false,
            "desc" => true,
            _ => return Err(invalid("expected asc or desc")),
        };
        search.sort = Some(Sort {
            field: field.to_owned(),
            desc,
        });
    }
    let mut terms = Vec::new();
    if let Some(aggs) = aggregations(body)? {
        let aggs = aggs
            .as_object()
            .filter(|v| v.len() <= 16)
            .ok_or_else(|| invalid("expected at most 16 aggregations"))?;
        for (name, agg) in aggs {
            if agg.get("terms").is_none() {
                let (kind, options) = single(agg)?;
                let kind = serde_json::from_value(Value::String(kind.into()))
                    .map_err(|_| invalid("unsupported aggregation"))?;
                object(options, &["field"])?;
                let field = string(&options["field"])?.to_owned();
                search.metrics.insert(name.clone(), Metric { field, kind });
                continue;
            }
            let definition = object(agg, &["terms", "aggs", "aggregations"])?;
            let cardinality_name = cardinality(definition, &mut search)?;
            let opts = object(&agg["terms"], &["field", "size"])?;
            let field = string(&agg["terms"]["field"])?.to_owned();
            let size = opts.get("size").map(number).transpose()?.unwrap_or(10);
            if !(1..=10000).contains(&size) {
                return Err(invalid("invalid terms size"));
            }
            if !search.facets.contains(&field) {
                search.facets.push(field.clone());
            }
            terms.push(Terms {
                name: name.clone(),
                cardinality_name,
                field,
                size,
            });
        }
    }
    Ok((search, terms))
}

/// Typed response keys identify the result variant to the Java client. Prefix
/// labels before execution so repeated child names count toward the output budget.
pub fn type_keys(search: &mut Search, terms: &mut [Terms], schema: &Schema) -> Result<()> {
    if terms
        .iter()
        .any(|term| schema.get(&term.field) != Some(&FieldType::Keyword))
    {
        return Err(invalid("typed terms require a keyword field"));
    }
    for term in terms {
        term.name.insert_str(0, "sterms#");
        if let Some(child) = &mut term.cardinality_name {
            child.insert_str(0, "cardinality#");
        }
    }
    search.metrics = std::mem::take(&mut search.metrics)
        .into_iter()
        .map(|(mut name, metric)| {
            let prefix = match metric.kind {
                MetricKind::Avg => "avg#",
                MetricKind::Min => "min#",
                MetricKind::Max => "max#",
                MetricKind::Sum => "sum#",
                MetricKind::ValueCount => "value_count#",
                MetricKind::Stats => "stats#",
            };
            name.insert_str(0, prefix);
            (name, metric)
        })
        .collect();
    Ok(())
}

pub fn output(
    index: &str,
    mut result: SearchResult,
    terms: Vec<Terms>,
    took: u128,
) -> Result<Value> {
    let hits: Vec<_> = result
        .hits
        .drain(..)
        .map(|h| json!({"_index":index,"_id":h.id,"_score":h.score,"_source":h.source}))
        .collect();
    let mut out = json!({"took":took,"_shards":super::shards(),"timed_out":false,"hits":{"total":{"value":result.total,"relation":"eq"},"hits":hits}});
    if !terms.is_empty() || !result.metrics.is_empty() {
        let mut aggs: Object = result.metrics.into_iter().collect();
        let counts = if terms.iter().any(|term| term.cardinality_name.is_some()) {
            &result.variant_facets
        } else {
            &result.facets
        };
        let mut label_budget = 16usize * 1024 * 1024;
        for term in terms {
            let mut buckets: Vec<_> = counts
                .get(&term.field)
                .ok_or(ApiError::internal())?
                .iter()
                .collect();
            let grouped = result.facets.get(&term.field).ok_or(ApiError::internal())?;
            buckets.sort_unstable_by(|(a, ac), (b, bc)| bc.cmp(ac).then(a.cmp(b)));
            let other: u64 = buckets.iter().skip(term.size).map(|(_, n)| **n).sum();
            // A field may be requested repeatedly and the sub-aggregation name
            // appears in every emitted bucket. Bound both before cloning.
            let child_bytes = term.cardinality_name.as_ref().map_or(0, String::len);
            for (key, _) in buckets.iter().take(term.size) {
                label_budget = label_budget
                    .checked_sub(key.len() + child_bytes)
                    .ok_or_else(|| invalid("bucket labels exceed 16 MiB, request fewer buckets"))?;
            }
            let buckets: Vec<_> = buckets
                .into_iter()
                .take(term.size)
                .map(|(key, n)| {
                    let mut bucket = json!({"key":key,"doc_count":n});
                    if let Some(name) = &term.cardinality_name {
                        bucket[name] = json!({"value":grouped.get(key).copied().unwrap_or(0)});
                    }
                    bucket
                })
                .collect();
            aggs.insert(
                term.name,
                json!({"buckets":buckets,"sum_other_doc_count":other}),
            );
        }
        out["aggregations"] = Value::Object(aggs);
    }
    Ok(out)
}
