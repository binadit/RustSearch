//! Single-generation standalone streams. The backing entry never enters the
//! public physical-index map. Lock order: creating, indices, aliases, streams.
use super::{
    ApiError, Catalog, Entry, Failure, Result, admission, generate_id, invalid, query,
    sync_directory, valid_name,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use rustsearch_core::{FieldType, Index};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path as Dir, PathBuf},
    sync::{Arc, RwLock},
};

const FILE: &str = "manifest.json";
const DATA: &str = "backing-000001";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: u8,
    name: String,
    generation: u64,
    backing: String,
    uuid: String,
    template: String,
    schema: query::Schema,
}

pub(super) struct Stream {
    pub name: String,
    pub backing: String,
    pub entry: Entry,
    uuid: String,
    template: String,
}

impl Stream {
    fn open(root: &Dir) -> Result<Self> {
        let path = root.join(FILE);
        let info = path.symlink_metadata()?;
        if !root.symlink_metadata()?.is_dir()
            || !info.is_file()
            || info.len() > 128 * 1024
            || !root.join(DATA).symlink_metadata()?.is_dir()
        {
            return Err(ApiError::internal());
        }
        // Never open a future generation as a partial one-generation stream.
        for child in fs::read_dir(root)? {
            let name = child?.file_name();
            if name != FILE && name != DATA {
                return Err(ApiError::internal());
            }
        }
        let m: Manifest =
            serde_json::from_slice(&fs::read(path)?).map_err(|_| ApiError::internal())?;
        if m.format != 1
            || m.generation != 1
            || !valid_name(&m.name)
            || !valid_name(&m.template)
            || m.backing != format!(".ds-{}-000001", m.name)
            || root.file_name().and_then(|s| s.to_str())
                != Some(format!("index-{}", m.backing).as_str())
            || m.uuid.len() != 32
            || !m.uuid.bytes().all(|b| b.is_ascii_hexdigit())
            || m.schema.get("@timestamp") != Some(&FieldType::Date)
        {
            return Err(ApiError::internal());
        }
        let index = Index::open(root.join(DATA))?;
        if index.schema() != &m.schema {
            return Err(ApiError::internal());
        }
        let mut entry = Entry::new(index, None);
        entry.stream = true;
        Ok(Self {
            name: m.name,
            backing: m.backing,
            entry,
            uuid: m.uuid,
            template: m.template,
        })
    }

    fn describe(&self) -> Value {
        json!({"name":self.name,"timestamp_field":{"name":"@timestamp"},
               "indices":[{"index_name":self.backing,"index_uuid":self.uuid}],
               "generation":1,"status":"GREEN","template":self.template})
    }
}

// A reserved but unavailable entry after an I/O failure blocks every fallback
// to ordinary index creation until the operator reopens the catalog.
pub(super) struct Registry {
    enabled: bool,
    entries: RwLock<BTreeMap<String, Option<Arc<Stream>>>>,
}

impl Registry {
    pub fn load(enabled: bool, paths: Vec<PathBuf>) -> std::result::Result<Self, Failure> {
        let mut entries = BTreeMap::new();
        for path in paths {
            let stream = Stream::open(&path).map_err(|_| "invalid data stream directory")?;
            if entries
                .insert(stream.name.clone(), Some(Arc::new(stream)))
                .is_some()
            {
                return Err("duplicate data stream".into());
            }
        }
        Ok(Self {
            enabled,
            entries: RwLock::new(entries),
        })
    }
    pub fn get(&self, name: &str) -> Result<Option<Arc<Stream>>> {
        self.entries
            .read()
            .map_err(|_| ApiError::internal())?
            .get(name)
            .map(|s| s.clone().ok_or_else(ApiError::internal))
            .transpose()
    }
    pub fn all(&self) -> Result<Vec<Arc<Stream>>> {
        self.entries
            .read()
            .map_err(|_| ApiError::internal())?
            .values()
            .map(|s| s.clone().ok_or_else(ApiError::internal))
            .collect()
    }
}

impl Catalog {
    pub(super) fn is_stream(&self, name: &str) -> Result<bool> {
        Ok(self.streams.get(name)?.is_some())
    }
    pub(super) fn stream_names(&self) -> Result<Vec<String>> {
        Ok(self
            .streams
            .entries
            .read()
            .map_err(|_| ApiError::internal())?
            .keys()
            .cloned()
            .collect())
    }
    pub(super) fn capacity(&self, physical: usize) -> Result<usize> {
        Ok(physical
            + self
                .streams
                .entries
                .read()
                .map_err(|_| ApiError::internal())?
                .len())
    }
}

