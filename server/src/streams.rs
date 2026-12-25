//! Standalone streams. The first rollover upgrades format 1 to 2. The backing entry never enters the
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

const PENDING: &str = "pending.json";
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    following: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retention: Option<retention::History>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    name: String,
    previous: String,
    next: String,
    number: u64,
}

mod retention;
mod rollover;
pub(super) use rollover::rollover;
#[cfg(test)]
mod tests;

pub(super) struct Backing {
    pub name: String,
    pub entry: Entry,
    number: u64,
    uuid: String,
}

// One immutable catalog snapshot. Never expose the active target as the
// complete read set. Only the active target accepts create actions.
pub(super) struct Stream {
    pub name: String,
    sealed: Vec<Backing>,
    pub active: Backing,
    history: Option<retention::History>,
    template: String,
}

impl Manifest {
    fn first(&self) -> u64 {
        self.retention.as_ref().map_or(1, |r| r.first)
    }

    fn number(&self, offset: usize) -> usize {
        // Manifest::read verifies the retained interval fits this platform.
        self.first() as usize + offset
    }

    fn next_number(&self) -> Result<u64> {
        self.generation
            .checked_add(1)
            .filter(|n| usize::try_from(*n).is_ok())
            .ok_or_else(|| invalid("generation exhausted"))
    }

    fn read(root: &Dir) -> Result<Self> {
        if !root.symlink_metadata()?.is_dir() {
            return Err(ApiError::internal());
        }
        let m: Self = read_file(&root.join(FILE))?;
        let n = m.following.len() + 1;
        if n > 16
            || usize::try_from(m.generation).is_err()
            || m.first().checked_add((n - 1) as u64) != Some(m.generation)
            || match &m.retention {
                Some(r) => m.format != 3 || !r.valid(&m),
                None => m.format != if n == 1 { 1 } else { 2 },
            }
            || !valid_name(&m.name)
            || !valid_name(&m.template)
            || m.backing != format!(".ds-{}-000001", m.name)
            || root.file_name().and_then(|s| s.to_str())
                != Some(format!("index-{}", m.backing).as_str())
            || m.schema.get("@timestamp") != Some(&FieldType::Date)
        {
            return Err(ApiError::internal());
        }
        let mut ids = std::collections::BTreeSet::new();
        for (i, id) in m.ids().enumerate() {
            if !valid_uuid(id)
                || !ids.insert(id)
                || !root
                    .join(data(m.number(i), id))
                    .symlink_metadata()?
                    .is_dir()
            {
                return Err(ApiError::internal());
            }
        }
        Ok(m)
    }
    fn ids(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.uuid.as_str()).chain(self.following.iter().map(String::as_str))
    }
    fn current(&self) -> &str {
        self.following.last().unwrap_or(&self.uuid)
    }
    fn verify(&self, stream: &Stream) -> Result<()> {
        if self.template != stream.template
            || self.retention != stream.history
            || self
                .ids()
                .enumerate()
                .map(|(i, id)| (self.number(i) as u64, id))
                .ne(stream.backings().map(|b| (b.number, b.uuid.as_str())))
            || self.schema != *stream.active.entry.read()?.index.schema()
        {
            return Err(ApiError::internal());
        }
        Ok(())
    }
    // A pending operation may have published its directory, its manifest or
    // neither. No directory outside the exact transaction is ever adopted.
    fn inspect(&self, root: &Dir, recover: bool) -> Result<()> {
        let path = root.join(PENDING);
        let mut allowed: std::collections::BTreeSet<_> = self
            .ids()
            .enumerate()
            .map(|(i, id)| data(self.number(i), id))
            .collect();
        allowed.insert(FILE.to_owned());
        let mut orphan = None;
        let pending = match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
            Ok(_) if !recover => return Err(ApiError::internal()),
            Ok(_) => {
                let intent: Intent = read_file(&path)?;
                if intent.name != self.name
                    || !valid_uuid(&intent.next)
                    || intent.number < 2
                    || usize::try_from(intent.number).is_err()
                {
                    return Err(ApiError::internal());
                }
                if self.generation.checked_add(1) == Some(intent.number)
                    && self.following.len() < 15
                    && intent.previous == self.current()
                    && !self.ids().any(|id| id == intent.next)
                {
                    let name = data(intent.number as usize, &intent.next);
                    allowed.insert(name.clone());
                    let new = root.join(name);
                    match new.symlink_metadata() {
                        Ok(meta) if meta.is_dir() => orphan = Some(new),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                        _ => return Err(ApiError::internal()),
                    }
                } else if intent.number != self.generation
                    || self.current() != intent.next
                    || self
                        .following
                        .len()
                        .checked_sub(1)
                        .and_then(|i| self.ids().nth(i))
                        != Some(intent.previous.as_str())
                {
                    return Err(ApiError::internal());
                }
                allowed.insert(PENDING.to_owned());
                true
            }
        };
        let retirement = retention::pending(root, self, recover && !pending, &mut allowed)?;
        for child in fs::read_dir(root)? {
            if !allowed.contains(child?.file_name().to_str().ok_or_else(ApiError::internal)?) {
                return Err(ApiError::internal());
            }
        }
        if let Some(receipt) = retirement {
            receipt.finish(root, self, sync_directory)?;
        }
        if pending {
            let parent = root.parent().ok_or_else(ApiError::internal)?;
            if let Some(new) = orphan {
                // Only an empty, uncommitted successor belongs to this intent.
                // A populated directory may be a mismatched backup.
                let index = Index::open(&new)?;
                if index.schema() != &self.schema || index.doc_stats() != (0, 0) {
                    return Err(ApiError::internal());
                }
                index.close()?;
                let retired = tempfile::Builder::new()
                    .prefix(".interrupted-stream-")
                    .tempdir_in(parent)?
                    .keep();
                sync_directory(parent)?;
                fs::rename(new, retired.join("payload"))?;
                sync_directory(&retired)?;
            }
            sync_directory(root)?;
            fs::remove_file(path)?;
            sync_directory(root)?;
        }
        Ok(())
    }
}

