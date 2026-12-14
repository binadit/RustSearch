//! Single-node, loopback-only subset of the OpenSearch HTTP API.
mod infer;
mod query;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use rustsearch_core::Index;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::Instant,
};
use tokio::sync::Semaphore;

type Result<T> = std::result::Result<T, ApiError>;
struct ApiError(StatusCode, &'static str, String);
fn invalid(message: &str) -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        "illegal_argument_exception",
        message.into(),
    )
}
impl ApiError {
    fn internal() -> Self {
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "index operation failed".into(),
        )
    }
}
impl From<rustsearch_core::Error> for ApiError {
    fn from(e: rustsearch_core::Error) -> Self {
        match e {
            rustsearch_core::Error::Invalid(reason) => invalid(&reason),
            _ => Self::internal(),
        }
    }
}
impl From<std::io::Error> for ApiError {
    fn from(_: std::io::Error) -> Self {
        Self::internal()
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.0,
            Json(json!({"error":{"type":self.1,"reason":self.2},"status":self.0.as_u16()})),
        )
            .into_response()
    }
}

struct Entry {
    index: Index,
    // A read-modify-write must be serialized with bulk and replacement writes.
    writes: Mutex<()>,
}
impl Entry {
    fn new(index: Index) -> Self {
        Self {
            index,
            writes: Mutex::new(()),
        }
    }
}
struct Catalog {
    dir: PathBuf,
    _lock: File,
    creating: Mutex<()>,
    indices: RwLock<HashMap<String, Entry>>,
    slots: Arc<Semaphore>,
    waiting: Semaphore,
}

type Failure = Box<dyn std::error::Error + Send + Sync>;

fn valid_name(name: &str) -> bool {
    name != "healthz"
        && name.len() <= 128
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-.".contains(&b))
}

pub fn app(dir: &FsPath) -> std::result::Result<Router, Failure> {
    fs::create_dir_all(dir)?;
    let lock = File::options()
        .create(true)
        .append(true)
        .open(dir.join(".rustsearch.lock"))?;
    lock.try_lock()?;
    let mut indices = HashMap::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str().and_then(|f| f.strip_prefix("index-")) else {
            continue;
        };
        if !valid_name(name) || !entry.file_type()?.is_dir() {
            return Err("invalid index directory".into());
        }
        indices.insert(name.to_owned(), Entry::new(Index::open(entry.path())?));
    }
    let catalog = Arc::new(Catalog {
        dir: dir.to_owned(),
        _lock: lock,
        creating: Mutex::new(()),
        indices: RwLock::new(indices),
        slots: Arc::new(Semaphore::new(16)),
        waiting: Semaphore::new(160),
    });
    Ok(Router::new()
        .route(
            "/",
            get(|| async {
                Json(json!({"name":"RustSearch","version":{"number":env!("CARGO_PKG_VERSION")}}))
            }),
        )
        .route("/healthz", get(|| async { Json(json!({"ok":true})) }))
        .route("/{index}", put(handle).get(handle).delete(handle))
        .route("/{index}/_mapping", get(handle))
        .route("/{index}/_source/{id}", get(handle))
        .route("/{index}/_mget", post(handle).get(handle))
        .route("/{index}/_doc/{id}", put(handle).get(handle).delete(handle))
        .route("/{index}/_update/{id}", post(handle))
        .route("/{index}/_bulk", post(handle).put(handle))
        .route("/{index}/_search", post(handle).get(handle))
        .route("/{index}/_count", post(handle).get(handle))
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
        .with_state(catalog))
}

