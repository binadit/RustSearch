//! Named backups of whole indexes in a repository on a file system or in an
//! S3 bucket, with the request forms of OpenSearch. The operator names the
//! one directory and the one bucket where repositories may lie. Every
//! request here needs admin.
mod remote;
mod s3;
mod store;
use super::{
    ApiError, Catalog, Entry, Failure, Result, ScopedGrant, cat, generate_id, invalid,
    new_generation, parse_json, pressure, publish, query, stats, sync_directory, tasks, valid_name,
};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, Method, StatusCode},
    routing::{get, post, put},
};
use remote::Remote;
use rustsearch_core::verify::verify_segments;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write,
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex, OnceLock, RwLock, TryLockError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use store::{Disk, Manifest, Repository, Saved};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const FILE: &str = ".repositories.json";
const STAGING: &str = ".backup-";
const MAX: usize = 16;
/// Requests that may wait for an S3 store at the same time.
const LINES: usize = 4;

/// Where the operator allows repositories: below a directory, in the bucket
/// that a private file names, or both. See docs/snapshots.md.
#[derive(Default, Clone)]
pub struct BackupPlaces {
    pub root: Option<PathBuf>,
    pub s3: Option<PathBuf>,
}

/// One registration. A plain text is a directory below the root, as in
/// files of versions that knew no other kind.
#[derive(Serialize, Deserialize, Clone)]
#[serde(untagged)]
enum Location {
    Disk(String),
    Bucket(Bucket),
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Bucket {
    bucket: String,
    base_path: String,
}

impl Location {
    fn kind(&self) -> &'static str {
        match self {
            Self::Disk(_) => "fs",
            Self::Bucket(_) => "s3",
        }
    }
    fn name(&self) -> &str {
        match self {
            Self::Disk(name) => name,
            Self::Bucket(place) => &place.base_path,
        }
    }
    fn show(&self) -> Value {
        let settings = match self {
            Self::Disk(name) => json!({ "location": name }),
            Self::Bucket(place) => json!(place),
        };
        json!({"type": self.kind(), "settings": settings})
    }
}

/// The registered repositories by name.
pub(super) struct Backups {
    root: OnceLock<PathBuf>,
    s3: OnceLock<PathBuf>,
    /// A store that does not answer must not hold all workers.
    lines: Arc<Semaphore>,
    known: RwLock<BTreeMap<String, Location>>,
    /// Snapshots in the making. Each repository takes one at a time.
    running: Mutex<BTreeMap<String, Running>>,
}

#[derive(Clone)]
struct Running {
    snapshot: String,
    uuid: String,
    start: u64,
    indices: Vec<String>,
    /// Indexes whose files are all stored.
    done: usize,
}

/// Removes the entry however the work ends.
struct Mark<'a>(&'a Backups, &'a str);
impl Mark<'_> {
    fn advance(&self) {
        if let Ok(mut running) = self.0.running.lock()
            && let Some(entry) = running.get_mut(self.1)
        {
            entry.done += 1;
        }
    }
}
impl Drop for Mark<'_> {
    fn drop(&mut self) {
        if let Ok(mut running) = self.0.running.lock() {
            running.remove(self.1);
        }
    }
}

impl Backups {
    pub(super) fn load(dir: &FsPath) -> std::result::Result<Self, Failure> {
        let path = dir.join(FILE);
        let known: BTreeMap<String, Location> = match path.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() < 64 * 1024 => {
                serde_json::from_slice(&fs::read(path)?).map_err(|_| "invalid repository list")?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            _ => return Err("invalid repository list".into()),
        };
        if known.len() > MAX
            || !known
                .iter()
                .all(|(k, v)| valid_name(k) && valid_name(v.name()))
        {
            return Err("invalid repository list".into());
        }
        // Links and copies of an operation that was interrupted. No index
        // was ever published from here under this name.
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with(STAGING)
                && entry.file_type()?.is_dir()
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(Self {
            root: OnceLock::new(),
            s3: OnceLock::new(),
            lines: Arc::new(Semaphore::new(LINES)),
            known: RwLock::new(known),
            running: Mutex::default(),
        })
    }

    /// Name the places that may hold repositories, at the start. The store
    /// itself is not asked for anything yet.
    pub(super) fn allow(
        &self,
        dir: &FsPath,
        places: &BackupPlaces,
    ) -> std::result::Result<(), Failure> {
        if let Some(file) = &places.s3 {
            client(file)?;
            let known = self.s3.set(file.clone());
            known.map_err(|_| "--backup-s3 is already set")?;
        }
        let Some(root) = &places.root else {
            return Ok(());
        };
        let (root, data) = (root.canonicalize()?, dir.canonicalize()?);
        if !root.is_dir() || root.starts_with(&data) || data.starts_with(&root) {
            return Err("--backup-root must be a directory apart from --data".into());
        }
        self.root
            .set(root)
            .map_err(|_| "--backup-root is already set".into())
    }

    fn root(&self) -> Result<&FsPath> {
        self.root.get().map(PathBuf::as_path).ok_or_else(|| {
            ApiError(
                StatusCode::BAD_REQUEST,
                "repository_exception",
                "start the server with --backup-root DIRECTORY to use repositories".into(),
            )
        })
    }