fn read_file<T: serde::de::DeserializeOwned>(path: &Dir) -> Result<T> {
    let info = path.symlink_metadata()?;
    if !info.is_file() || info.len() > 128 * 1024 {
        return Err(ApiError::internal());
    }
    serde_json::from_slice(&fs::read(path)?).map_err(|_| ApiError::internal())
}

fn valid_uuid(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn data(i: usize, id: &str) -> String {
    if i == 1 {
        DATA.to_owned()
    } else {
        format!("backing-{i:06}-{id}")
    }
}

impl Backing {
    fn open(root: &Dir, m: &Manifest, i: usize, id: &str) -> Result<Self> {
        let index = Index::open(root.join(data(i, id)))?;
        if index.schema() != &m.schema {
            return Err(ApiError::internal());
        }
        let mut entry = Entry::new(index, None);
        entry.stream = true;
        Ok(Self {
            name: format!(".ds-{}-{i:06}", m.name),
            entry,
            uuid: id.into(),
            number: i as u64,
        })
    }
}

impl Stream {
    fn open(root: &Dir, remaining: usize) -> Result<Self> {
        let m = Manifest::read(root)?;
        if m.following.len() + 1 > remaining {
            return Err(ApiError::internal());
        }
        m.inspect(root, true)?;
        let mut sealed = m
            .ids()
            .enumerate()
            .map(|(i, id)| Backing::open(root, &m, m.number(i), id))
            .collect::<Result<Vec<_>>>()?;
        let active = sealed.pop().ok_or_else(ApiError::internal)?;
        Ok(Self {
            name: m.name,
            sealed,
            active,
            history: m.retention,
            template: m.template,
        })
    }

    pub fn uuid(&self) -> &str {
        &self.active.uuid
    }

    pub(super) fn rolled(&self) -> bool {
        self.active.number > 1
    }

    pub fn len(&self) -> usize {
        self.sealed.len() + 1
    }

    pub fn backings(&self) -> impl Iterator<Item = &Backing> {
        self.sealed.iter().chain(std::iter::once(&self.active))
    }

    pub fn targets(&self) -> impl Iterator<Item = (&String, &Entry)> {
        self.backings().map(|b| (&b.name, &b.entry))
    }

    fn describe(&self) -> Value {
        let indices: Vec<_> = self
            .backings()
            .map(|b| json!({"index_name":b.name,"index_uuid":b.uuid}))
            .collect();
        json!({"name":self.name,"timestamp_field":{"name":"@timestamp"},
               "indices":indices,
               "generation":self.active.number,"status":"GREEN","template":self.template})
    }
}

// A reserved but unavailable entry after an I/O failure blocks every fallback
// to ordinary index creation until the operator reopens the catalog.
pub(super) struct Registry {
    enabled: bool,
    entries: RwLock<BTreeMap<String, Option<Arc<Stream>>>>,
}

fn reserved() -> ApiError {
    ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "stream temporarily unavailable".into(),
    )
}

