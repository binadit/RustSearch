//! Local ingest definitions. A single immutable definition is pinned per request.
mod convert;
mod labels;
use super::{
    ApiError, Catalog, Result, admission, invalid, parse_json,
    pipelines::{self, Definition},
    query, worker,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, RawQuery, State},
    http::{HeaderMap, Method},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
const MAX: usize = 1024 * 1024;
pub(super) type Pipelines = pipelines::Store<Pipeline>;
pub(super) struct Pipeline {
    definition: Value,
    steps: Vec<Step>,
}
struct Step {
    field: String,
    ignore_missing: bool,
    op: Op,
}
enum Op {
    Labels(labels::Labels, Option<String>),
    Trim,
    Lower,
    Upper,
    Rename(String),
    Convert(convert::Kind, Option<String>),
    Remove,
    Set(Value),
}

fn field(v: &Value) -> Result<String> {
    let s = query::string(v)?;
    if s == "@timestamp" {
        return Ok(s.to_owned());
    }
    if s.len() > 128
        || !s.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return Err(invalid("expected a simple top-level field name"));
    }
    Ok(s.to_owned())
}
impl Definition for Pipeline {
    const FILE: &'static str = ".ingest.json";
    const KIND: &'static str = "ingest pipeline";
    fn definition(&self) -> &Value {
        &self.definition
    }
    fn parse(definition: Value) -> Result<Self> {
        pipelines::validate(&definition, "processors")?;
        let processors = definition["processors"]
            .as_array()
            .filter(|v| (1..=16).contains(&v.len()))
            .ok_or_else(|| invalid("expected 1 to 16 processors"))?;
        let mut steps = Vec::new();
        for processor in processors {
            let (name, params) = query::single(processor)?;
            let keys: &[&str] = match name {
                "split" => &["field", "separator", "target_field", "ignore_missing"],
                "join" => &["field", "separator", "target_field"],
                "convert" => &["field", "type", "target_field", "ignore_missing"],
                "rename" => &["field", "target_field", "ignore_missing"],
                "set" => &["field", "value"],
                _ => &["field", "ignore_missing"],
            };
            let args = query::object(params, keys)?;
            let ignore_missing = match args.get("ignore_missing") {
                None => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| invalid("expected boolean ignore_missing"))?,
            };
            let op = match name {
                "convert" => Op::Convert(
                    convert::Kind::parse(&params["type"])?,
                    args.get("target_field").map(field).transpose()?,
                ),
                "split" | "join" => Op::Labels(
                    labels::Labels::parse(name, &params["separator"])?,
                    args.get("target_field").map(field).transpose()?,
                ),
                "trim" => Op::Trim,
                "lowercase" => Op::Lower,
                "uppercase" => Op::Upper,
                "remove" => Op::Remove,
                "rename" => Op::Rename(field(&params["target_field"])?),
                "set" => {
                    let v = &params["value"];
                    if !(v.is_boolean()
                        || v.is_number()
                        || v.as_str()
                            .is_some_and(|s| s.len() <= 1024 && !s.contains("{{")))
                    {
                        return Err(invalid(
                            "set requires a small literal string, number or boolean",
                        ));
                    }
                    Op::Set(v.clone())
                }
                _ => return Err(invalid("unsupported ingest processor")),
            };
            steps.push(Step {
                field: field(&params["field"])?,
                ignore_missing,
                op,
            });
        }
        Ok(Self { definition, steps })
    }
}
impl Pipeline {
    pub(super) fn bulk_source(&self, source: Value, remaining: &mut usize) -> Result<Value> {
        let doc = self.apply(source)?;
        let len = serde_json::to_vec(&doc)
            .map_err(|_| ApiError::internal())?
            .len();
        if len > MAX {
            return Err(invalid("pipeline output exceeds 1 MiB"));
        }
        *remaining = remaining.checked_sub(len).ok_or_else(|| {
            ApiError(
                axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                "content_too_long_exception",
                "pipeline output exceeds 8 MiB".into(),
            )
        })?;
        Ok(doc)
    }