    /// The keys are read again each time, so they can be replaced while the
    /// server runs.
    fn bucket(&self, place: &Bucket) -> Result<s3::Client> {
        let refused = |reason: &str| {
            ApiError(
                StatusCode::BAD_REQUEST,
                "repository_exception",
                reason.into(),
            )
        };
        let file = self.s3.get().ok_or_else(|| {
            refused("start the server with --backup-s3 FILE to use repositories in S3")
        })?;
        let client = client(file).map_err(|_| s3::failed("the S3 file cannot be used".into()))?;
        if client.bucket != place.bucket {
            return Err(refused("the operator allows another bucket only"));
        }
        Ok(client)
    }

    fn line(&self) -> Result<Option<OwnedSemaphorePermit>> {
        let line = self.lines.clone().try_acquire_owned();
        line.map(Some).map_err(|_| {
            ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "too many requests wait for the S3 store".into(),
            )
        })
    }

    /// What a request for this repository needs besides a worker.
    fn line_to(&self, name: &str) -> Result<Option<OwnedSemaphorePermit>> {
        let known = self.known.read().map_err(|_| ApiError::internal())?;
        match known.get(name) {
            Some(Location::Bucket(_)) => self.line(),
            _ => Ok(None),
        }
    }

    /// Holds no lock of the server while it waits for a store.
    fn open(&self, name: &str, change: bool) -> Result<Repository> {
        let known = self.known.read().map_err(|_| ApiError::internal())?;
        let location = known.get(name).ok_or_else(|| unknown(name))?.clone();
        drop(known);
        Ok(match location {
            Location::Disk(name) => Repository::Disk(Disk::open(&self.root()?.join(name), change)?),
            Location::Bucket(place) => {
                let remote = Remote::open(self.bucket(&place)?, &place.base_path, change)?;
                Repository::Remote(Box::new(remote))
            }
        })
    }

    fn register(&self, dir: &FsPath, name: &str, location: Option<Location>) -> Result<()> {
        match &location {
            Some(Location::Disk(name)) => Disk::create(&self.root()?.join(name))?,
            Some(Location::Bucket(place)) => {
                Remote::create(self.bucket(place)?, &place.base_path)?;
            }
            None => {}
        }
        let mut known = self.known.write().map_err(|_| ApiError::internal())?;
        let mut next = known.clone();
        match location {
            Some(location) => {
                next.insert(name.to_owned(), location);
                if next.len() > MAX {
                    return Err(invalid("expected at most 16 repositories"));
                }
            }
            None => {
                next.remove(name).ok_or_else(|| unknown(name))?;
            }
        }
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&serde_json::to_vec(&next).map_err(|_| ApiError::internal())?)?;
        file.as_file().sync_all()?;
        file.persist(dir.join(FILE)).map_err(|error| error.error)?;
        *known = next;
        sync_directory(dir)?;
        Ok(())
    }
}

fn client(file: &FsPath) -> std::result::Result<s3::Client, Failure> {
    s3::Client::load(file, |name| std::env::var(name).ok())
}

fn unknown(name: &str) -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "repository_missing_exception",
        format!("[{name}] missing"),
    )
}

pub(super) fn routes() -> Router<Arc<Catalog>> {
    Router::new()
        .route("/_snapshot", get(repositories))
        .route(
            "/_snapshot/{repository}",
            put(register)
                .post(register)
                .get(repositories)
                .delete(repositories),
        )
        .route("/_snapshot/_status", get(running))
        .route("/_snapshot/{repository}/_status", get(running))
        .route(
            "/_snapshot/{repository}/{snapshot}/{index}/_status",
            get(read),
        )
        .route("/_cat/repositories", get(repository_table))
        .route("/_cat/snapshots/{repository}", get(snapshot_table))
        .route("/_snapshot/{repository}/_verify", post(maintain))
        .route("/_snapshot/{repository}/_cleanup", post(maintain))
        .route(
            "/_snapshot/{repository}/{snapshot}",
            put(create).post(create).get(read).delete(remove),
        )
        .route("/_snapshot/{repository}/{snapshot}/_status", get(read))
        .route("/_snapshot/{repository}/{snapshot}/_restore", post(restore))
        .route(
            "/_snapshot/{repository}/{snapshot}/_clone/{target_snapshot}",
            put(copy),
        )
        .layer(DefaultBodyLimit::max(16 * 1024))
}

fn now() -> Result<u64> {
    let age = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ApiError::internal())?;
    u64::try_from(age.as_millis()).map_err(|_| ApiError::internal())
}

/// Nothing here comes from a browser, and most requests take no options.
fn plain(headers: &HeaderMap, options: &[(String, String)], body: &Bytes) -> Result<()> {
    if headers.contains_key("origin") || !options.is_empty() || !body.is_empty() {
        return Err(invalid("expected no options and no body"));
    }
    Ok(())
}