async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    method: Method,
    uri: axum::http::Uri,
    Query(options): Query<Vec<(String, String)>>,
    headers: axum::http::HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if headers.contains_key("origin") {
        return Err(invalid("browser requests are disabled"));
    }
    let queueable =
        bytes.len() <= 65536 && matches!(uri.path().split('/').nth(2), Some("_search" | "_count"));
    let slot = admission(&catalog.slots, &catalog.waiting, queueable).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let name = path.get("index").ok_or_else(|| invalid("missing index"))?;
        if !valid_name(name) {
            return Err(invalid("invalid index name"));
        }
        let action = uri.path().split('/').nth(2).unwrap_or("");
        let writing = matches!(action, "_doc" | "_bulk" | "_update")
            && !matches!(method, Method::GET | Method::HEAD);
        if !options.is_empty()
            && !(writing
                && options.len() == 1
                && options[0].0 == "refresh"
                && matches!(options[0].1.as_str(), "true" | "false" | "wait_for"))
        {
            return Err(invalid("unsupported query parameter"));
        }
        let start = Instant::now();
        let missing = || {
            ApiError(
                StatusCode::NOT_FOUND,
                "index_not_found_exception",
                "unknown index".into(),
            )
        };
        if action.is_empty() && method == Method::DELETE {
            let mut indices = catalog.indices.write().map_err(|_| ApiError::internal())?;
            if !indices.contains_key(name) {
                return Err(missing());
            }
            let trash = tempfile::Builder::new()
                .prefix(".deleted-")
                .tempdir_in(&catalog.dir)?;
            fs::rename(
                catalog.dir.join(format!("index-{name}")),
                trash.path().join("old"),
            )?;
            indices.remove(name);
            drop(indices);
            // The namespace change already committed. Files in a failed cleanup
            // remain outside the index namespace and can be removed offline.
            if trash.close().is_err() {
                eprintln!("unable to reclaim a deleted index directory");
            }
            return Ok(Json(json!({"acknowledged":true})).into_response());
        }
        let explicit = action.is_empty() && method == Method::PUT;
        let mut indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
        if explicit
            || (!indices.contains_key(name)
                && ((action == "_doc" && method == Method::PUT) || action == "_bulk"))
        {
            drop(indices);
            // Serialize creators only. Existing indexes remain searchable while
            // another index is inferred, populated and committed in staging.
            let _creator = catalog.creating.lock().map_err(|_| ApiError::internal())?;
            indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
            if !indices.contains_key(name) {
                if indices.len() >= 32 {
                    return Err(invalid("this server supports up to 32 open indexes"));
                }
                drop(indices);
                let initial = match action {
                    "_doc" => Initial::Doc(&path["id"], parse_json(&bytes)?),
                    "_bulk" => {
                        let changes = parse_bulk(name, &bytes)?;
                        if changes.iter().all(|(_, v)| v.is_none()) {
                            return Err(missing());
                        }
                        Initial::Batch(changes)
                    }
                    _ => Initial::Empty(query::mappings(&parse_json(&bytes)?)?),
                };
                return create(&catalog, name, initial, start);
            }
            if explicit {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "resource_already_exists_exception",
                    "index already exists".into(),
                ));
            }
        }
        let entry = indices.get(name).ok_or_else(missing)?;
        let index = &entry.index;
        let _guard = if writing {
            Some(entry.writes.lock().map_err(|_| ApiError::internal())?)
        } else {
            None
        };
        let result = match action {
            "" | "_mapping" => json!({name:{"mappings":query::describe(index.schema())}}),
            "_source" => index.get(&path["id"])?.ok_or_else(|| {
                ApiError(
                    StatusCode::NOT_FOUND,
                    "document_missing_exception",
                    "missing document".into(),
                )
            })?,
            "_mget" => return multi_get(index, name, &bytes),
            "_doc" | "_update" => return document(index, name, &path["id"], method, &bytes),
            "_bulk" => bulk(index, name, parse_bulk(name, &bytes)?, start, false)?,
            "_search" | "_count" => {
                let body = if bytes.is_empty() {
                    json!({})
                } else {
                    parse_json(&bytes)?
                };
                let (query, terms) = query::parse(&body, action == "_count")?;
                let result = index.search(&query)?;
                if action == "_count" {
                    json!({"count":result.total})
                } else {
                    query::output(name, result, terms, start.elapsed().as_millis())?
                }
            }
            _ => return Err(invalid("unsupported operation")),
        };
        Ok(Json(result).into_response())
    })
    .await
    .map_err(|_| ApiError::internal())?
}

fn parse_json(bytes: &[u8]) -> Result<Value> {
    serde_json::from_slice(bytes).map_err(|_| invalid("malformed JSON"))
}

fn multi_get(index: &Index, name: &str, bytes: &[u8]) -> Result<Response> {
    let body = parse_json(bytes)?;
    query::object(&body, &["ids"])?;
    let ids = body["ids"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= 256)
        .ok_or_else(|| invalid("expected 1 to 256 ids"))?;
    // Serialize incrementally so repeated IDs cannot multiply a large source without limit.
    let mut buffer = br#"{"docs":["#.to_vec();
    for (i, id) in ids.iter().enumerate() {
        let id = query::string(id)?;
        let mut row = json!({"_index":name,"_id":id,"found":false});
        if let Some(value) = index.get(id)? {
            row["found"] = Value::Bool(true);
            row["_source"] = value;
        }
        if i != 0 {
            buffer.push(b',');
        }
        serde_json::to_writer(&mut buffer, &row).map_err(|_| ApiError::internal())?;
        if buffer.len() + 2 > 16 * 1024 * 1024 {
            return Err(invalid("response exceeds 16 MiB, use fewer IDs"));
        }
    }
    buffer.extend_from_slice(b"]}");
    Ok((
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        buffer,
    )
        .into_response())
}

