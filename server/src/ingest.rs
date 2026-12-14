//! Local ingest definitions. A single immutable definition is pinned per request.
use super::{
    ApiError, Catalog, Failure, Result, admission, invalid, parse_json, query, sync_directory,
    valid_name, worker,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    sync::{Arc, RwLock},
};

const FILE: &str = ".ingest.json";
const MAX: usize = 1024 * 1024;
type Map = BTreeMap<String, Arc<Pipeline>>;
pub(super) struct Pipelines(RwLock<Map>);
struct Pipeline {
    definition: Value,
    steps: Vec<Step>,
}
struct Step {
    field: String,
    ignore_missing: bool,
    op: Op,
}
enum Op {
    Trim,
    Lower,
    Upper,
    Rename(String),
    Remove,
    Set(Value),
}

fn field(v: &Value) -> Result<String> {
    let s = query::string(v)?;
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
impl Pipeline {
    fn parse(definition: Value) -> Result<Self> {
        let obj = query::object(&definition, &["processors", "description"])?;
        if obj.get("description").is_some_and(|s| !s.is_string())
            || serde_json::to_vec(&definition)
                .map_err(|_| ApiError::internal())?
                .len()
                > 16384
        {
            return Err(invalid(
                "expected a pipeline of at most 16 KiB with optional string description",
            ));
        }
        let processors = definition["processors"]
            .as_array()
            .filter(|v| (1..=16).contains(&v.len()))
            .ok_or_else(|| invalid("expected 1 to 16 processors"))?;
        let mut steps = Vec::new();
        for processor in processors {
            let (name, params) = query::single(processor)?;
            let keys: &[&str] = match name {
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

    fn apply(&self, mut source: Value) -> Result<Value> {
        let doc = source
            .as_object_mut()
            .ok_or_else(|| invalid("expected object source"))?;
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

fn missing() -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "resource_not_found_exception",
        "missing ingest pipeline".into(),
    )
}
impl Pipelines {
    pub fn load(dir: &std::path::Path) -> std::result::Result<Self, Failure> {
        let path = dir.join(FILE);
        let mut map = Map::new();
        match path.symlink_metadata() {
            Ok(m) if m.is_file() && m.len() <= MAX as u64 => {
                let definitions: BTreeMap<String, Value> =
                    serde_json::from_slice(&fs::read(path)?)?;
                for (name, value) in definitions {
                    if !valid_name(&name) || map.len() >= 64 {
                        return Err("invalid ingest catalog".into());
                    }
                    map.insert(
                        name,
                        Arc::new(Pipeline::parse(value).map_err(|_| "invalid ingest pipeline")?),
                    );
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err("invalid ingest catalog file".into()),
        }
        Ok(Self(RwLock::new(map)))
    }
    fn get(&self, id: &str) -> Result<Arc<Pipeline>> {
        self.0
            .read()
            .map_err(|_| ApiError::internal())?
            .get(id)
            .cloned()
            .ok_or_else(missing)
    }
    pub fn transform(&self, id: &str, bytes: &[u8]) -> Result<Bytes> {
        if bytes.len() > MAX {
            return Err(invalid("pipeline input exceeds 1 MiB"));
        }
        let pipeline = self.get(id).map_err(|e| {
            if e.0 == StatusCode::NOT_FOUND {
                invalid("unknown ingest pipeline")
            } else {
                e
            }
        })?;
        let source = pipeline.apply(parse_json(bytes)?)?;
        let output = serde_json::to_vec(&source).map_err(|_| ApiError::internal())?;
        if output.len() > MAX {
            return Err(invalid("pipeline output exceeds 1 MiB"));
        }
        Ok(output.into())
    }
}

fn definitions(items: &Map) -> BTreeMap<&str, &Value> {
    items
        .iter()
        .map(|(k, p)| (k.as_str(), &p.definition))
        .collect()
}

fn manage(c: &Catalog, method: Method, name: Option<String>, body: Bytes) -> Result<Value> {
    if method != Method::PUT && !body.is_empty() {
        return Err(invalid("unexpected pipeline body"));
    }
    if matches!(method, Method::GET | Method::HEAD) {
        if let Some(id) = name {
            let pipeline = c.ingest.get(&id)?;
            return Ok(json!({id:pipeline.definition}));
        }
        let items = c.ingest.0.read().map_err(|_| ApiError::internal())?;
        return Ok(json!(definitions(&items)));
    }
    c.mirror.require_writer()?;
    let id = name.ok_or_else(missing)?;
    let _edit = c
        .creating
        .try_lock()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "busy", "catalog busy".into()))?;
    let mut next = c.ingest.0.read().map_err(|_| ApiError::internal())?.clone();
    if method == Method::PUT {
        next.insert(id, Arc::new(Pipeline::parse(parse_json(&body)?)?));
    } else {
        next.remove(&id).ok_or_else(missing)?;
    }
    let mut tmp = tempfile::NamedTempFile::new_in(&c.dir)?;
    serde_json::to_writer(&mut tmp, &definitions(&next)).map_err(|_| ApiError::internal())?;
    if next.len() > 64 || tmp.as_file().metadata()?.len() > MAX as u64 {
        return Err(invalid("ingest catalog full"));
    }
    tmp.as_file().sync_all()?;
    let mut current = c.ingest.0.write().map_err(|_| ApiError::internal())?;
    tmp.persist(c.dir.join(FILE)).map_err(|e| e.error)?;
    *current = next;
    sync_directory(&c.dir)?;
    Ok(json!({"acknowledged":true}))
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
    let name = params.get("id").cloned();
    if headers.contains_key("origin")
        || options.is_some()
        || name.as_deref().is_some_and(|s| !valid_name(s))
    {
        return Err(invalid("unsupported ingest request"));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    worker(slot, move |_| {
        let value = if uri.path().ends_with("/_simulate") {
            simulate(&c, name, body)?
        } else {
            manage(&c, method, name, body)?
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