/// The work continues when the client goes away, as a second request for the
/// same backup would find it.
async fn run(
    catalog: Arc<Catalog>,
    line: Option<OwnedSemaphorePermit>,
    work: impl FnOnce(&Catalog) -> Result<Value> + Send + 'static,
) -> Result<Json<Value>> {
    let slot = pressure::indexing(&catalog)?;
    tokio::task::spawn_blocking(move || {
        let result = work(&catalog);
        drop((catalog, slot, line));
        result.map(Json)
    })
    .await
    .map_err(|_| ApiError::internal())?
}

fn taken(name: &str) -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        "invalid_snapshot_name_exception",
        format!("[{name}] snapshot with the same name already exists"),
    )
}

/// Whether the repository can take one more snapshot under this name.
fn admits(repository: &Repository, name: &str) -> Result<()> {
    if repository.has(name)? {
        return Err(taken(name));
    }
    if repository.names()?.len() >= store::MAX_BACKUPS {
        return Err(invalid("a repository holds at most 256 snapshots"));
    }
    Ok(())
}

fn one(path: &HashMap<String, String>, part: &str) -> Result<String> {
    path.get(part)
        .filter(|name| valid_name(name))
        .cloned()
        .ok_or_else(|| {
            ApiError(
                StatusCode::BAD_REQUEST,
                "invalid_snapshot_name_exception",
                "expected one name of lowercase letters, digits, _, - or .".into(),
            )
        })
}

async fn repositories(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    plain(&headers, &options, &body)?;
    let name = path.get("repository").cloned();
    if name.as_deref().is_some_and(|name| !valid_name(name)) {
        return Err(invalid("expected one repository name"));
    }
    run(catalog, None, move |catalog| {
        if method == Method::DELETE {
            let name = name.ok_or_else(ApiError::internal)?;
            // A server that may use repositories may also forget one.
            if catalog.backups.root.get().is_none() && catalog.backups.s3.get().is_none() {
                catalog.mirror.require_standalone()?;
            }
            catalog.backups.register(&catalog.dir, &name, None)?;
            return Ok(json!({"acknowledged":true}));
        }
        let known = catalog
            .backups
            .known
            .read()
            .map_err(|_| ApiError::internal())?;
        let found: Map<String, Value> = known
            .iter()
            .filter(|(key, _)| name.as_ref().is_none_or(|name| name == *key))
            .map(|(key, place)| (key.clone(), place.show()))
            .collect();
        match name {
            Some(name) if found.is_empty() => Err(unknown(&name)),
            _ => Ok(Value::Object(found)),
        }
    })
    .await
}

async fn register(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    plain(&headers, &options, &Bytes::new())?;
    let name = path.get("repository").filter(|name| valid_name(name));
    let name = name
        .cloned()
        .ok_or_else(|| invalid("expected one repository name"))?;
    let body = parse_json(&body)?;
    let fields = query::object(&body, &["type", "settings"])?;
    let settings = &body["settings"];
    let plain = |name: &str| settings[name].as_str().filter(|place| valid_name(place));
    let location = match fields.get("type").and_then(Value::as_str) {
        Some("fs") => {
            query::object(settings, &["location"])?;
            Location::Disk(
                plain("location")
                    .ok_or_else(|| invalid("location must be the plain name of one directory"))?
                    .to_owned(),
            )
        }
        Some("s3") => {
            query::object(settings, &["bucket", "base_path"])?;
            let (Some(bucket), Some(base)) = (settings["bucket"].as_str(), plain("base_path"))
            else {
                return Err(invalid(
                    "expected bucket, and base_path as one plain name in it",
                ));
            };
            Location::Bucket(Bucket {
                bucket: bucket.to_owned(),
                base_path: base.to_owned(),
            })
        }
        _ => return Err(invalid("only repositories of type fs and s3 are supported")),
    };
    let line = match location {
        Location::Bucket(_) => catalog.backups.line()?,
        Location::Disk(_) => None,
    };
    run(catalog, line, move |catalog| {
        catalog
            .backups
            .register(&catalog.dir, &name, Some(location))?;
        Ok(json!({"acknowledged":true}))
    })
    .await
}

async fn maintain(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    plain(&headers, &options, &body)?;
    let name = path.get("repository").cloned().unwrap_or_default();
    let clean = uri.path().ends_with("/_cleanup");
    let line = catalog.backups.line_to(&name)?;
    run(catalog, line, move |catalog| {
        let repository = catalog.backups.open(&name, true)?;
        // Reads every description, so a damaged one shows up here as well.
        if clean {
            let (blobs, bytes) = repository.sweep()?;
            return Ok(json!({"results":{"deleted_bytes":bytes,"deleted_blobs":blobs}}));
        }
        for name in repository.names()? {
            repository.read(&name)?;
        }
        Ok(json!({"nodes":{"local":{"name":"RustSearch"}}}))
    })
    .await
}

/// `wait_for_completion` decides about the answer only.
fn waits(options: &[(String, String)]) -> Result<bool> {
    match options {
        [] => Ok(false),
        [(name, value)] if name == "wait_for_completion" => match value.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(invalid("wait_for_completion must be true or false")),
        },
        _ => Err(invalid("only wait_for_completion is supported")),
    }
}