fn merge_document(current: &mut Value, patch: Value) {
    match (current, patch) {
        (Value::Object(doc), Value::Object(fields)) => {
            for (key, value) in fields {
                merge_document(doc.entry(key).or_insert(Value::Null), value);
            }
        }
        (field, value) => *field = value,
    }
}

fn document(index: &Index, name: &str, id: &str, method: Method, bytes: &[u8]) -> Result<Response> {
    let previous = index.get(id)?;
    let (status, result) = match method {
        Method::GET | Method::HEAD => {
            return Ok(match previous {
                Some(source) => Json(json!({"_index":name,"_id":id,"found":true,"_source":source}))
                    .into_response(),
                None => (
                    StatusCode::NOT_FOUND,
                    Json(json!({"_index":name,"_id":id,"found":false})),
                )
                    .into_response(),
            });
        }
        Method::DELETE => {
            if previous.is_none() {
                (StatusCode::NOT_FOUND, "not_found")
            } else {
                index.delete(id)?;
                (StatusCode::OK, "deleted")
            }
        }
        Method::POST => {
            let mut value = previous.ok_or_else(|| {
                ApiError(
                    StatusCode::NOT_FOUND,
                    "document_missing_exception",
                    "missing document".into(),
                )
            })?;
            let mut body = parse_json(bytes)?;
            query::object(&body, &["doc"])?;
            if !body["doc"].is_object() {
                return Err(invalid("expected doc object"));
            }
            merge_document(&mut value, body["doc"].take());
            index.put(id, value)?;
            (StatusCode::OK, "updated")
        }
        Method::PUT => {
            index.put(id, parse_json(bytes)?)?;
            if previous.is_some() {
                (StatusCode::OK, "updated")
            } else {
                (StatusCode::CREATED, "created")
            }
        }
        _ => return Err(invalid("unsupported document method")),
    };
    Ok((
        status,
        Json(json!({"_index":name,"_id":id,"result":result})),
    )
        .into_response())
}

type Changes = Vec<(String, Option<Value>)>;

enum Initial<'a> {
    Empty(query::Schema),
    Doc(&'a str, Value),
    Batch(Changes),
}

// Only publish a complete first write. A failed initialization drops staging
// without reserving a name or persisting an incomplete inferred mapping.
fn create(catalog: &Catalog, name: &str, initial: Initial<'_>, start: Instant) -> Result<Response> {
    let dest = catalog.dir.join(format!("index-{name}"));
    let staging = tempfile::Builder::new()
        .prefix(".creating-")
        .tempdir_in(&catalog.dir)?;
    let response = match initial {
        Initial::Empty(schema) => {
            drop(Index::create(staging.path(), schema)?);
            Json(json!({"acknowledged":true,"index":name})).into_response()
        }
        Initial::Doc(id, source) => {
            let schema = infer::schema(std::iter::once(&source))?;
            Index::create(staging.path(), schema)?.put(id, source)?;
            (
                StatusCode::CREATED,
                Json(json!({"_index":name,"_id":id,"result":"created"})),
            )
                .into_response()
        }
        Initial::Batch(changes) => {
            let schema = infer::schema(changes.iter().filter_map(|(_, value)| value.as_ref()))?;
            let index = Index::create(staging.path(), schema)?;
            Json(bulk(&index, name, changes, start, true)?).into_response()
        }
    };
    fs::rename(staging.path(), &dest)?;
    let opened = match Index::open(&dest) {
        Ok(index) => index,
        Err(error) => {
            fs::rename(&dest, staging.path())?;
            return Err(error.into());
        }
    };
    catalog
        .indices
        .write()
        .map_err(|_| ApiError::internal())?
        .insert(name.to_owned(), Entry::new(opened));
    Ok(response)
}

