//! Translate the supported request shapes. An ignored condition would silently broaden results.
use super::{ApiError, Result, invalid};
use rustsearch_core::analyze::{EN_NAME, FOLD_NAME, NL_NAME};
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
        // A dotted sibling must not inject extra fields into a nested mapping.
        if name.split_once('.').is_some_and(|(first, _)| {
            fields
                .get(first)
                .is_some_and(|parent| parent["type"] == "nested")
        }) {
            return Err(invalid("declare nested children under properties"));
        }
        if spec["type"] == "knn_vector" {
            object(spec, &["type", "dimension"])?;
            let n = number(&spec["dimension"])?
                .try_into()
                .map_err(|_| invalid("invalid vector dimension"))?;
            if !prefix.is_empty() || schema.insert(path, FieldType::Vector(n)).is_some() {
                return Err(invalid("expected one top-level vector field"));
            }
        } else if spec["type"] == "nested" {
            object(spec, &["type", "properties"])?;
            if !prefix.is_empty() || name.contains('.') {
                return Err(invalid("nested paths must be top-level fields"));
            }
            let children = spec["properties"]
                .as_object()
                .filter(|items| (1..=16).contains(&items.len()))
                .ok_or_else(|| invalid("expected 1 to 16 nested properties"))?;
            for (child, definition) in children {
                if child.contains('.')
                    || !matches!(
                        definition["type"].as_str(),
                        Some("keyword" | "long" | "boolean")
                    )
                {
                    return Err(invalid(
                        "expected direct keyword, long or boolean nested fields",
                    ));
                }
            }
            schema.insert(path.clone(), FieldType::Nested);
            add_properties(schema, &format!("{path}."), &spec["properties"])?;
        } else if spec.get("properties").is_some() {
            let item = object(spec, &["type", "properties"])?;
            if item.get("type").is_some_and(|v| v != "object") {
                return Err(invalid("expected object mapping"));
            }
            add_properties(schema, &format!("{path}."), &spec["properties"])?;
        } else {
            let item = object(spec, &["type", "fields", "analyzer"])?;
            string(&spec["type"])?;
            let kind: FieldType = serde_json::from_value(spec["type"].clone())
                .map_err(|_| invalid("unsupported field type"))?;
            let kind = match (kind, item.get("analyzer")) {
                (FieldType::Text, Some(value)) if value == FOLD_NAME => FieldType::FoldedText,
                (FieldType::Text, Some(value)) if value == NL_NAME => FieldType::DutchText,
                (FieldType::Text, Some(value)) if value == EN_NAME => FieldType::EnglishText,
                (FieldType::FoldedText | FieldType::DutchText | FieldType::EnglishText, _)
                | (_, Some(_)) => {
                    return Err(invalid("expected a supported analyzer on text"));
                }
                (kind, None) => kind,
            };
            if let Some(sub) = item.get("fields")
                && (!kind.is_text()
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
            let branch = if current["type"] == "text" {
                "fields"
            } else {
                "properties"
            };
            current = &mut current[branch][part];
            if path.peek().is_none() {
                *current = match kind {
                    FieldType::FoldedText => {
                        json!({"type":"text","analyzer":FOLD_NAME})
                    }
                    FieldType::DutchText => json!({"type":"text","analyzer":NL_NAME}),
                    FieldType::EnglishText => json!({"type":"text","analyzer":EN_NAME}),
                    FieldType::Vector(n) => json!({"type":"knn_vector","dimension":n}),
                    _ => json!({"type":kind}),
                };
            }
        }
    }
    mapping
}

/// Take the boost out of a clause. In terms and ids it stands next to the
/// field, where a field can have the same name.
fn unboosted(clause: &Value) -> Result<Option<(Value, f64)>> {
    let (kind, body) = single(clause)?;
    let holder = match kind {
        "match_all" | "exists" | "multi_match" => Some(body),
        "terms" | "ids" => Some(body).filter(|body| body.as_object().is_some_and(|b| b.len() > 1)),
        "match" | "match_phrase" | "term" | "range" => Some(single(body)?.1),
        _ => None,
    };
    let Some(boost) = holder.and_then(|holder| holder.get("boost")) else {
        return Ok(None);
    };
    let weight = boost
        .as_f64()
        .filter(|n| (0.0..=100.0).contains(n))
        .ok_or_else(|| invalid("expected boost from 0 to 100"))?;
    let mut clause = clause.clone();
    let mut holder = &mut clause[kind];
    if matches!(kind, "match" | "match_phrase" | "term" | "range") {
        holder = holder
            .as_object_mut()
            .and_then(|fields| fields.values_mut().next())
            .ok_or_else(ApiError::internal)?;
    }
    if let Some(holder) = holder.as_object_mut() {
        holder.remove("boost");
    }
    Ok(Some((clause, weight)))
}

fn leaf(clause: &Value) -> Result<Clause> {
    match unboosted(clause)? {
        Some((clause, weight)) => Ok(Clause::Boosted(Box::new(plain(&clause)?), weight)),
        None => plain(clause),
    }
}