/// Which indexes a body names. None stands for all of them.
fn selection(body: &Value) -> Result<Option<Vec<String>>> {
    let names: Vec<&str> = match body.get("indices") {
        None => return Ok(None),
        Some(Value::String(text)) => text.split(',').collect(),
        Some(Value::Array(names)) => names
            .iter()
            .map(Value::as_str)
            .collect::<Option<_>>()
            .ok_or_else(|| invalid("indices must hold names"))?,
        _ => return Err(invalid("indices must be a list of names")),
    };
    if let ["*" | "_all"] = names.as_slice() {
        return Ok(None);
    }
    let mut found = Vec::new();
    for name in names {
        if !valid_name(name) || found.iter().any(|known| known == name) {
            return Err(invalid(
                "indices takes different exact names, or * for all indexes",
            ));
        }
        found.push(name.to_owned());
    }
    if found.is_empty() || found.len() > 32 {
        return Err(invalid("expected 1 to 32 indexes"));
    }
    Ok(Some(found))
}

/// Options that would change the outcome are refused, not ignored.
fn only_false(body: &Value, names: &[&str]) -> Result<()> {
    for name in names {
        if body.get(name).is_some_and(|value| value != &json!(false)) {
            return Err(invalid(&format!("{name} is not supported here")));
        }
    }
    Ok(())
}