impl Registry {
    pub fn load(
        enabled: bool,
        paths: Vec<PathBuf>,
        mut remaining: usize,
    ) -> std::result::Result<Self, Failure> {
        let mut entries = BTreeMap::new();
        for path in paths {
            let stream =
                Stream::open(&path, remaining).map_err(|_| "invalid data stream directory")?;
            remaining -= stream.len();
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
    pub fn identity(&self, name: &str) -> Result<Option<String>> {
        let entries = self.entries.read().map_err(|_| ApiError::internal())?;
        entries
            .get(name)
            .map(|entry| {
                entry
                    .as_ref()
                    .map(|s| s.uuid().to_owned())
                    .ok_or_else(reserved)
            })
            .transpose()
    }
    pub fn get(&self, name: &str) -> Result<Option<Arc<Stream>>> {
        self.entries
            .read()
            .map_err(|_| ApiError::internal())?
            .get(name)
            .map(|s| s.clone().ok_or_else(reserved))
            .transpose()
    }
    pub fn all(&self) -> Result<Vec<Arc<Stream>>> {
        self.entries
            .read()
            .map_err(|_| ApiError::internal())?
            .values()
            .map(|s| s.clone().ok_or_else(reserved))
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
        // Every creator checks capacity while holding the creation lock.
        self.namespace.retry(&self.dir)?;
        self.streams
            .entries
            .read()
            .map_err(|_| ApiError::internal())?
            .values()
            .try_fold(physical, |n, slot| {
                n.checked_add(slot.as_ref().ok_or_else(reserved)?.len())
                    .ok_or_else(ApiError::internal)
            })
    }
}

fn create(c: &Catalog, name: &str) -> Result<Json<Value>> {
    let _creation = c.creating.lock().map_err(|_| ApiError::internal())?;
    let indices = c.indices.read().map_err(|_| ApiError::internal())?;
    if indices.contains_key(name)
        || c.closed.contains(name)?
        || c.aliases.resolve(name)?.is_some()
        || c.is_stream(name)?
    {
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
        following: Vec::new(),
        retention: None,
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
    let stream = Stream::open(&dest, 1)?;
    entries.insert(name.into(), Some(Arc::new(stream)));
    Ok(Json(json!({"acknowledged":true})))
}

fn condition(headers: &HeaderMap) -> Result<Option<&str>> {
    let mut values = headers.get_all("if-match").iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let id = value
        .to_str()
        .ok()
        .and_then(|s| s.strip_prefix('"'))
        .and_then(|s| s.strip_suffix('"'))
        .filter(|s| {
            s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()) && values.next().is_none()
        })
        .ok_or_else(|| invalid("If-Match requires one quoted backing index UUID"))?;
    Ok(Some(id))
}

fn take(slot: &mut Option<Arc<Stream>>) -> Result<Stream> {
    let owned = slot.take().ok_or_else(ApiError::internal)?;
    Arc::try_unwrap(owned).map_err(|busy| {
        *slot = Some(busy);
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "busy",
            "stream still in use".into(),
        )
    })
}

fn retire(c: &Catalog, name: &str, headers: &HeaderMap) -> Result<Json<Value>> {
    let expected = condition(headers)?;
    let observed = match expected {
        Some(id) => Some(id.to_owned()),
        None => c.streams.identity(name)?,
    };
    let _creation = c.creating.lock().map_err(|_| ApiError::internal())?;
    // Drain active document writes and queries, then reserve this one name.
    // Release the global index guard before waiting on merges or filesystem sync.
    let stream = {
        let _indices = c.indices.write().map_err(|_| ApiError::internal())?;
        let mut entries = c
            .streams
            .entries
            .write()
            .map_err(|_| ApiError::internal())?;
        let slot = entries.get_mut(name);
        let current = slot
            .as_deref()
            .map(|s| s.as_ref().map(|s| s.uuid()).ok_or_else(ApiError::internal))
            .transpose()?;
        if expected.is_some() && current != expected {
            return Err(ApiError(
                StatusCode::PRECONDITION_FAILED,
                "precondition_failed",
                "stream identity differs".into(),
            ));
        }
        if current.is_some() && current != observed.as_deref() {
            return Err(super::conflict());
        }
        let Some(slot) = slot else {
            return Ok(Json(json!({"acknowledged":true})));
        };
        if expected.is_none() && slot.as_ref().is_some_and(|s| s.rolled()) {
            return Err(invalid("multi-generation removal requires If-Match"));
        }
        take(slot)?
    };
    let root = c.dir.join(format!("index-.ds-{name}-000001"));
    let retired = c
        .dir
        .join(format!(".retired-stream-{}", stream.active.uuid));
    let prepare = || -> Result<()> {
        let manifest = Manifest::read(&root)?;
        manifest.inspect(&root, false)?;
        manifest.verify(&stream)?;
        // Exclusive creation refuses pre-existing files, symlinks and directories.
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&retired)?;
        Ok(())
    };
    if let Err(error) = prepare() {
        c.streams
            .entries
            .write()
            .map_err(|_| ApiError::internal())?
            .insert(name.into(), Some(Arc::new(stream)));
        return Err(error);
    }
    // Never delete files recursively. A failed drain keeps the name reserved
    // until restart rather than allowing a stale writer to touch its successor.
    for backing in stream.sealed.into_iter().chain([stream.active]) {
        backing
            .entry
            .generation
            .into_inner()
            .map_err(|_| ApiError::internal())?
            .index
            .close()?;
    }
    let before_commit = || -> Result<()> {
        sync_directory(&c.dir)?;
        fs::rename(&root, retired.join("payload"))?;
        Ok(())
    };
    if let Err(error) = before_commit() {
        let _ = fs::remove_dir(&retired); // only our own empty directory
        let reopened = Stream::open(&root, 16)?;
        c.streams
            .entries
            .write()
            .map_err(|_| ApiError::internal())?
            .insert(name.into(), Some(Arc::new(reopened)));
        return Err(error);
    }
    // A sync failure after the rename has an uncertain outcome. Do not
    // acknowledge it or allow name reuse while this process is running.
    sync_directory(&retired)?;
    sync_directory(&c.dir)?;
    c.streams
        .entries
        .write()
        .map_err(|_| ApiError::internal())?
        .remove(name);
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
        .route(
            "/_rustsearch/streams/{name}/retention",
            axum::routing::post(retention::handle),
        )
        .route("/_data_stream", get(handle))
        .route("/_data_stream/_stats", get(stats))
        .route("/_data_stream/{name}/_stats", get(stats))
        .route(
            "/_data_stream/{name}",
            get(handle).put(handle).delete(handle),
        )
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
        let mut shards = 0;
        for stream in streams {
            let mut maximum = 0;
            let mut bytes = 0u64;
            for backing in stream.backings() {
                let (size, time) = backing.entry.read()?.index.stream_stats(cancelled)?;
                maximum = maximum.max(time);
                bytes = bytes.checked_add(size).ok_or_else(ApiError::internal)?;
            }
            shards += stream.len();
            total = total.checked_add(bytes).ok_or_else(ApiError::internal)?;
            rows.push(
                json!({"data_stream":stream.name,"backing_indices":stream.len(),
                "store_size_bytes":bytes,"maximum_timestamp":maximum}),
            );
        }
        Ok(Json(
            json!({"_shards":{"total":shards,"successful":shards,"failed":0},
            "data_stream_count":count,"backing_indices":shards,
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
    (method, uri): (Method, axum::http::Uri),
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
    if matches!(method, Method::PUT | Method::DELETE) {
        c.mirror.require_writer()?;
    }
    if !c.streams.enabled {
        return Err(invalid("data streams require standalone mode"));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let result = if let Some(name) = path.get("name") {
            if method == Method::DELETE {
                if uri.path() != format!("/_data_stream/{name}") {
                    return Err(invalid("expected a canonical data stream name"));
                }
                return retire(&c, name, &headers);
            }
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
