//! Translate the supported request shapes. An ignored condition would silently broaden results.
use super::{ApiError, Result, invalid};
use rustsearch_core::{FieldType, Search, SearchResult, Sort};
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

fn condition(search: &mut Search, clause: &Value) -> Result<()> {
    let (kind, body) = single(clause)?;
    let (name, value) = single(body)?;
    match kind {
        "ids" if name == "values" && value.is_array() => {}
        "terms" if value.is_array() => {}
        "term" if value.is_string() || value.is_boolean() || value.is_number() => {}
        "range" if !object(value, &["lt", "gt", "lte", "gte"])?.is_empty() => {}
        _ => return Err(invalid("expected term, terms, ids or range")),
    }
    let name = if kind == "ids" { "_id" } else { name };
    if search
        .filters
        .insert(name.to_owned(), value.clone())
        .is_some()
    {
        return Err(invalid("combine bounds on one field into a single range"));
    }
    Ok(())
}

fn text_clause(search: &mut Search, clause: &Value) -> Result<()> {
    let (kind, body) = single(clause)?;
    match kind {
        "match_all" => {
            object(body, &[])?;
        }
        "match" => {
            let (field, value) = single(body)?;
            search.fields.push(field.to_owned());
            search.q = string(value)?.to_owned();
        }
        "multi_match" => {
            object(body, &["fields", "query"])?;
            let fields = body["fields"]
                .as_array()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| invalid("expected fields list"))?;
            search.fields = fields
                .iter()
                .map(|v| string(v).map(str::to_owned))
                .collect::<Result<_>>()?;
            search.q = string(&body["query"])?.to_owned();
        }
        "range" | "term" | "terms" | "ids" => condition(search, clause)?,
        _ => return Err(invalid("unsupported query type")),
    }
    Ok(())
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
    let mut search = Search::default();
    if let Some(q) = body.get("query") {
        if let ("bool", clauses) = single(q)? {
            let clauses = object(clauses, &["must", "filter"])?;
            if let Some(must) = clauses.get("must") {
                match must.as_array() {
                    Some(m) if m.len() == 1 => text_clause(&mut search, &m[0])?,
                    Some(_) => return Err(invalid("only one must clause is supported")),
                    None => text_clause(&mut search, must)?,
                }
            }
            if let Some(filters) = clauses.get("filter") {
                if let Some(items) = filters.as_array() {
                    for item in items {
                        condition(&mut search, item)?;
                    }
                } else {
                    condition(&mut search, filters)?;
                }
            }
        } else {
            text_clause(&mut search, q)?;
        }
    }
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
            .ok_or_else(|| invalid("expected at most 16 terms aggregations"))?;
        for (name, agg) in aggs {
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
    let mut out = json!({"took":took,"timed_out":false,"hits":{"total":{"value":result.total,"relation":"eq"},"hits":hits}});
    if !terms.is_empty() {
        let mut aggs = Object::new();
        let counts = if terms.iter().any(|term| term.cardinality_name.is_some()) {
            &result.variant_facets
        } else {
            &result.facets
        };
        for term in terms {
            let mut buckets: Vec<_> = counts
                .get(&term.field)
                .ok_or(ApiError::internal())?
                .iter()
                .collect();
            let grouped = result.facets.get(&term.field).ok_or(ApiError::internal())?;
            buckets.sort_unstable_by(|(a, ac), (b, bc)| bc.cmp(ac).then(a.cmp(b)));
            let other: u64 = buckets.iter().skip(term.size).map(|(_, n)| **n).sum();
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