/// Seconds and milliseconds since 1970 as a date in UTC.
fn date(millis: u64) -> String {
    let (seconds, millis) = (millis / 1000, millis % 1000);
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Years that start in March put the leap day last.
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let of_era = shifted % 146_097;
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

fn describe(manifest: &Manifest) -> Value {
    let count = manifest.indices.len();
    json!({
        "snapshot": manifest.snapshot, "uuid": manifest.uuid, "version": manifest.version,
        "indices": manifest.indices.keys().collect::<Vec<_>>(), "data_streams": [],
        "include_global_state": false, "state": "SUCCESS",
        "start_time": date(manifest.start), "start_time_in_millis": manifest.start,
        "end_time": date(manifest.end), "end_time_in_millis": manifest.end,
        "duration_in_millis": manifest.end.saturating_sub(manifest.start), "failures": [],
        "shards": {"total": count, "failed": 0, "successful": count},
    })
}

async fn create(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    plain(&headers, &[], &Bytes::new())?;
    let wait = waits(&options)?;
    let (repository, name) = (
        path.get("repository").cloned().unwrap_or_default(),
        one(&path, "snapshot")?,
    );
    let body = if body.is_empty() {
        json!({})
    } else {
        parse_json(&body)?
    };
    let flags = ["ignore_unavailable", "include_global_state", "partial"];
    query::object(&body, &["indices", flags[0], flags[1], flags[2]])?;
    only_false(&body, &flags)?;
    let wanted = selection(&body)?;
    let line = catalog.backups.line_to(&repository)?;
    run(catalog, line, move |catalog| {
        let start = now()?;
        let place = repository;
        let repository = catalog.backups.open(&place, true)?;
        admits(&repository, &name)?;
        let names = catalog.chosen(wanted)?;
        #[cfg(unix)]
        if let Some(group) = &catalog.cluster {
            group.0.leading()?;
            if names.is_empty() {
                return Err(invalid("this member knows no index to store"));
            }
        }
        let uuid = generate_id()?;
        // The open repository above excludes a second run in the same place.
        let running = Running {
            snapshot: name.clone(),
            uuid: uuid.clone(),
            start,
            indices: names.clone(),
            done: 0,
        };
        let mut list = catalog
            .backups
            .running
            .lock()
            .map_err(|_| ApiError::internal())?;
        list.insert(place.clone(), running);
        drop(list);
        let mark = Mark(&catalog.backups, &place);
        // Links on the disk of the index, so writes wait only for a moment.
        let staging = tempfile::Builder::new()
            .prefix(STAGING)
            .tempdir_in(&catalog.dir)?;
        let mut held = Vec::new();
        for name in names {
            let to = staging.path().join(&name);
            held.push((catalog.hold(&name, &to)?, to, name));
        }
        let mut manifest = Manifest {
            format: 1,
            snapshot: name,
            uuid,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            start,
            end: start,
            new_files: 0,
            new_bytes: 0,
            indices: BTreeMap::new(),
        };
        for (mut saved, from, name) in held {
            // Never store what could not be opened again.
            verify_segments(&from)?;
            let mut files = Vec::new();
            for entry in fs::read_dir(&from)? {
                let file = entry?.file_name();
                files.push(file.into_string().map_err(|_| ApiError::internal())?);
            }
            files.sort_unstable();
            for file in files {
                let (blob, added) = repository.store(&from.join(&file), &file)?;
                if let Some(bytes) = added {
                    manifest.new_files += 1;
                    manifest.new_bytes += bytes;
                }
                saved.files.push(blob);
            }
            manifest.indices.insert(name, saved);
            mark.advance();
        }
        manifest.end = now()?.max(start);
        repository.publish(&manifest)?;
        Ok(if wait {
            json!({"snapshot":describe(&manifest)})
        } else {
            json!({"accepted":true})
        })
    })
    .await
}

async fn read(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    plain(&headers, &options, &body)?;
    let status = uri.path().ends_with("/_status");
    let repository = path.get("repository").cloned().unwrap_or_default();
    let every = !status
        && path
            .get("snapshot")
            .is_some_and(|name| matches!(name.as_str(), "_all" | "*"));
    let name = if every {
        None
    } else {
        Some(one(&path, "snapshot")?)
    };
    let only = path.get("index").cloned();
    let line = catalog.backups.line_to(&repository)?;
    run(catalog, line, move |catalog| {
        let opened = catalog.backups.open(&repository, false)?;
        let names = match name {
            Some(name) => vec![name],
            None => opened.names()?,
        };
        let mut found = Vec::new();
        for name in names {
            let mut manifest = opened.read(&name)?;
            if let Some(index) = &only {
                manifest.indices.retain(|name, _| name == index);
                if manifest.indices.is_empty() {
                    return Err(absent(index));
                }
            }
            found.push(manifest);
        }
        found.sort_by(|a, b| (a.start, &a.snapshot).cmp(&(b.start, &b.snapshot)));
        let rows: Vec<Value> = if status {
            found
                .iter()
                .map(|manifest| progress(&repository, manifest))
                .collect()
        } else {
            found.iter().map(describe).collect()
        };
        Ok(json!({ "snapshots": rows }))
    })
    .await
}

/// What a finished backup holds and what it added to the repository.
fn progress(repository: &str, manifest: &Manifest) -> Value {
    let shards = |count: usize| json!({"initializing":0,"started":0,"finalizing":0,"done":count,"failed":0,"total":count});
    let size = |saved: &Saved| {
        let bytes: u64 = saved.files.iter().map(|file| file.bytes).sum();
        (saved.files.len() as u64, bytes)
    };
    let mut all = (0, 0);
    let indices: Map<String, Value> = manifest
        .indices
        .iter()
        .map(|(name, saved)| {
            let (files, bytes) = size(saved);
            all = (all.0 + files, all.1 + bytes);
            let stats = json!({"total":{"file_count":files,"size_in_bytes":bytes}});
            (
                name.clone(),
                json!({"shards_stats":shards(1),"stats":stats}),
            )
        })
        .collect();
    json!({
        "snapshot": manifest.snapshot, "repository": repository, "uuid": manifest.uuid,
        "state": "SUCCESS", "include_global_state": false,
        "shards_stats": shards(manifest.indices.len()),
        "stats": {
            "incremental": {"file_count": manifest.new_files, "size_in_bytes": manifest.new_bytes},
            "total": {"file_count": all.0, "size_in_bytes": all.1},
            "start_time_in_millis": manifest.start,
            "time_in_millis": manifest.end.saturating_sub(manifest.start),
        },
        "indices": indices,
    })
}

/// Snapshots that are being made at this moment. Finished ones have a
/// status under their own name.
async fn running(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    plain(&headers, &options, &body)?;
    let wanted = path.get("repository");
    if let Some(name) = wanted {
        let known = catalog
            .backups
            .known
            .read()
            .map_err(|_| ApiError::internal())?;
        if !known.contains_key(name) {
            return Err(unknown(name));
        }
    }
    let list = catalog
        .backups
        .running
        .lock()
        .map_err(|_| ApiError::internal())?
        .clone();
    let rows: Vec<Value> = list
        .iter()
        .filter(|(place, _)| wanted.is_none_or(|name| name == *place))
        .map(|(place, run)| {
            let total = run.indices.len();
            let indices: Map<String, Value> = run
                .indices
                .iter()
                .enumerate()
                .map(|(at, name)| {
                    let done = usize::from(at < run.done);
                    let shards = json!({"initializing":0,"started":1 - done,"finalizing":0,
                        "done":done,"failed":0,"total":1});
                    (name.clone(), json!({"shards_stats":shards}))
                })
                .collect();
            json!({"snapshot":run.snapshot,"repository":place,"uuid":run.uuid,"state":"STARTED",
                "include_global_state":false,"shards_stats":{"initializing":0,
                "started":total - run.done,"finalizing":0,"done":run.done,"failed":0,"total":total},
                "stats":{"start_time_in_millis":run.start},"indices":indices})
        })
        .collect();
    Ok(Json(json!({ "snapshots": rows })))
}

/// Tables follow the rules of the other `_cat` routes.
fn admin(scoped: &Option<Extension<ScopedGrant>>) -> Result<()> {
    if scoped.is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "snapshot tables require admin".into(),
        ));
    }
    Ok(())
}

async fn repository_table(
    State(catalog): State<Arc<Catalog>>,
    Query(options): Query<Vec<(String, String)>>,
    scoped: Option<Extension<ScopedGrant>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    admin(&scoped)?;
    plain(&headers, &[], &body)?;
    let columns = cat::Table::Repositories.columns(&options)?;
    let known = catalog
        .backups
        .known
        .read()
        .map_err(|_| ApiError::internal())?;
    let row = |(name, place): (&String, &Location)| -> Value {
        let cell = |kind: &str| {
            if kind == "id" {
                name.as_str()
            } else {
                place.kind()
            }
        };
        let row = columns
            .iter()
            .map(|&(label, kind)| (label.to_owned(), cell(kind).into()));
        Value::Object(row.collect())
    };
    Ok(Json(known.iter().map(row).collect()))
}