fn create(c: &Catalog, name: &str) -> Result<Json<Value>> {
    let _creation = c.creating.lock().map_err(|_| ApiError::internal())?;
    let indices = c.indices.read().map_err(|_| ApiError::internal())?;
    if indices.contains_key(name) || c.aliases.resolve(name)?.is_some() || c.is_stream(name)? {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "resource_already_exists_exception",
            "target name unavailable".into(),
        ));
    }
    if c.capacity(indices.len())? >= 32 {
        return Err(invalid("this server supports up to 32 open indexes"));
    }
    drop(indices);
    let (template, schema) = c.templates.resolve_stream(name)?;
    let backing = format!(".ds-{name}-000001");
    // Older builds refuse this reserved index directory at startup.
    let dest = c.dir.join(format!("index-{backing}"));
    match dest.symlink_metadata() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
        _ => return Err(invalid("backing directory unavailable")),
    }
    let stage = tempfile::Builder::new()
        .prefix(".creating-stream-")
        .tempdir_in(&c.dir)?;
    let manifest = Manifest {
        format: 1,
        name: name.into(),
        generation: 1,
        backing,
        uuid: generate_id()?,
        template,
        schema,
    };
    let data = stage.path().join(DATA);
    drop(Index::create(&data, manifest.schema.clone())?);
    sync_directory(&data)?;
    let mut file = fs::File::create_new(stage.path().join(FILE))?;
    file.write_all(&serde_json::to_vec(&manifest).map_err(|_| ApiError::internal())?)?;
    file.sync_all()?;
    drop(file);
    sync_directory(stage.path())?;
    let mut entries = c
        .streams
        .entries
        .write()
        .map_err(|_| ApiError::internal())?;
    fs::rename(stage.path(), &dest)?;
    entries.insert(name.into(), None);
    sync_directory(&c.dir)?;
    let stream = Stream::open(&dest)?;
    entries.insert(name.into(), Some(Arc::new(stream)));
    Ok(Json(json!({"acknowledged":true})))
}

// The strict Date mapper validates RFC3339 and the representable range.
// Here reject the mapper's additional date-only form, arrays and missing/null.
pub(super) fn timestamp(doc: &Value) -> bool {
    doc["@timestamp"]
        .as_str()
        .and_then(|s| s.as_bytes().get(10))
        .is_some_and(|separator| separator.eq_ignore_ascii_case(&b'T'))
}

pub(super) fn routes() -> Router<Arc<Catalog>> {
    Router::new()
        .route("/_data_stream", get(handle))
        .route("/_data_stream/_stats", get(stats))
        .route("/_data_stream/{name}/_stats", get(stats))
        .route("/_data_stream/{name}", get(handle).put(handle))
        .layer(DefaultBodyLimit::max(1024))
}

async fn stats(
    State(c): State<Arc<Catalog>>,
    Path(path): Path<BTreeMap<String, String>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let name = path.get("name");
    if !c.streams.enabled
        || headers.contains_key("origin")
        || !body.is_empty()
        || options.is_some()
        || name.is_some_and(|s| !valid_name(s))
    {
        return Err(invalid(
            "expected standalone stream stats without body or options",
        ));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    super::worker(slot, move |cancelled| {
        let streams = if let Some(name) = path.get("name") {
            vec![c.streams.get(name)?.ok_or_else(|| {
                ApiError(
                    StatusCode::NOT_FOUND,
                    "index_not_found_exception",
                    "missing data stream".into(),
                )
            })?]
        } else {
            c.streams.all()?
        };
        let count = streams.len();
        let mut rows = Vec::with_capacity(count);
        let mut total = 0u64;
        for stream in streams {
            let (bytes, maximum) = stream.entry.read()?.index.stream_stats(cancelled)?;
            total = total.checked_add(bytes).ok_or_else(ApiError::internal)?;
            rows.push(json!({"data_stream":stream.name,"backing_indices":1,
                "store_size_bytes":bytes,"maximum_timestamp":maximum}));
        }
        Ok(Json(
            json!({"_shards":{"total":count,"successful":count,"failed":0},
            "data_stream_count":count,"backing_indices":count,
            "total_store_size_bytes":total,"data_streams":rows}),
        )
        .into_response())
    })
    .await
}

async fn handle(
    State(c): State<Arc<Catalog>>,
    Path(path): Path<BTreeMap<String, String>>,
    RawQuery(options): RawQuery,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    let name = path.get("name");
    if headers.contains_key("origin")
        || !body.is_empty()
        || options.is_some()
        || name.is_some_and(|s| !valid_name(s))
    {
        return Err(invalid(
            "expected a local stream name without body or options",
        ));
    }
    if method == Method::PUT {
        c.mirror.require_writer()?;
    }
    if !c.streams.enabled {
        return Err(invalid("data streams require standalone mode"));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let result = if let Some(name) = path.get("name") {
            if method == Method::PUT {
                return create(&c, name);
            }
            vec![c.streams.get(name)?.ok_or_else(|| {
                ApiError(
                    StatusCode::NOT_FOUND,
                    "resource_not_found_exception",
                    "missing data stream".into(),
                )
            })?]
        } else {
            c.streams.all()?
        };
        let rows: Vec<_> = result.iter().map(|s| s.describe()).collect();
        Ok(Json(json!({"data_streams":rows})))
    })
    .await
    .map_err(|_| ApiError::internal())?
}