fn parse_bulk(name: &str, bytes: &[u8]) -> Result<Changes> {
    let data = std::str::from_utf8(bytes).map_err(|_| invalid("expected UTF-8 NDJSON"))?;
    let mut lines = data.lines();
    let mut changes = Vec::new();
    let mut seen = HashSet::new();
    while let Some(line) = lines.next() {
        if changes.len() >= 10000 {
            return Err(invalid("at most 10000 bulk items"));
        }
        let meta = parse_json(line.as_bytes())?;
        let (op, info) = query::single(&meta)?;
        let info = query::object(info, &["_id", "_index"])?;
        if let Some(target) = info.get("_index")
            && query::string(target)? != name
        {
            return Err(invalid("different target index"));
        }
        let id = query::string(info.get("_id").ok_or_else(|| invalid("missing _id"))?)?;
        if !seen.insert(id.to_owned()) {
            return Err(invalid("duplicate id in batch"));
        }
        let value = match op {
            "index" => Some(parse_json(
                lines
                    .next()
                    .ok_or_else(|| invalid("missing source"))?
                    .as_bytes(),
            )?),
            "delete" => None,
            _ => return Err(invalid("expected index or delete action")),
        };
        changes.push((id.to_owned(), value));
    }
    if changes.is_empty() {
        return Err(invalid("empty bulk request"));
    }
    Ok(changes)
}

fn bulk(
    index: &Index,
    name: &str,
    changes: Changes,
    start: Instant,
    initial: bool,
) -> Result<Value> {
    let mut items = Vec::with_capacity(changes.len());
    for (id, value) in &changes {
        let previous = !initial && index.get(id)?.is_some();
        let (op, status, result) = match (value.is_some(), previous) {
            (true, true) => ("index", 200, "updated"),
            (true, false) => ("index", 201, "created"),
            (false, true) => ("delete", 200, "deleted"),
            (false, false) => ("delete", 404, "not_found"),
        };
        items.push(json!({op:{"_index":name,"_id":id,"status":status,"result":result}}));
    }
    if initial {
        index.bulk(changes)?;
        return Ok(json!({"took":start.elapsed().as_millis(),"errors":false,"items":items}));
    }
    let mut errors = false;
    for (item, error) in items.iter_mut().zip(index.bulk_partial(changes)?) {
        if let Some(reason) = error {
            let action = item
                .as_object_mut()
                .and_then(|v| v.values_mut().next())
                .and_then(Value::as_object_mut)
                .ok_or_else(ApiError::internal)?;
            action.remove("result");
            action.insert("status".into(), json!(400));
            action.insert(
                "error".into(),
                json!({"type":"mapper_parsing_exception","reason":reason}),
            );
            errors = true;
        }
    }
    Ok(json!({"took":start.elapsed().as_millis(),"errors":errors,"items":items}))
}

// Never queue bulk writes behind searches or retain large bodies while waiting.
async fn admission(
    slots: &Arc<Semaphore>,
    waiting: &Semaphore,
    queueable: bool,
) -> Result<tokio::sync::OwnedSemaphorePermit> {
    let busy = || {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "busy",
            "all workers busy".into(),
        )
    };
    if let Ok(slot) = slots.clone().try_acquire_owned() {
        return Ok(slot);
    }
    if !queueable {
        return Err(busy());
    }
    let _waiting = waiting.try_acquire().map_err(|_| busy())?;
    tokio::time::timeout(
        std::time::Duration::from_millis(250),
        slots.clone().acquire_owned(),
    )
    .await
    .map_err(|_| busy())?
    .map_err(|_| busy())
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    #[tokio::test]
    async fn bounded_queue_releases_capacity_after_timeout_and_cancel() {
        let slots = Arc::new(Semaphore::new(0));
        let waiting = Semaphore::new(1);
        {
            let mut first = std::pin::pin!(admission(&slots, &waiting, true));
            tokio::select! {
                biased;
                _ = &mut first => panic!("must wait"),
                _ = std::future::ready(()) => {}
            }
            assert_eq!(waiting.available_permits(), 0);
            assert_eq!(
                admission(&slots, &waiting, true).await.unwrap_err().0,
                StatusCode::TOO_MANY_REQUESTS
            );
        }
        assert_eq!(waiting.available_permits(), 1);
        assert!(admission(&slots, &waiting, false).await.is_err());
        assert!(admission(&slots, &waiting, true).await.is_err());
        assert_eq!(waiting.available_permits(), 1);
        slots.add_permits(1);
        assert!(admission(&slots, &waiting, true).await.is_ok());
    }
}