async fn snapshot_table(
    State(catalog): State<Arc<Catalog>>,
    Path(repository): Path<String>,
    Query(options): Query<Vec<(String, String)>>,
    scoped: Option<Extension<ScopedGrant>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    admin(&scoped)?;
    plain(&headers, &[], &body)?;
    let columns = cat::Table::Snapshots.columns(&options)?;
    let line = catalog.backups.line_to(&repository)?;
    run(catalog, line, move |catalog| {
        let opened = catalog.backups.open(&repository, false)?;
        let mut found = Vec::new();
        for name in opened.names()? {
            found.push(opened.read(&name)?);
        }
        found.sort_by(|a, b| (a.start, &a.snapshot).cmp(&(b.start, &b.snapshot)));
        let mut rows = Vec::new();
        for manifest in &found {
            let count = manifest.indices.len().to_string();
            let mut row = Map::new();
            for &(label, kind) in &columns {
                let value = match kind {
                    "id" => manifest.snapshot.clone(),
                    "status" => "SUCCESS".into(),
                    "start_epoch" => (manifest.start / 1000).to_string(),
                    "start_time" => stats::time(manifest.start / 1000),
                    "end_epoch" => (manifest.end / 1000).to_string(),
                    "end_time" => stats::time(manifest.end / 1000),
                    "duration" => tasks::human(Duration::from_millis(
                        manifest.end.saturating_sub(manifest.start),
                    )),
                    "indices" | "successful_shards" | "total_shards" => count.clone(),
                    "failed_shards" => "0".into(),
                    _ => return Err(ApiError::internal()),
                };
                row.insert(label.to_owned(), value.into());
            }
            rows.push(Value::Object(row));
        }
        Ok(Value::Array(rows))
    })
    .await
}

async fn remove(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    plain(&headers, &options, &body)?;
    let repository = path.get("repository").cloned().unwrap_or_default();
    let name = one(&path, "snapshot")?;
    let line = catalog.backups.line_to(&repository)?;
    run(catalog, line, move |catalog| {
        let repository = catalog.backups.open(&repository, true)?;
        repository.remove(&name)?;
        // The snapshot is gone. Files that stay behind cost only space.
        if repository.sweep().is_err() {
            eprintln!("RustSearch removed a snapshot but not all of its files");
        }
        Ok(json!({"acknowledged":true}))
    })
    .await
}

fn absent(index: &str) -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "index_not_found_exception",
        format!("the snapshot holds no index [{index}]"),
    )
}

/// A second snapshot of indexes that a first one holds. Copies no file.
async fn copy(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    plain(&headers, &options, &Bytes::new())?;
    let repository = path.get("repository").cloned().unwrap_or_default();
    let (name, target) = (one(&path, "snapshot")?, one(&path, "target_snapshot")?);
    let body = parse_json(&body)?;
    if !query::object(&body, &["indices"])?.contains_key("indices") {
        return Err(invalid("indices is required"));
    }
    let wanted = selection(&body)?;
    let line = catalog.backups.line_to(&repository)?;
    run(catalog, line, move |catalog| {
        let start = now()?;
        let repository = catalog.backups.open(&repository, true)?;
        let mut manifest = repository.read(&name)?;
        admits(&repository, &target)?;
        if let Some(names) = wanted {
            if let Some(name) = names.iter().find(|n| !manifest.indices.contains_key(*n)) {
                return Err(absent(name));
            }
            manifest.indices.retain(|name, _| names.contains(name));
        }
        manifest.snapshot = target;
        manifest.uuid = generate_id()?;
        (manifest.start, manifest.end) = (start, now()?.max(start));
        (manifest.new_files, manifest.new_bytes) = (0, 0);
        repository.publish(&manifest)?;
        Ok(json!({"acknowledged":true}))
    })
    .await
}

/// `rename_pattern` with one group: text around a single `(.+)`.
struct Rename {
    before: String,
    after: String,
    to: String,
}

impl Rename {
    fn parse(body: &Value) -> Result<Option<Self>> {
        let text = |name: &str| match body.get(name) {
            None => Ok(None),
            Some(value) => query::string(value).map(Some),
        };
        let (pattern, to) = match (text("rename_pattern")?, text("rename_replacement")?) {
            (None, None) => return Ok(None),
            (Some(pattern), Some(to)) => (pattern, to),
            _ => {
                return Err(invalid(
                    "rename_pattern and rename_replacement belong together",
                ));
            }
        };
        let literal = |text: &str| {
            text.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
        };
        let (before, after) = pattern
            .split_once("(.+)")
            .filter(|(before, after)| literal(before) && literal(after))
            .ok_or_else(|| {
                invalid("rename_pattern must be plain text around one (.+), such as (.+)")
            })?;
        if to.len() > 256 || to.replace("$1", "").contains(['$', '\\']) {
            return Err(invalid("rename_replacement may refer to $1 only"));
        }
        Ok(Some(Self {
            before: before.to_owned(),
            after: after.to_owned(),
            to: to.to_owned(),
        }))
    }