fn plain(clause: &Value) -> Result<Clause> {
    let (kind, body) = single(clause)?;
    if kind == "match_all" {
        object(body, &[])?;
        return Ok(Clause::All);
    }
    if kind == "match_none" {
        object(body, &[])?;
        return Ok(Clause::None);
    }
    if kind == "exists" {
        object(body, &["field"])?;
        return Ok(Clause::Exists(string(&body["field"])?.to_owned()));
    }
    if kind == "function_score" {
        object(body, &["query", "boost_mode", "weight"])?;
        if body["boost_mode"] != "replace" {
            return Err(invalid("function_score requires boost_mode replace"));
        }
        let weight = body["weight"]
            .as_f64()
            .filter(|n| (0.001..=100.0).contains(n))
            .ok_or_else(|| invalid("expected weight from 0.001 to 100"))?;
        object(&body["query"], &["term"])?;
        let (field, value) = single(&body["query"]["term"])?;
        if !(value.is_number() || value.is_string() || value.is_boolean()) {
            return Err(invalid("expected a scalar term"));
        }
        return Ok(Clause::WeightedTerm {
            field: field.to_owned(),
            value: value.clone(),
            weight,
        });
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
    let value = if kind == "term" && value.is_object() {
        object(value, &["value"])?;
        &value["value"]
    } else {
        value
    };
    match kind {
        "match_bool_prefix" | "match" => {
            let (query, all, minimum) = if value.is_object() {
                let allowed: &[&str] = if kind == "match" {
                    &[
                        "query",
                        "operator",
                        "minimum_should_match",
                        "rustsearch_bm25",
                    ]
                } else {
                    &["query", "operator"]
                };
                let options = object(value, allowed)?;
                let all = match options.get("operator").map(string).transpose()? {
                    None => false,
                    Some(op) if op.eq_ignore_ascii_case("or") => false,
                    Some(op) if op.eq_ignore_ascii_case("and") => true,
                    _ => return Err(invalid("operator must be AND or OR")),
                };
                (
                    string(&value["query"])?,
                    all,
                    options.get("minimum_should_match"),
                )
            } else {
                (string(value)?, false, None)
            };
            if kind == "match" {
                if let Some(rule) = minimum {
                    // Validate syntax before execution of a multi-search.
                    rustsearch_core::minimum_should_match(rule, 64)?;
                }
                if let Some(tuning) = value.get("rustsearch_bm25") {
                    object(tuning, &["k1", "b"])?;
                    let required = || invalid("rustsearch_bm25 requires numeric k1 and b");
                    let params = rustsearch_core::Bm25 {
                        k1: tuning["k1"].as_f64().ok_or_else(required)?,
                        b: tuning["b"].as_f64().ok_or_else(required)?,
                    };
                    params.validate()?;
                    return Ok(Clause::MatchBm25 {
                        field: field.to_owned(),
                        query: query.to_owned(),
                        all,
                        minimum: minimum.cloned(),
                        params,
                    });
                }
                return Ok(Clause::MatchOperator {
                    field: field.to_owned(),
                    query: query.to_owned(),
                    all,
                    minimum: minimum.cloned(),
                });
            }
            if query.len() > 256 {
                return Err(invalid("autocomplete exceeds 256 bytes"));
            }
            return Ok(Clause::MatchBoolPrefix {
                field: field.to_owned(),
                query: query.to_owned(),
                all,
            });
        }
        "fuzzy" => {
            let options = object(
                value,
                &[
                    "value",
                    "fuzziness",
                    "prefix_length",
                    "transpositions",
                    "max_expansions",
                ],
            )?;
            let spec = rustsearch_core::Fuzzy {
                value: string(&value["value"])?.to_owned(),
                fuzziness: u8::try_from(number(&value["fuzziness"])?)
                    .map_err(|_| invalid("expected 0 to 2 edits"))?,
                prefix_length: options
                    .get("prefix_length")
                    .map(number)
                    .transpose()?
                    .unwrap_or(0),
                transpositions: options
                    .get("transpositions")
                    .map(|v| {
                        v.as_bool()
                            .ok_or_else(|| invalid("expected boolean transpositions"))
                    })
                    .transpose()?
                    .unwrap_or(true),
                max_expansions: options
                    .get("max_expansions")
                    .map(number)
                    .transpose()?
                    .unwrap_or(50),
            };
            spec.validate()?;
            return Ok(Clause::Fuzzy(field.to_owned(), spec));
        }
        "match_phrase" if value.is_object() => {
            let options = object(value, &["query", "slop"])?;
            let text = string(&value["query"])?;
            let slop = options.get("slop").map(number).transpose()?.unwrap_or(0);
            return Ok(match slop {
                0 => Clause::Phrase(field.into(), text.into()),
                1..=8 => Clause::Proximity(field.into(), text.into(), slop as u8),
                _ => return Err(invalid("expected slop between 0 and 8")),
            });
        }
        "match_phrase" | "prefix" | "wildcard" | "regexp" => {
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
                "regexp" => Clause::Regexp(field.into(), text.into()),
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

fn meters(raw: &str) -> Option<f64> {
    if raw.len() > 32 {
        return None;
    }
    let (number, scale) = if let Some(n) = raw.strip_suffix("km") {
        (n, 1000.)
    } else {
        (raw.strip_suffix('m')?, 1.)
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    if !digits(number)
        && !number
            .split_once('.')
            .is_some_and(|(a, b)| digits(a) && digits(b))
    {
        return None;
    }
    Some(number.parse::<f64>().ok()? * scale)
}

fn filter_clause(clause: &Value) -> Result<Clause> {
    for (name, param, kind) in [
        ("has_child", "type", "child"),
        ("has_parent", "parent_type", "parent"),
    ] {
        if let Some(body) = clause.get(name) {
            object(clause, &[name])?;
            object(body, &[param, "query"])?;
            if body[param] != kind {
                return Err(invalid("unsupported relation type"));
            }
            let query = &body["query"];
            object(query, &["term"])?;
            let (field, value) = single(&query["term"])?;
            return Ok(Clause::Related {
                child_query: kind == "child",
                field: field.into(),
                value: string(value)?.into(),
            });
        }
    }
    if let Some(geo) = clause.get("geo_distance") {
        object(clause, &["geo_distance"])?;
        let bad = || invalid("expected distance in m or km and one field with lat and lon");
        let body = geo
            .as_object()
            .filter(|obj| obj.len() == 2)
            .ok_or_else(bad)?;
        let meters = geo["distance"].as_str().and_then(meters).ok_or_else(bad)?;
        let (field, point) = body
            .iter()
            .find(|(k, _)| *k != "distance")
            .ok_or_else(bad)?;
        object(point, &["lat", "lon"])?;
        return Ok(Clause::GeoDistance(rustsearch_core::GeoDistance {
            field: field.clone(),
            meters,
            lat: point["lat"].as_f64().ok_or_else(bad)?,
            lon: point["lon"].as_f64().ok_or_else(bad)?,
        }));
    }
    let Some(body) = clause.get("nested") else {
        return leaf(clause);
    };
    object(clause, &["nested"])?;
    object(body, &["path", "score_mode", "query"])?;
    let path = string(&body["path"])?;
    if path.contains('.') || path.len() > 128 || body["score_mode"] != "none" {
        return Err(invalid(
            "expected a top-level nested path and score_mode none",
        ));
    }
    let predicate = |item: &Value| -> Result<Clause> {
        let (kind, condition) = single(item)?;
        let (field, value) = single(condition)?;
        if !matches!(field.split_once('.'), Some((parent, child)) if parent == path && !child.is_empty() && !child.contains('.'))
        {
            return Err(invalid(
                "nested filters require a direct field under the selected path",
            ));
        }
        match kind {
            "term" if value.is_string() || value.is_boolean() || value.is_i64() => (),
            "range" => {
                let bounds = object(value, &["gt", "gte", "lt", "lte"])?;
                if bounds.is_empty() || !bounds.values().all(Value::is_i64) {
                    return Err(invalid("expected integer range bounds"));
                }
            }
            _ => {
                return Err(invalid(
                    "nested filters support term and integer range only",
                ));
            }
        }
        Ok(Clause::Condition(field.into(), value.clone()))
    };
    let filter = match single(&body["query"])? {
        ("bool", options) => {
            object(options, &["filter"])?;
            match &options["filter"] {
                Value::Array(items) if (1..=8).contains(&items.len()) => {
                    items.iter().map(predicate).collect::<Result<_>>()?
                }
                Value::Array(_) => return Err(invalid("expected 1 to 8 nested filters")),
                item => vec![predicate(item)?],
            }
        }
        _ => vec![predicate(&body["query"])?],
    };
    Ok(Clause::Nested {
        path: path.into(),
        filter,
    })
}

/// A clause that holds other queries: bool, constant_score or dis_max. The
/// engine checks depth, the total number of clauses and which clauses may
/// occur below the outermost level.
fn inner(clause: &Value, depth: usize) -> Result<Option<Clause>> {
    let Some((kind, body)) = ["bool", "constant_score", "dis_max"]
        .iter()
        .find_map(|kind| Some((*kind, clause.get(*kind)?)))
    else {
        return Ok(None);
    };
    object(clause, &[kind])?;
    if depth >= Boolean::MAX_DEPTH {
        return Err(invalid(
            "at most 5 levels of bool, constant_score and dis_max",
        ));
    }
    let held = |query: &Value| -> Result<Boolean> {
        if let Some(body) = query.get("bool") {
            object(query, &["bool"])?;
            return groups(body, depth + 1);
        }
        let clause = match inner(query, depth + 1)? {
            Some(clause) => clause,
            None => leaf(query)?,
        };
        Ok(Boolean {
            must: vec![clause],
            ..Boolean::default()
        })
    };
    let factor = |value: Option<&Value>, default: f64, most: f64| -> Result<f64> {
        value.map_or(Ok(default), |value| {
            value
                .as_f64()
                .filter(|n| (0.0..=most).contains(n))
                .ok_or_else(|| invalid("expected boost from 0 to 100 or tie_breaker from 0 to 1"))
        })
    };
    Ok(Some(match kind {
        "bool" => Clause::Bool(Box::new(groups(body, depth + 1)?)),
        "constant_score" => {
            let options = object(body, &["filter", "boost"])?;
            Clause::ConstantScore {
                filter: Box::new(held(&body["filter"])?),
                weight: factor(options.get("boost"), 1.0, 100.0)?,
            }
        }
        _ => {
            let options = object(body, &["queries", "tie_breaker"])?;
            let queries = body["queries"]
                .as_array()
                .filter(|list| (1..=Boolean::MAX_CLAUSES).contains(&list.len()))
                .ok_or_else(|| invalid("expected 1 to 32 queries"))?;
            Clause::DisMax {
                queries: queries.iter().map(held).collect::<Result<_>>()?,
                tie_breaker: factor(options.get("tie_breaker"), 0.0, 1.0)?,
            }
        }
    }))
}

fn boolean(q: &Value) -> Result<Boolean> {
    if ["nested", "geo_distance", "has_child", "has_parent"]
        .iter()
        .any(|key| q.get(*key).is_some())
    {
        return Ok(Boolean {
            filter: vec![filter_clause(q)?],
            ..Boolean::default()
        });
    }
    let ("bool", body) = single(q)? else {
        let clause = match inner(q, 1)? {
            Some(clause) => clause,
            None => leaf(q)?,
        };
        let parsed = Boolean {
            must: vec![clause],
            ..Boolean::default()
        };
        parsed.bounded()?;
        return Ok(parsed);
    };
    let parsed = groups(body, 1)?;
    parsed.bounded()?;
    Ok(parsed)
}

fn groups(body: &Value, depth: usize) -> Result<Boolean> {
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
        let parse = |item: &Value| -> Result<Clause> {
            if let Some(nested) = inner(item, depth)? {
                return Ok(nested);
            }
            if name == "filter" {
                filter_clause(item)
            } else {
                leaf(item)
            }
        };
        match body.get(name) {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) if (1..=32).contains(&items.len()) => {
                items.iter().map(parse).collect()
            }
            Some(Value::Array(_)) => Err(invalid("expected 1 to 32 clauses")),
            Some(item) => Ok(vec![parse(item)?]),
        }
    };
    let should = group("should")?;
    let minimum_should_match = body
        .get("minimum_should_match")
        .map(|rule| rustsearch_core::minimum_should_match(rule, should.len()))
        .transpose()?;
    Ok(Boolean {
        must: group("must")?,
        filter: group("filter")?,
        should,
        must_not: group("must_not")?,
        minimum_should_match,
    })
}

pub(super) mod bucket;
pub enum Projection {
    Terms(Terms),
    Pipeline(bucket::Pipeline),
    Series(bucket::Series),
}
pub struct Terms {
    pub name: String,
    pub field: String,
    pub size: usize,
    cardinality_name: Option<String>,
}

pub(super) fn composite(name: &str, agg: &Value) -> Result<rustsearch_core::Composite> {
    object(agg, &["composite"])?;
    let opts = object(&agg["composite"], &["size", "sources", "after"])?;
    let [source] = opts
        .get("sources")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    else {
        return Err(invalid("expected one composite source"));
    };
    let (label, definition) = single(source)?;
    object(definition, &["terms"])?;
    let terms = object(&definition["terms"], &["field", "order"])?;
    if terms.get("order").is_some_and(|order| order != "asc") {
        return Err(invalid("composite supports only ascending order"));
    }
    let field = string(&definition["terms"]["field"])?;
    let size = opts.get("size").map(number).transpose()?.unwrap_or(10);
    let after = opts
        .get("after")
        .map(|cursor| {
            let (key, value) = single(cursor)?;
            value
                .as_str()
                .filter(|s| key == label && s.len() <= 8192)
                .map(str::to_owned)
                .ok_or_else(|| invalid("expected after with one matching keyword key"))
        })
        .transpose()?;
    if name.trim().is_empty()
        || name.len() > 128
        || label.trim().is_empty()
        || label.len() > 128
        || field.len() > 128
    {
        return Err(invalid("expected composite names of 1 to 128 bytes"));
    }
    Ok(rustsearch_core::Composite {
        name: name.to_owned(),
        source: label.to_owned(),
        field: field.to_owned(),
        size,
        after,
    })
}

pub(super) fn nested_aggregation(
    name: &str,
    agg: &Value,
) -> Result<rustsearch_core::NestedAggregation> {
    let definition = object(agg, &["nested", "aggs", "aggregations"])?;
    object(&agg["nested"], &["path"])?;
    let path = string(&agg["nested"]["path"])?;
    if name.trim().is_empty() || name.len() > 128 {
        return Err(invalid(
            "expected a nested aggregation name of 1 to 128 bytes",
        ));
    }
    let terms = if let Some(children) = aggregations(definition)? {
        let (child, spec) = single(children)?;
        if child.trim().is_empty() || child.len() > 128 || child == "doc_count" {
            return Err(invalid("invalid nested terms name"));
        }
        object(spec, &["terms"])?;
        let options = object(&spec["terms"], &["field", "size"])?;
        let field = string(&spec["terms"]["field"])?;
        let size = options.get("size").map(number).transpose()?.unwrap_or(10);
        if !(1..=1000).contains(&size) {
            return Err(invalid("nested terms size must be 1 to 1000"));
        }
        Some(rustsearch_core::NestedTerms {
            name: child.to_owned(),
            field: field.to_owned(),
            size,
        })
    } else {
        None
    };
    Ok(rustsearch_core::NestedAggregation {
        name: name.to_owned(),
        path: path.to_owned(),
        terms,
    })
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
    let options = object(&spec["cardinality"], &["field", "rustsearch_values"])?;
    // A router combines the values of several shards into one exact count.
    let values = match options.get("rustsearch_values") {
        None => false,
        Some(values) => values
            .as_bool()
            .ok_or_else(|| invalid("expected a boolean rustsearch_values"))?,
    };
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
    search.distinct_values |= values;
    Ok(Some(name.to_owned()))
}

const METRICS: [&str; 7] = [
    "avg",
    "min",
    "max",
    "sum",
    "value_count",
    "stats",
    "cardinality",
];

fn scalar_metric(kind: &str, options: &Value) -> Result<MetricKind> {
    if kind == "cardinality" {
        let options = object(options, &["field", "rustsearch_values"])?;
        // A router combines the values of several shards into one exact count.
        let values = options.get("rustsearch_values").map(|values| {
            values
                .as_bool()
                .ok_or_else(|| invalid("expected a boolean rustsearch_values"))
        });
        return Ok(MetricKind::Cardinality {
            values: values.transpose()?.unwrap_or(false),
        });
    }
    object(options, &["field"])?;
    match kind {
        "avg" => Ok(MetricKind::Avg),
        "min" => Ok(MetricKind::Min),
        "max" => Ok(MetricKind::Max),
        "sum" => Ok(MetricKind::Sum),
        "value_count" => Ok(MetricKind::ValueCount),
        "stats" => Ok(MetricKind::Stats),
        _ => Err(invalid("unsupported aggregation")),
    }
}

fn filter_aggregation(
    agg: &Value,
    remaining: &mut usize,
) -> Result<rustsearch_core::FilterAggregation> {
    let spec = object(agg, &["filter", "aggs", "aggregations"])?;
    object(&agg["filter"], &["term"])?;
    let (field, term) = single(&agg["filter"]["term"])?;
    let value = term
        .as_str()
        .filter(|s| (1..=8192).contains(&s.len()))
        .ok_or_else(|| invalid("expected a keyword term of 1 to 8192 bytes"))?;
    Ok(rustsearch_core::FilterAggregation {
        field: field.into(),
        value: value.into(),
        metrics: child_metrics(aggregations(spec)?, remaining)?,
    })
}

fn child_metrics(
    children: Option<&Value>,
    remaining: &mut usize,
) -> Result<BTreeMap<String, Metric>> {
    let mut metrics = BTreeMap::new();
    if let Some(children) = children {
        let children = children
            .as_object()
            .ok_or_else(|| invalid("expected child metrics"))?;
        *remaining = remaining
            .checked_sub(children.len())
            .ok_or_else(|| invalid("at most 16 child metrics in all buckets combined"))?;
        for (name, child) in children {
            if name.trim().is_empty() || name == "doc_count" {
                return Err(invalid("invalid child metric name"));
            }
            let (kind, options) = single(child)?;
            let kind = scalar_metric(kind, options)?;
            metrics.insert(
                name.clone(),
                Metric {
                    field: string(&options["field"])?.into(),
                    kind,
                },
            );
        }
    }
    Ok(metrics)
}

/// Terms with an order or numeric metrics, ranges, and histograms with
/// numeric metrics. None for what is counted in another way: other
/// histograms, and terms alone or with one distinct count.
pub(super) fn group(
    agg: &Value,
    remaining: &mut usize,
) -> Result<Option<rustsearch_core::GroupAggregation>> {
    use rustsearch_core::{GroupAggregation, GroupBy};
    if agg.get("range").is_some() {
        let spec = object(agg, &["range", "aggs", "aggregations"])?;
        object(&agg["range"], &["field", "ranges"])?;
        let ranges = agg["range"]["ranges"]
            .as_array()
            .filter(|ranges| (1..=64).contains(&ranges.len()))
            .ok_or_else(|| invalid("expected 1 to 64 ranges"))?;
        return Ok(Some(GroupAggregation {
            field: string(&agg["range"]["field"])?.to_owned(),
            by: GroupBy::Ranges(ranges.iter().map(range).collect::<Result<_>>()?),
            metrics: child_metrics(aggregations(spec)?, remaining)?,
        }));
    }
    for (kind, parse) in [
        ("histogram", histogram as fn(&Value) -> Result<MetricKind>),
        ("date_histogram", date_histogram),
    ] {
        let Some(options) = agg.get(kind) else {
            continue;
        };
        let children = aggregations(agg.as_object().ok_or_else(|| invalid("expected object"))?)?;
        let measured = children.and_then(Value::as_object).is_some_and(|list| {
            list.values()
                .any(|child| METRICS.iter().any(|metric| child.get(*metric).is_some()))
        });
        if !measured {
            return Ok(None);
        }
        object(agg, &[kind, "aggs", "aggregations"])?;
        return Ok(Some(GroupAggregation {
            by: GroupBy::Histogram(parse(options)?),
            field: string(&options["field"])?.to_owned(),
            metrics: child_metrics(children, remaining)?,
        }));
    }
    if let Some(by) = filters(agg)? {
        let spec = object(
            agg,
            &["filter", "filters", "missing", "aggs", "aggregations"],
        )?;
        return Ok(Some(GroupAggregation {
            field: match by {
                GroupBy::Missing => string(&agg["missing"]["field"])?.to_owned(),
                _ => String::new(),
            },
            by,
            metrics: child_metrics(aggregations(spec)?, remaining)?,
        }));
    }
    if agg.get("terms").is_none() {
        return Ok(None);
    }
    let spec = object(agg, &["terms", "aggs", "aggregations"])?;
    let options = object(&agg["terms"], &["field", "size", "order"])?;
    let children = aggregations(spec)?;
    // One distinct count without an order is made with the facets.
    let plain = children.and_then(Value::as_object).is_none_or(|list| {
        list.is_empty()
            || (list.len() == 1 && list.values().any(|v| v.get("cardinality").is_some()))
    });
    if options.get("order").is_none() && plain {
        return Ok(None);
    }
    let metrics = child_metrics(children, remaining)?;
    let order = bucket_order(options.get("order"), &metrics)?;
    order.validate(&metrics)?;
    let size = options.get("size").map(number).transpose()?.unwrap_or(10);
    if !(1..=10_000).contains(&size) {
        return Err(invalid("invalid terms size"));
    }
    Ok(Some(GroupAggregation {
        field: string(&agg["terms"]["field"])?.to_owned(),
        by: GroupBy::Terms { size, order },
        metrics,
    }))
}

/// A filter by any exact query, several named ones, or the documents without
/// a value. None for the filter by one keyword, which is counted elsewhere.
fn filters(agg: &Value) -> Result<Option<rustsearch_core::GroupBy>> {
    use rustsearch_core::GroupBy;
    let kinds = ["filter", "filters", "missing"];
    let mut asked = kinds.iter().filter(|kind| agg.get(**kind).is_some());
    let (Some(kind), None) = (asked.next(), asked.next()) else {
        return Ok(None);
    };
    let options = &agg[*kind];
    Ok(Some(match *kind {
        "missing" => {
            object(options, &["field"])?;
            GroupBy::Missing
        }
        "filters" => {
            object(options, &["filters"])?;
            let named = options["filters"]
                .as_object()
                .filter(|named| (1..=16).contains(&named.len()))
                .ok_or_else(|| invalid("expected 1 to 16 named filters"))?;
            let mut filters = BTreeMap::new();
            for (name, filter) in named {
                if name.trim().is_empty() || name.len() > 128 {
                    return Err(invalid("expected filter names of 1 to 128 bytes"));
                }
                filters.insert(name.clone(), boolean(filter)?);
            }
            GroupBy::Filters(filters)
        }
        _ => {
            if let Some(term) = options.get("term")
                && single(term)?.1.is_string()
            {
                return Ok(None);
            }
            GroupBy::Filter(boolean(options)?)
        }
    }))
}

fn range(item: &Value) -> Result<rustsearch_core::NumberRange> {
    let options = object(item, &["key", "from", "to"])?;
    let bound = |name: &str| options.get(name).map(exact_number).transpose();
    let (from, to) = (bound("from")?, bound("to")?);
    if from.is_none() && to.is_none() {
        return Err(invalid("a range requires from or to"));
    }
    let shown = |bound: Option<f64>| bound.map_or("*".to_owned(), bucket::label);
    Ok(rustsearch_core::NumberRange {
        key: match options.get("key") {
            Some(key) => string(key)?.to_owned(),
            None => format!("{}-{}", shown(from), shown(to)),
        },
        from,
        to,
    })
}

fn bucket_order(
    order: Option<&Value>,
    metrics: &BTreeMap<String, Metric>,
) -> Result<rustsearch_core::BucketOrder> {
    use rustsearch_core::{BucketOrder, OrderBy};
    let one = |item: &Value| -> Result<BucketOrder> {
        let (path, direction) = single(item)?;
        let desc = match direction.as_str() {
            Some("asc") => false,
            Some("desc") => true,
            _ => return Err(invalid("expected asc or desc")),
        };
        let by = match path {
            "_count" => OrderBy::Count,
            "_key" => OrderBy::Key,
            name if metrics.contains_key(name) => OrderBy::Metric(name.to_owned(), None),
            _ => {
                let (name, part) = path
                    .rsplit_once('.')
                    .ok_or_else(|| invalid("order names no child metric"))?;
                OrderBy::Metric(name.to_owned(), Some(part.to_owned()))
            }
        };
        Ok(BucketOrder { by, desc })
    };
    match order {
        None => Ok(BucketOrder {
            by: OrderBy::Count,
            desc: true,
        }),
        Some(Value::Array(items)) => match items.as_slice() {
            [item] => one(item),
            // Equal buckets follow in this order anyway.
            [item, tie] if *tie == json!({"_key": "asc"}) => one(item),
            _ => Err(invalid(
                "expected one order, optionally followed by _key ascending",
            )),
        },
        Some(item) => one(item),
    }
}

fn minimum_count(opts: &Object) -> Result<u64> {
    Ok(opts
        .get("min_doc_count")
        .map(|v| {
            v.as_u64()
                .ok_or_else(|| invalid("expected an unsigned minimum document count"))
        })
        .transpose()?
        .unwrap_or(0))
}

fn offset_minutes(zone: &Value) -> Result<i16> {
    let s = string(zone)?;
    if s == "UTC" {
        return Ok(0);
    }
    let bad = || invalid("expected UTC or a signed HH:MM offset up to 18:00");
    let [sign @ (b'+' | b'-'), a, b, b':', c, d] = s.as_bytes() else {
        return Err(bad());
    };
    let pair = |a: u8, b: u8| -> Result<i16> {
        if !a.is_ascii_digit() || !b.is_ascii_digit() {
            return Err(bad());
        }
        Ok(i16::from(a - b'0') * 10 + i16::from(b - b'0'))
    };
    let minutes = pair(*c, *d)?;
    let total = pair(*a, *b)? * 60 + minutes;
    if minutes >= 60 || total > 1080 {
        return Err(bad());
    }
    Ok(if *sign == b'-' { -total } else { total })
}

pub(super) fn date_histogram(options: &Value) -> Result<MetricKind> {
    use rustsearch_core::DateInterval;
    let opts = object(
        options,
        &[
            "field",
            "calendar_interval",
            "fixed_interval",
            "time_zone",
            "min_doc_count",
        ],
    )?;
    if let Some(zone) = opts.get("time_zone")
        && zone.as_str().is_some_and(|s| s.contains('/'))
    {
        if opts.contains_key("fixed_interval")
            || !matches!(
                opts.get("calendar_interval").and_then(Value::as_str),
                Some("day" | "1d")
            )
        {
            return Err(invalid(
                "named time zones require calendar_interval day or 1d",
            ));
        }
        let zone = serde::Deserialize::deserialize(zone)
            .map_err(|_| invalid("unsupported named time zone"))?;
        return Ok(MetricKind::DateHistogramNamedDay {
            zone,
            min_doc_count: minimum_count(opts)?,
        });
    }
    let offset_minutes = opts
        .get("time_zone")
        .map(offset_minutes)
        .transpose()?
        .unwrap_or(0);
    let interval = match (opts.get("calendar_interval"), opts.get("fixed_interval")) {
        (Some(calendar), None) => match string(calendar)? {
            "minute" | "1m" => DateInterval::FixedMillis(60_000),
            "hour" | "1h" => DateInterval::FixedMillis(3_600_000),
            "day" | "1d" => DateInterval::FixedMillis(86_400_000),
            "week" | "1w" => DateInterval::Week,
            "month" | "1M" => DateInterval::Month,
            "quarter" | "1q" => DateInterval::Quarter,
            "year" | "1y" => DateInterval::Year,
            _ => return Err(invalid("unsupported calendar interval")),
        },
        (None, Some(fixed)) => {
            let value = string(fixed)?;
            let invalid_width = || invalid("expected 1 to 1000000 followed by ms, s, m, h or d");
            let boundary = value
                .find(|c: char| !c.is_ascii_digit())
                .ok_or_else(invalid_width)?;
            let (amount, unit) = value.split_at(boundary);
            let scale = match unit {
                "ms" => 1,
                "s" => 1000,
                "m" => 60_000,
                "h" => 3_600_000,
                "d" => 86_400_000,
                _ => return Err(invalid_width()),
            };
            let count = amount
                .parse::<i64>()
                .ok()
                .filter(|n| (1..=1_000_000).contains(n))
                .ok_or_else(invalid_width)?;
            DateInterval::FixedMillis(count * scale)
        }
        _ => {
            return Err(invalid(
                "expected exactly one calendar_interval or fixed_interval",
            ));
        }
    };
    let min_doc_count = minimum_count(opts)?;
    Ok(if offset_minutes == 0 {
        MetricKind::DateHistogram {
            interval,
            min_doc_count,
        }
    } else {
        MetricKind::DateHistogramOffset {
            interval,
            min_doc_count,
            offset_minutes,
        }
    })
}

fn exact_number(value: &Value) -> Result<f64> {
    value
        .as_f64()
        .filter(|_| value.is_f64() || value.as_i64().is_some_and(|n| n.unsigned_abs() < (1 << 53)))
        .ok_or_else(|| invalid("expected a number within precision limits"))
}

pub(super) fn histogram(options: &Value) -> Result<MetricKind> {
    let opts = object(
        options,
        &["field", "interval", "min_doc_count", "extended_bounds"],
    )?;
    let interval = exact_number(&options["interval"])?;
    let min_doc_count = minimum_count(opts)?;
    let extended_bounds = opts
        .get("extended_bounds")
        .map(|v| -> Result<_> {
            object(v, &["min", "max"])?;
            Ok([exact_number(&v["min"])?, exact_number(&v["max"])?])
        })
        .transpose()?;
    Ok(MetricKind::Histogram {
        interval,
        min_doc_count,
        extended_bounds,
    })
}

fn sort_field(item: &Value) -> Result<Sort> {
    // A bare field name sorts ascending.
    if let Value::String(field) = item {
        return Ok(Sort {
            field: field.clone(),
            desc: false,
        });
    }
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
    Ok(Sort {
        field: field.to_owned(),
        desc,
    })
}

pub fn parse(input: &Value, count: bool) -> Result<(Search, Vec<Projection>)> {
    let allowed: &[&str] = if count {
        &["query"]
    } else {
        &[
            "query",
            "from",
            "size",
            "sort",
            "search_after",
            "collapse",
            "aggs",
            "aggregations",
            "distinct_by",
            "post_filter",
        ]
    };
    let body = object(input, allowed)?;
    let mut search = Search {
        boolean: body.get("query").map(boolean).transpose()?,
        post_filter: body.get("post_filter").map(boolean).transpose()?,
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
        let item = match sort.as_array().map(Vec::as_slice) {
            Some([item]) => item,
            Some([item, tie]) => {
                let tie = sort_field(tie)?;
                if tie.field != "_id" || tie.desc {
                    return Err(invalid("expected _id ascending as the second sort field"));
                }
                let after = body
                    .get("search_after")
                    .map(|key| {
                        let Some([value, id]) = key.as_array().map(Vec::as_slice) else {
                            return Err(invalid("expected search_after [integer, id]"));
                        };
                        let value = value
                            .as_i64()
                            .ok_or_else(|| invalid("expected a signed integer cursor key"))?;
                        let id = id
                            .as_str()
                            .ok_or_else(|| invalid("expected a string cursor ID"))?;
                        rustsearch_core::validate_id(id)?;
                        Ok((value, id.to_owned()))
                    })
                    .transpose()?;
                search.cursor = Some(rustsearch_core::Cursor { after });
                item
            }
            Some(_) => {
                return Err(invalid(
                    "expected one sort field and optional _id tie-breaker",
                ));
            }
            None => sort,
        };
        search.sort = Some(sort_field(item)?);
    }
    if body.contains_key("search_after") && search.cursor.is_none() {
        return Err(invalid("search_after requires an explicit _id tie-breaker"));
    }
    if let Some(collapse) = body.get("collapse") {
        object(collapse, &["field", "inner_hits"])?;
        if let Some(inner) = collapse.get("inner_hits") {
            object(inner, &["name", "size", "sort", "_source"])?;
            if inner["_source"] != false
                || body.get("sort") != inner.get("sort")
                || inner.get("sort").is_none()
            {
                return Err(invalid(
                    "inner_hits requires _source false and the outer sort",
                ));
            }
            search.inner_hits = Some((string(&inner["name"])?.to_owned(), number(&inner["size"])?));
        }
        if body.contains_key("aggs") || body.contains_key("aggregations") {
            return Err(invalid("collapse does not support aggregations"));
        }
        search.collapse = Some(string(&collapse["field"])?.to_owned());
    }
    let mut projections = Vec::new();
    if let Some(aggs) = aggregations(body)? {
        let aggs = aggs
            .as_object()
            .filter(|v| v.len() <= 16)
            .ok_or_else(|| invalid("expected at most 16 aggregations"))?;
        let mut remaining = 16usize;
        for (name, agg) in aggs {
            if agg.get("nested").is_some() {
                if aggs.len() != 1 {
                    return Err(invalid("nested must be the only top-level aggregation"));
                }
                search.nested_aggregation = Some(nested_aggregation(name, agg)?);
                continue;
            }
            if agg.get("composite").is_some() {
                if aggs.len() != 1 {
                    return Err(invalid("composite must be the only aggregation"));
                }
                search.composite = Some(composite(name, agg)?);
                continue;
            }
            if let Some(group) = group(agg, &mut remaining)? {
                search.groups.insert(name.clone(), group);
                continue;
            }
            if agg.get("filter").is_some() {
                let filter = filter_aggregation(agg, &mut remaining)?;
                search.filter_aggregations.insert(name.clone(), filter);
                continue;
            }
            if agg.get("terms").is_none() {
                let (kind, options) = if let Some(options) = agg.get("histogram") {
                    let spec = object(agg, &["histogram", "aggs", "aggregations"])?;
                    if let Some(children) = aggregations(spec)? {
                        if options
                            .get("min_doc_count")
                            .is_some_and(|v| v.as_u64() != Some(0))
                        {
                            return Err(invalid("histogram pipelines require min_doc_count zero"));
                        }
                        projections.push(Projection::Series(bucket::Series::parse(
                            name,
                            children,
                            &mut remaining,
                        )?));
                    }
                    ("histogram", options)
                } else {
                    single(agg)?
                };
                if let Some(pipeline) = bucket::Pipeline::parse(name, kind, options, aggs)? {
                    projections.push(Projection::Pipeline(pipeline));
                    continue;
                }
                let kind = if kind == "histogram" {
                    histogram(options)?
                } else if kind == "date_histogram" {
                    date_histogram(options)?
                } else {
                    scalar_metric(kind, options)?
                };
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
            projections.push(Projection::Terms(Terms {
                name: name.clone(),
                cardinality_name,
                field,
                size,
            }));
        }
    }
    Ok((search, projections))
}

/// Typed response keys identify the result variant to the Java client. Prefix
/// labels before execution so repeated child names count toward the output budget.
pub fn type_keys(
    search: &mut Search,
    projections: &mut [Projection],
    schema: &Schema,
) -> Result<()> {
    for projection in projections {
        match projection {
            Projection::Pipeline(pipeline) => pipeline.type_keys(),
            Projection::Series(series) => series.type_keys(),
            Projection::Terms(term) => {
                if schema.get(&term.field) != Some(&FieldType::Keyword) {
                    return Err(invalid("typed terms require a keyword field"));
                }
                term.name.insert_str(0, "sterms#");
                if let Some(child) = &mut term.cardinality_name {
                    child.insert_str(0, "cardinality#");
                }
            }
        }
    }
    if let Some(group) = &mut search.nested_aggregation {
        group.name.insert_str(0, "nested#");
        if let Some(child) = &mut group.terms {
            child.name.insert_str(0, "sterms#");
        }
    }
    if let Some(page) = &mut search.composite {
        page.name.insert_str(0, "composite#");
    }
    type_metrics(&mut search.metrics);
    search.filter_aggregations = std::mem::take(&mut search.filter_aggregations)
        .into_iter()
        .map(|(mut name, mut filter)| {
            name.insert_str(0, "filter#");
            type_metrics(&mut filter.metrics);
            (name, filter)
        })
        .collect();
    search.groups = std::mem::take(&mut search.groups)
        .into_iter()
        .map(|(mut name, mut group)| {
            use rustsearch_core::{BucketOrder, GroupBy, OrderBy};
            if let GroupBy::Terms {
                order:
                    BucketOrder {
                        by: OrderBy::Metric(child, _),
                        ..
                    },
                ..
            } = &mut group.by
                && let Some(metric) = group.metrics.get(child)
            {
                child.insert_str(0, type_prefix(metric.kind));
            }
            name.insert_str(
                0,
                match group.by {
                    GroupBy::Terms { .. } => "sterms#",
                    GroupBy::Ranges(_) => "range#",
                    GroupBy::Histogram(kind) => type_prefix(kind),
                    GroupBy::Missing => "missing#",
                    GroupBy::Filter(_) => "filter#",
                    GroupBy::Filters(_) => "filters#",
                },
            );
            type_metrics(&mut group.metrics);
            (name, group)
        })
        .collect();
    Ok(())
}

fn type_prefix(kind: MetricKind) -> &'static str {
    match kind {
        MetricKind::Avg => "avg#",
        MetricKind::Min => "min#",
        MetricKind::Max => "max#",
        MetricKind::Sum => "sum#",
        MetricKind::ValueCount => "value_count#",
        MetricKind::Stats => "stats#",
        MetricKind::Cardinality { .. } => "cardinality#",
        MetricKind::Histogram { .. } => "histogram#",
        MetricKind::DateHistogram { .. }
        | MetricKind::DateHistogramOffset { .. }
        | MetricKind::DateHistogramNamedDay { .. } => "date_histogram#",
    }
}

fn type_metrics(metrics: &mut BTreeMap<String, Metric>) {
    *metrics = std::mem::take(metrics)
        .into_iter()
        .map(|(mut name, metric)| {
            name.insert_str(0, type_prefix(metric.kind));
            (name, metric)
        })
        .collect();
}

pub fn output(
    request: &Search,
    index: &str,
    mut result: SearchResult,
    projections: Vec<Projection>,
    took: u128,
) -> Result<Value> {
    let hits: Vec<_> = result
        .hits
        .drain(..)
        .map(|h| {
            let mut row = json!({"_index":index,"_id":h.id,"_score":h.score});
            row["_source"] = h.source;
            if let (Some(field), Some(key)) = (&request.collapse, h.collapse_key) {
                row["fields"] = json!({ (field): [key] });
            }
            if let (Some((name,_)),Some(group))=(&request.inner_hits,h.members) {
                let inner:Vec<_>=group.keys.into_iter().map(|(n,id)|json!({
                    "_index":index,"_id":id,"_score":null,"sort":[n,id]
                })).collect();
                row["inner_hits"]=json!({(name):{"hits":{"total":{"value":group.total,"relation":"eq"},"max_score":null,"hits":inner}}});
            }
            if let Some(value) = h.sort_value {
                row["sort"] = json!([value]);
                row["_score"] = Value::Null;
            }
            if let Some(keys) = h.sort {
                row["sort"] = if request.sort.is_some() && request.cursor.is_none() {
                    json!([keys.0])
                } else {
                    json!(keys)
                };
                row["_score"] = Value::Null;
            }
            row
        })
        .collect();
    let mut out = json!({"took":took,"_shards":super::shards(),"timed_out":false,"hits":{"total":{"value":result.total,"relation":"eq"},"hits":hits}});
    if request.uses_candidates() {
        out["_rustsearch"] = json!({"approximate":true});
    }
    if !projections.is_empty() || !result.metrics.is_empty() {
        let mut aggs: Object = result.metrics.into_iter().collect();
        let counts = if request.cardinality.is_some() {
            &result.variant_facets
        } else {
            &result.facets
        };
        let mut label_budget = 16usize * 1024 * 1024;
        for projection in projections {
            let term = match projection {
                Projection::Pipeline(pipeline) => {
                    pipeline.append(&mut aggs)?;
                    continue;
                }
                Projection::Series(series) => {
                    series.append(&mut aggs, &mut label_budget)?;
                    continue;
                }
                Projection::Terms(term) => term,
            };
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
            let none = std::collections::BTreeSet::new();
            let listed = result.distinct_values.get(&term.field);
            for (key, _) in buckets.iter().take(term.size) {
                let listed_bytes: usize = listed
                    .filter(|_| term.cardinality_name.is_some())
                    .and_then(|buckets| buckets.get(*key))
                    .map_or(0, |values| values.iter().map(|value| value.len() + 3).sum());
                label_budget = label_budget
                    .checked_sub(key.len() + child_bytes + listed_bytes)
                    .ok_or_else(|| invalid("bucket labels exceed 16 MiB, request fewer buckets"))?;
            }
            let buckets: Vec<_> = buckets
                .into_iter()
                .take(term.size)
                .map(|(key, n)| {
                    let mut bucket = json!({"key":key,"doc_count":n});
                    if let Some(name) = &term.cardinality_name {
                        bucket[name] = json!({"value":grouped.get(key).copied().unwrap_or(0)});
                        if request.distinct_values {
                            let values = listed.and_then(|buckets| buckets.get(key));
                            bucket[name]["values"] = json!(values.unwrap_or(&none));
                        }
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

#[cfg(test)]
mod explicit_term {
    use super::*;

    #[test]
    fn only_a_single_scalar_value_is_supported() {
        for value in [json!("00042"), json!(false), json!(42), json!(3.5)] {
            let query = json!({"term":{"code":{"value":value}}});
            assert!(
                matches!(leaf(&query), Ok(Clause::Condition(name,v)) if name=="code" && v==value)
            );
        }
        for options in [
            json!({}),
            json!({"value":null}),
            json!({"value":[]}),
            json!({"value":{"gt":1}}),
            json!({"value":"x","boost":101}),
            json!({"value":"x","case_insensitive":true}),
        ] {
            assert!(leaf(&json!({"term":{"code":options}})).is_err());
        }
    }
}