    fn apply(&self, mut source: Value) -> Result<Value> {
        let doc = source
            .as_object_mut()
            .ok_or_else(|| invalid("expected object source"))?;
        let mut label_budget = labels::Budget::default();
        let mut budget = convert::Budget::default();
        for Step {
            field,
            ignore_missing,
            op,
        } in &self.steps
        {
            if let Op::Set(v) = op {
                doc.insert(field.clone(), v.clone());
                continue;
            }
            if *ignore_missing
                && (!doc.contains_key(field)
                    || (doc[field].is_null() && !matches!(op, Op::Remove | Op::Rename(_))))
            {
                continue;
            }
            if let Op::Labels(labels, target) = op {
                let input = doc
                    .get(field)
                    .ok_or_else(|| invalid("missing processor field"))?;
                let output = labels.apply(input, &mut label_budget)?;
                doc.insert(target.as_ref().unwrap_or(field).clone(), output);
                continue;
            }
            if let Op::Convert(kind, target) = op {
                let input = doc
                    .get(field)
                    .ok_or_else(|| invalid("missing processor field"))?;
                let output = kind.apply(input, &mut budget)?;
                doc.insert(target.as_ref().unwrap_or(field).clone(), output);
                continue;
            }
            let v = doc
                .remove(field)
                .ok_or_else(|| invalid("missing processor field"))?;
            match op {
                Op::Rename(target) => {
                    if doc.contains_key(target) || target == field {
                        return Err(invalid("target field already exists"));
                    }
                    doc.insert(target.clone(), v);
                }
                Op::Remove => (),
                _ => {
                    let s = v
                        .as_str()
                        .filter(|s| s.len() <= 65536)
                        .ok_or_else(|| invalid("expected a string of at most 64 KiB"))?;
                    let text = match op {
                        Op::Lower => s.to_lowercase(),
                        Op::Upper => s.to_uppercase(),
                        _ => s.trim_matches(|c| c <= ' ').to_owned(),
                    };
                    doc.insert(field.clone(), Value::String(text));
                }
            }
        }
        Ok(source)
    }
}

impl Pipelines {
    pub fn transform(&self, id: &str, bytes: &[u8]) -> Result<Bytes> {
        if bytes.len() > MAX {
            return Err(invalid("pipeline input exceeds 1 MiB"));
        }
        let pipeline = self.resolve(id)?;
        let source = pipeline.apply(parse_json(bytes)?)?;
        let output = serde_json::to_vec(&source).map_err(|_| ApiError::internal())?;
        if output.len() > MAX {
            return Err(invalid("pipeline output exceeds 1 MiB"));
        }
        Ok(output.into())
    }
}

fn simulate(c: &Catalog, name: Option<String>, body: Bytes) -> Result<Value> {
    let mut request = parse_json(&body)?;
    let pipeline = if let Some(id) = name {
        query::object(&request, &["docs"])?;
        c.ingest.get(&id)?
    } else {
        query::object(&request, &["docs", "pipeline"])?;
        Arc::new(Pipeline::parse(request["pipeline"].take())?)
    };
    let docs = request
        .get_mut("docs")
        .and_then(Value::as_array_mut)
        .filter(|docs| (1..=32).contains(&docs.len()))
        .ok_or_else(|| invalid("expected 1 to 32 documents"))?;
    for doc in docs.iter_mut() {
        let keys = query::object(doc, &["_index", "_id", "_source"])?;
        if !doc["_source"].is_object()
            || ["_index", "_id"]
                .iter()
                .any(|k| keys.get(*k).is_some_and(|s| !s.is_string()))
        {
            return Err(invalid(
                "expected document source and optional string metadata",
            ));
        }
        *doc = match pipeline.apply(doc["_source"].take()) {
            Ok(source) => {
                doc["_source"] = source;
                json!({"doc":doc})
            }
            Err(e) => json!({"error":{"type":e.1,"reason":e.2}}),
        };
    }
    Ok(json!({"docs":request["docs"].take()}))
}

async fn handle(
    State(c): State<Arc<Catalog>>,
    Path(params): Path<BTreeMap<String, String>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    method: Method,
    uri: axum::http::Uri,
    body: Bytes,
) -> Result<Response> {
    let name = pipelines::request_name(params, options, &headers)?;
    let slot = admission(&c.slots, &c.waiting, false).await?;
    worker(slot, move |_| {
        let value = if uri.path().ends_with("/_simulate") {
            simulate(&c, name, body)?
        } else {
            c.ingest.manage(&c, method, name, body)?
        };
        Ok(Json(value).into_response())
    })
    .await
}

pub(super) fn routes() -> Router<Arc<Catalog>> {
    Router::new()
        .route("/_ingest/pipeline", get(handle))
        .route(
            "/_ingest/pipeline/{id}",
            get(handle).put(handle).delete(handle),
        )
        .route("/_ingest/pipeline/_simulate", get(handle).post(handle))
        .route("/_ingest/pipeline/{id}/_simulate", get(handle).post(handle))
        .layer(DefaultBodyLimit::max(MAX))
}