    /// What a regular expression would do: the first place where the text
    /// before fits, and from there as much as possible.
    fn apply(&self, name: &str) -> String {
        for (at, _) in name.match_indices(&self.before) {
            let start = at + self.before.len();
            if let Some(end) = name[start..]
                .rfind(&self.after)
                .filter(|length| *length > 0)
            {
                let group = &name[start..start + end];
                let rest = &name[start + end + self.after.len()..];
                return format!("{}{}{rest}", &name[..at], self.to.replace("$1", group));
            }
        }
        name.to_owned()
    }
}

fn refused(reason: String) -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        "snapshot_restore_exception",
        reason,
    )
}

async fn restore(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    plain(&headers, &[], &Bytes::new())?;
    let wait = waits(&options)?;
    let repository = path.get("repository").cloned().unwrap_or_default();
    let name = one(&path, "snapshot")?;
    let body = if body.is_empty() {
        json!({})
    } else {
        parse_json(&body)?
    };
    let flags = [
        "ignore_unavailable",
        "include_global_state",
        "include_aliases",
        "partial",
    ];
    let mut known = vec!["indices", "rename_pattern", "rename_replacement"];
    known.extend(flags);
    query::object(&body, &known)?;
    only_false(&body, &flags)?;
    let wanted = selection(&body)?;
    let rename = Rename::parse(&body)?;
    let line = catalog.backups.line_to(&repository)?;
    run(catalog, line, move |catalog| {
        // A group learns of an index only through its log.
        catalog.mirror.require_standalone()?;
        let opened = catalog.backups.open(&repository, false)?;
        let mut manifest = opened.read(&name)?;
        let mut plan = BTreeMap::new();
        for index in wanted.unwrap_or_else(|| manifest.indices.keys().cloned().collect()) {
            let saved = manifest
                .indices
                .remove(&index)
                .ok_or_else(|| absent(&index))?;
            let target = rename.as_ref().map_or(index.clone(), |r| r.apply(&index));
            if !valid_name(&target) {
                return Err(refused(format!(
                    "[{index}] would get an invalid index name"
                )));
            }
            if plan.insert(target, saved).is_some() {
                return Err(refused("two indexes would get the same name".into()));
            }
        }
        catalog.restore(&opened, &plan)?;
        let count = plan.len();
        Ok(if wait {
            json!({"snapshot":{"snapshot":name,"indices":plan.keys().collect::<Vec<_>>(),
                "shards":{"total":count,"failed":0,"successful":count}}})
        } else {
            json!({"accepted":true})
        })
    })
    .await
}

impl Catalog {
    fn chosen(&self, wanted: Option<Vec<String>>) -> Result<Vec<String>> {
        let Some(names) = wanted else {
            // Leaving something out in silence is worse than a refusal.
            if !self.stream_names()?.is_empty() {
                return Err(invalid(
                    "name the indexes, data streams cannot be part of a snapshot",
                ));
            }
            let indices = self.indices.read().map_err(|_| ApiError::internal())?;
            let mut names: Vec<_> = indices.keys().cloned().collect();
            names.sort_unstable();
            return Ok(names);
        };
        for name in &names {
            let indices = self.indices.read().map_err(|_| ApiError::internal())?;
            if self.is_stream(name)? || self.aliases.resolve(name)?.is_some() {
                return Err(invalid("name physical indexes, not aliases or streams"));
            }
            if !indices.contains_key(name) {
                return Err(self.absent(name, "unknown index"));
            }
        }
        Ok(names)
    }

    /// Link the committed files of one index to a new directory.
    fn hold(&self, name: &str, to: &FsPath) -> Result<Saved> {
        #[cfg(unix)]
        let group = self.cluster.as_ref().map(|owner| &owner.0);
        // As for every write of a group, before any lock of the catalog.
        #[cfg(unix)]
        let _order = match group {
            Some(group) => Some(group.order.read().map_err(|_| ApiError::internal())?),
            None => None,
        };
        let indices = self.indices.read().map_err(|_| ApiError::internal())?;
        let entry = indices
            .get(name)
            .ok_or_else(|| self.absent(name, "unknown index"))?;
        // No write is halfway, also not one of several batches.
        let _writes = entry.exclusive()?;
        let active = entry.read()?;
        let root = self.dir.join(format!("index-{name}"));
        active
            .index
            .branch(active.path.as_deref().unwrap_or(&root), to)?;
        #[cfg(unix)]
        if let Some(group) = group {
            // A leader can be deposed without knowing it. Only a majority
            // that logs something after this moment proves that no other
            // leader acknowledged a write before it. The entry sets the
            // block to what it is.
            let term = active.index.clock().primary_term;
            group.block(name, term, entry.block.active()).map_err(|_| {
                ApiError(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "snapshot_exception",
                    "no majority confirmed this leader, no snapshot was made".into(),
                )
            })?;
        }
        Ok(Saved {
            docs: active.index.num_docs(),
            dynamic: active.path.is_some(),
            blocked: entry.block.active(),
            import_id: entry.import_id.clone(),
            files: Vec::new(),
        })
    }

    fn vacant(&self, name: &str, indices: &HashMap<String, Entry>) -> Result<()> {
        let path = self.dir.join(format!("index-{name}"));
        if indices.contains_key(name)
            || self.aliases.resolve(name)?.is_some()
            || self.is_stream(name)?
            || path.symlink_metadata().is_ok()
        {
            return Err(refused(format!(
                "cannot restore index [{name}] because an index, alias or stream with that name exists"
            )));
        }
        // A data stream template keeps its names for streams.
        self.templates.resolve(name)?;
        Ok(())
    }

    /// Build every index beside the live ones, then publish them together.
    fn restore(&self, repository: &Repository, plan: &BTreeMap<String, Saved>) -> Result<()> {
        let _creation = self.creating.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "index creation already in progress".into(),
            ),
            TryLockError::Poisoned(_) => ApiError::internal(),
        })?;
        {
            let indices = self.indices.read().map_err(|_| ApiError::internal())?;
            if self.capacity(indices.len())? + plan.len() > 32 {
                return Err(invalid("this server supports up to 32 open indexes"));
            }
            for name in plan.keys() {
                self.vacant(name, &indices)?;
            }
        }
        let staging = tempfile::Builder::new()
            .prefix(STAGING)
            .tempdir_in(&self.dir)?;
        for (name, saved) in plan {
            let root = staging.path().join(name);
            fs::create_dir(&root)?;
            let generation = saved.dynamic.then(|| new_generation(&root)).transpose()?;
            let target = generation.as_ref().map_or(root.as_path(), |dir| dir.path());
            for blob in &saved.files {
                repository.fetch(blob, &target.join(&blob.name))?;
            }
            verify_segments(target)?;
            if saved.blocked {
                super::block::Block::default().set(&root, true)?;
            }
            if let Some(id) = &saved.import_id {
                let mut file = fs::File::create_new(root.join(super::IMPORT_MARKER))?;
                file.write_all(id.as_bytes())?;
                file.sync_all()?;
            }
            if let Some(dir) = generation {
                publish(dir)?;
            }
            sync_directory(&root)?;
            // Open it once the way a restart does, before anyone sees it.
            let staged = Entry::open(&root)?;
            if staged.read()?.index.num_docs() != saved.docs {
                return Err(ApiError::internal());
            }
        }
        let mut indices = self.indices.write().map_err(|_| ApiError::internal())?;
        let mut opened: Vec<(&String, Entry)> = Vec::new();
        let result = plan.keys().try_for_each(|name| {
            self.vacant(name, &indices)?;
            let path = self.dir.join(format!("index-{name}"));
            fs::rename(staging.path().join(name), &path)?;
            match Entry::open(&path).and_then(|entry| self.logged(entry, &path)) {
                Ok(entry) => opened.push((name, entry)),
                Err(error) => {
                    fs::rename(&path, staging.path().join(name))?;
                    return Err(error);
                }
            }
            Ok(())
        });
        if let Err(error) = result {
            // All or nothing. No request has seen any of them yet.
            for (name, entry) in opened {
                drop(entry);
                let path = self.dir.join(format!("index-{name}"));
                fs::rename(path, staging.path().join(name))?;
            }
            return Err(error);
        }
        for (name, entry) in opened {
            indices.insert(name.clone(), entry);
        }
        self.namespace.confirm(&self.dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_written_in_utc() {
        for (millis, text) in [
            (0, "1970-01-01T00:00:00.000Z"),
            (951_782_400_000, "2000-02-29T00:00:00.000Z"),
            (1_709_251_199_999, "2024-02-29T23:59:59.999Z"),
            (1_709_251_200_000, "2024-03-01T00:00:00.000Z"),
            (1_798_200_788_786, "2026-12-25T12:13:08.786Z"),
            (4_102_444_799_000, "2099-12-31T23:59:59.000Z"),
        ] {
            assert_eq!(date(millis), text);
        }
    }

    #[test]
    fn renaming_follows_a_regular_expression_with_one_group() {
        let apply = |pattern: &str, to: &str, name: &str| {
            let body = json!({"rename_pattern":pattern,"rename_replacement":to});
            Rename::parse(&body).ok().flatten().unwrap().apply(name)
        };
        assert_eq!(apply("(.+)", "old-$1", "items"), "old-items");
        assert_eq!(apply("(.+)", "$1-$1", "a"), "a-a");
        assert_eq!(apply("index_(.+)", "copy_$1", "index_a"), "copy_a");
        assert_eq!(apply("index_(.+)", "copy_$1", "my_index_a"), "my_copy_a");
        assert_eq!(apply("index_(.+)", "copy_$1", "other"), "other");
        assert_eq!(apply("index_(.+)", "copy_$1", "index_"), "index_");
        assert_eq!(apply("a(.+)b", "[$1]", "xaabbby"), "x[abb]y");
        for (pattern, to) in [
            (".*", "x"),
            ("(.*)", "x$1"),
            ("(.+)(.+)", "$1"),
            ("^(.+)$", "$1"),
            ("(.+)", "$2"),
            ("(.+)", "\\$1"),
        ] {
            let body = json!({"rename_pattern":pattern,"rename_replacement":to});
            assert!(Rename::parse(&body).is_err(), "{pattern} {to}");
        }
        assert!(Rename::parse(&json!({"rename_pattern":"(.+)"})).is_err());
        assert!(Rename::parse(&json!({})).ok().unwrap().is_none());
    }
}
