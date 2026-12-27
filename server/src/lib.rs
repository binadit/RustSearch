//! Single-node, loopback-only subset of the OpenSearch HTTP API.
mod aliases;
mod analyze;
mod backup;
pub use backup::BackupPlaces;
#[cfg(unix)]
pub mod ballot;
mod block;
mod cat;
mod closed;
#[cfg(unix)]
mod cluster;
mod compression;
mod condition;
pub use condition::{Conditioned, DocumentCondition, EditableFields};
pub mod consensus;
mod dashboard;
mod deadline;
mod encode;
mod explain;
mod field_caps;
mod field_mapping;
mod flush;
mod global_bulk;
mod highlight;
mod hit_revision;
mod increment;
mod infer;
mod ingest;
mod inventory;
#[cfg(unix)]
pub mod journal;
mod layout;
mod mget;
mod msearch;
mod multi_count;
mod multi_read;
mod multi_search;
mod page;
mod pipelines;
mod pit;
mod pressure;
mod publication;
pub use pit::PitOwner;
pub use pressure::AdminAdmission;
use pressure::admission;
mod query;
mod rank_eval;
mod refresh;
mod reindex;
mod replication;
mod resolve;
mod search_pipeline;
mod search_template;
mod segments;
mod settings;
mod shards;
pub use shards::router_app;
mod source_filter;
mod source_grant;
pub use source_grant::{ProjectedSource, SourceGrant};
mod stats;
mod streams;
mod suggest;
mod tasks;
mod templates;
mod term_vectors;
pub mod tls;
#[cfg(unix)]
mod translog;
mod validate;
mod vectors;
mod verify;
mod versions;
pub use aliases::ScopedGrant;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
pub use replication::{restore_identified_snapshot, restore_snapshot};
use rustsearch_core::{Index, Revision};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::Write,
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::Instant,
};
use tokio::sync::Semaphore;
pub use verify::verify_index;
use versions::Guard;

type Result<T> = std::result::Result<T, ApiError>;
#[derive(Debug)]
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
            rustsearch_core::Error::PublicationUncertain => ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "publication_uncertain",
                "write may have committed, reopen and verify all affected IDs and revisions before retrying".into(),
            ),
            rustsearch_core::Error::DeleteCapacity => ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "delete history at capacity".into(),
            ),
            _ => Self::internal(),
        }
    }
}

#[test]
fn uncertain_commit_is_a_request_level_error() {
    let error = ApiError::from(rustsearch_core::Error::PublicationUncertain);
    assert_eq!(error.0, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(error.1, "publication_uncertain");
    assert!(error.2.contains("verify"));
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

struct Generation {
    index: Index,
    // Legacy and explicitly mapped indexes have no generation directory.
    path: Option<PathBuf>,
}

const IMPORT_MARKER: &str = ".import-id";
fn valid_import_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn initial_mapping(bytes: &[u8], template: Option<query::Schema>) -> Result<Initial<'static>> {
    let input = if bytes.is_empty() && template.is_some() {
        json!({})
    } else {
        parse_json(bytes)?
    };
    mapping_from_value(input, template)
}

fn mapping_from_value(
    mut input: Value,
    template: Option<query::Schema>,
) -> Result<Initial<'static>> {
    settings::take(&mut input)?;
    if input == json!({})
        && let Some(mapping) = template
    {
        return Ok(Initial::Empty(mapping, None));
    }
    let meta = input
        .get_mut("mappings")
        .and_then(Value::as_object_mut)
        .and_then(|v| v.remove("_meta"));
    let import_id = meta
        .map(|m| -> Result<String> {
            query::object(&m, &["rustsearch_import_id"])?;
            let id = query::string(&m["rustsearch_import_id"])?;
            if !valid_import_id(id) {
                return Err(invalid(
                    "expected a 64-digit lowercase hexadecimal import identifier",
                ));
            }
            Ok(id.to_owned())
        })
        .transpose()?;
    let mut schema = query::mappings(&input)?;
    if let Some(mapping) = template {
        for (field, kind) in mapping {
            if schema
                .insert(field, kind)
                .is_some_and(|existing| existing != kind)
            {
                return Err(invalid("mapping conflicts with index template"));
            }
        }
    }
    Ok(Initial::Empty(schema, import_id))
}

struct Entry {
    stream: bool,
    import_id: Option<String>,
    generation: RwLock<Generation>,
    // A read-modify-write must be serialized with bulk and replacement writes.
    writes: Mutex<()>,
    block: block::Block,
    current_sync: publication::Barrier,
    #[cfg(unix)]
    translog: Option<Mutex<translog::Translog>>,
    #[cfg(unix)]
    cluster: Option<cluster::Binding>,
}

#[cfg(unix)]
#[derive(serde::Serialize)]
struct LoggedBatch<'a> {
    partial: bool,
    changes: &'a Changes,
}
#[cfg(unix)]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayedBatch {
    partial: bool,
    changes: Changes,
}

#[cfg(unix)]
fn unresolved() -> ApiError {
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "publication_uncertain",
        "transaction log holds an unconfirmed batch, restart the writer to resolve it before retrying"
            .into(),
    )
}

impl Entry {
    fn new(index: Index, path: Option<PathBuf>) -> Self {
        Self {
            stream: false,
            import_id: None,
            generation: RwLock::new(Generation { index, path }),
            writes: Mutex::new(()),
            block: Default::default(),
            current_sync: Default::default(),
            #[cfg(unix)]
            translog: None,
            #[cfg(unix)]
            cluster: None,
        }
    }

    /// Bind the log beside a published index and resolve its unconfirmed batch.
    /// Returns whether that batch had to be applied again.
    #[cfg(unix)]
    fn attach_translog(&mut self, root: &FsPath) -> Result<bool> {
        let clock = self.read()?.index.clock();
        let (mut log, tail) = translog::Translog::open(root, clock)?;
        let mut replayed = false;
        if let Some(tail) = tail {
            let batch: ReplayedBatch =
                serde_json::from_slice(&tail.payload).map_err(|_| ApiError::internal())?;
            if tail.advanced > batch.changes.len() as u64 {
                return Err(ApiError::internal());
            }
            // One commit publishes a whole batch. A moved clock means it landed.
            if tail.advanced == 0 {
                match self.apply_unlogged(batch.changes, batch.partial) {
                    Ok(_) => replayed = true,
                    Err(error)
                        if error.1 != "publication_uncertain" && error.0.is_client_error() =>
                    {
                        log.abort(tail.record)?;
                        self.translog = Some(Mutex::new(log));
                        return Ok(false);
                    }
                    Err(error) => return Err(error),
                }
            }
            log.commit(tail.record, self.read()?.index.clock())?;
        }
        self.translog = Some(Mutex::new(log));
        Ok(replayed)
    }

    // Called with the per-index writes mutex held.
    fn apply(&self, changes: Changes, partial: bool) -> Result<Vec<Option<String>>> {
        // In a group the batch is applied by the member thread, here and
        // on every other member, once a majority has logged it.
        #[cfg(unix)]
        if let Some(binding) = &self.cluster {
            return binding.apply(self, &changes, partial);
        }
        #[cfg(unix)]
        if let Some(log) = &self.translog {
            let mut log = log.lock().map_err(|_| ApiError::internal())?;
            if let Some((record, saved)) = log.pending() {
                // An earlier publication was confirmed late in this process.
                let clock = self.read()?.index.clock();
                if clock.seq_no == saved.seq_no {
                    return Err(unresolved());
                }
                log.commit(record, clock).map_err(|_| unresolved())?;
            }
            let mut payload = translog::Limited::default();
            serde_json::to_writer(
                &mut payload,
                &LoggedBatch {
                    partial,
                    changes: &changes,
                },
            )
            .map_err(|_| {
                ApiError(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "content_too_long_exception",
                    "batch exceeds the transaction log record limit".into(),
                )
            })?;
            let record = log.append(&payload.0).map_err(|_| unresolved())?;
            drop(payload);
            #[cfg(test)]
            if translog::tests::interrupted(log.dir(), translog::tests::Stage::Logged) {
                return Err(ApiError::internal());
            }
            return match self.apply_unlogged(changes, partial) {
                Ok(result) => {
                    #[cfg(test)]
                    if translog::tests::interrupted(log.dir(), translog::tests::Stage::Committed) {
                        return Err(ApiError::internal());
                    }
                    let clock = self.read()?.index.clock();
                    log.commit(record, clock).map_err(|_| unresolved())?;
                    Ok(result)
                }
                Err(error) if error.1 == "publication_uncertain" => Err(error),
                // Every other failure precedes the commit or CURRENT switch.
                Err(error) => {
                    log.abort(record).map_err(|_| unresolved())?;
                    Err(error)
                }
            };
        }
        self.apply_unlogged(changes, partial)
    }

    fn open(root: &FsPath) -> Result<Self> {
        let block = block::Block::open(root)?;
        if let Some(path) = Self::active_generation(root)? {
            let mut entry = Self::new(Index::open(&path)?, Some(path));
            entry.block = block;
            Ok(entry)
        } else {
            let mut entry = Self::new(Index::open(root)?, None);
            entry.block = block;
            let path = root.join(IMPORT_MARKER);
            match path.symlink_metadata() {
                Ok(meta) if meta.is_file() && meta.len() == 64 => {
                    let id = fs::read_to_string(path)?;
                    if !valid_import_id(&id) {
                        return Err(ApiError::internal());
                    }
                    entry.import_id = Some(id);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Err(ApiError::internal()),
            }
            Ok(entry)
        }
    }

    fn active_generation(root: &FsPath) -> Result<Option<PathBuf>> {
        let marker = root.join("CURRENT");
        let info = match marker.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !info.is_file() || info.len() > 128 {
            return Err(ApiError::internal());
        }
        let name = fs::read_to_string(marker)?;
        if !name
            .strip_prefix("generation-")
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Err(ApiError::internal());
        }
        let path = root.join(name);
        if !path.symlink_metadata()?.is_dir() {
            return Err(ApiError::internal());
        }
        Ok(Some(path))
    }

    fn read(&self) -> Result<std::sync::RwLockReadGuard<'_, Generation>> {
        self.generation.read().map_err(|_| ApiError::internal())
    }

    // Called with the per-index writes mutex held. Queries can read the
    // previous generation throughout the rebuild, even if the new write fails.
    fn apply_unlogged(&self, changes: Changes, partial: bool) -> Result<Vec<Option<String>>> {
        let current = self.read()?;
        let write = |index: &Index, changes: Changes| -> Result<Vec<Option<String>>> {
            Ok(index.write_versioned(changes, partial)?)
        };
        let Some(old) = current.path.as_ref() else {
            return write(&current.index, changes);
        };
        let Some(schema) = infer::extension(current.index.schema(), &changes) else {
            return write(&current.index, changes);
        };
        let root = old.parent().ok_or_else(ApiError::internal)?.to_owned();
        self.rebuild(current, &root, schema, |index| write(index, changes))
    }

    /// Copy the active index into a new generation under `root` with a wider
    /// schema, run `then` on it and publish it with one CURRENT switch.
    /// Called with the per-index writes mutex held.
    fn rebuild<T>(
        &self,
        current: std::sync::RwLockReadGuard<'_, Generation>,
        root: &FsPath,
        schema: query::Schema,
        then: impl FnOnce(&Index) -> Result<T>,
    ) -> Result<T> {
        let staging = new_generation(root)?;
        let index = current.index.rebuild(staging.path(), schema)?;
        let result = then(&index)?;
        drop(current);
        let mut active = self.generation.write().map_err(|_| ApiError::internal())?;
        let path = publish(staging)?;
        let old = std::mem::replace(
            &mut *active,
            Generation {
                index,
                path: Some(path),
            },
        );
        let confirmed = self.current_sync.confirm(root);
        drop(active);
        drop(old.index);
        // Keep both generations if the new CURRENT could not be confirmed.
        confirmed?;
        if let Some(path) = old.path
            && fs::remove_dir_all(path).is_err()
        {
            eprintln!("unable to reclaim superseded generation");
        }
        Ok(result)
    }

    /// Add fields to the mapping. Existing fields keep their type. An index
    /// without a generation directory gets its first one under `root`; its
    /// original files stay in place.
    fn extend_mapping(&self, root: &FsPath, bytes: &[u8]) -> Result<()> {
        if self.stream || self.import_id.is_some() {
            return Err(invalid(
                "change the mapping of a data stream through its template and of an import index by reindexing",
            ));
        }
        #[cfg(unix)]
        if self.cluster.is_some() {
            return Err(cluster::unsupported());
        }
        #[cfg(unix)]
        if let Some(log) = &self.translog
            && log
                .lock()
                .map_err(|_| ApiError::internal())?
                .pending()
                .is_some()
        {
            return Err(unresolved());
        }
        let body = parse_json(bytes)?;
        let fields = query::object(&body, &["properties"])?;
        let added = match fields.get("properties") {
            None => query::Schema::new(),
            Some(Value::Object(map)) if map.is_empty() => query::Schema::new(),
            Some(properties) => query::mappings(&json!({"mappings":{"properties":properties}}))?,
        };
        let current = self.read()?;
        let mut schema = current.index.schema().clone();
        let mut grew = false;
        for (field, kind) in added {
            match schema.get(&field) {
                Some(existing) if *existing == kind => {}
                Some(_) => {
                    return Err(invalid(&format!(
                        "mapper [{field}] cannot be changed to another type"
                    )));
                }
                None => {
                    schema.insert(field, kind);
                    grew = true;
                }
            }
        }
        if !grew {
            return Ok(());
        }
        let root = match current.path.as_ref() {
            Some(path) => path.parent().ok_or_else(ApiError::internal)?.to_owned(),
            None => root.to_owned(),
        };
        self.rebuild(current, &root, schema, |_| Ok(()))
    }

    fn put(&self, id: &str, value: Value, version: u64) -> Result<()> {
        self.apply(vec![(id.into(), Some(value), version)], false)?;
        Ok(())
    }
}

fn new_generation(root: &FsPath) -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix("generation-")
        .tempdir_in(root)?)
}

fn sync_directory(path: &FsPath) -> std::io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    Ok(())
}

// The sole commit point is renaming a synced file in the same directory.
// Keep the published directory. Callers must still confirm the parent sync.
fn publish(staging: tempfile::TempDir) -> Result<PathBuf> {
    let path = staging.path();
    let root = path.parent().ok_or_else(ApiError::internal)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(ApiError::internal)?;
    let mut marker = tempfile::NamedTempFile::new_in(root)?;
    marker.write_all(name.as_bytes())?;
    marker.as_file().sync_all()?;
    sync_directory(path)?;
    sync_directory(root)?;
    marker.persist(root.join("CURRENT")).map_err(|e| e.error)?;
    Ok(staging.keep())
}

// On Unix, closing the file alone can leave a lock held by a duplicate
// inherited between fork and exec. Only the successful opener may unlock.
struct CatalogLock {
    file: File,
    owner: u32,
}

impl Drop for CatalogLock {
    fn drop(&mut self) {
        if self.owner == std::process::id() && self.file.unlock().is_err() {
            eprintln!("catalog unlock failed, falling back to closing the file");
        }
    }
}

struct Catalog {
    // Declared first so the member thread stops before any index closes.
    #[cfg(unix)]
    cluster: Option<cluster::Owner>,
    streams: streams::Registry,
    pits: pit::Registry,
    ingest: ingest::Pipelines,
    search_pipelines: search_pipeline::Pipelines,
    search_templates: search_template::Templates,
    templates: templates::Templates,
    aliases: aliases::Aliases,
    backups: backup::Backups,
    tasks: tasks::Registry,
    mirror: replication::Mirror,
    dir: PathBuf,
    translog: bool,
    creating: Mutex<()>,
    namespace: publication::Barrier,
    indices: RwLock<HashMap<String, Entry>>,
    closed: closed::Closed,
    slots: Arc<Semaphore>,
    waiting: pressure::Waiting,
    // Struct fields drop in declaration order. Release all indexes first.
    _lock: CatalogLock,
}

impl Catalog {
    /// Give a newly published index its log before any request can write.
    fn logged(&self, mut entry: Entry, root: &FsPath) -> Result<Entry> {
        #[cfg(unix)]
        if self.translog {
            entry.attach_translog(root)?;
        }
        #[cfg(not(unix))]
        let _ = (&mut entry, root);
        Ok(entry)
    }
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
    replicated_app(dir, None, None)
}

pub fn replicated_app(
    dir: &FsPath,
    publish: Option<PathBuf>,
    follow: Option<PathBuf>,
) -> std::result::Result<Router, Failure> {
    open_catalog(
        dir,
        publish.map(replication::Publisher::Legacy),
        follow.map(|dir| replication::Follower {
            dir,
            expected: None,
        }),
        None,
    )
}

/// Standalone Unix writer that logs each document batch before its commit
/// and resolves an interrupted batch before serving. See docs/translog.md.
pub fn translog_app(dir: &FsPath) -> std::result::Result<Router, Failure> {
    if cfg!(not(unix)) {
        return Err("the transaction log requires Unix".into());
    }
    Ok(router(load_catalog(dir, None, None, None, true, None)?))
}

/// Standalone writer that may keep repositories with snapshots in `places`,
/// with or without a transaction log. See docs/snapshots.md.
pub fn backup_app(
    dir: &FsPath,
    places: &BackupPlaces,
    translog: bool,
) -> std::result::Result<Router, Failure> {
    if translog && cfg!(not(unix)) {
        return Err("the transaction log requires Unix".into());
    }
    let catalog = load_catalog(dir, None, None, None, translog, None)?;
    catalog.backups.allow(dir, places)?;
    Ok(router(catalog))
}

/// One member of a fixed local group that applies a write only after a
/// majority logged it. Call inside a Tokio runtime. See docs/cluster.md.
#[cfg(unix)]
pub fn cluster_app(
    dir: &FsPath,
    file: &FsPath,
    bind: Option<std::net::SocketAddr>,
) -> std::result::Result<Router, Failure> {
    open_member(dir, cluster::Config::load(file)?, bind)
}

/// A member whose listener serves HTTPS, like those of the whole group.
#[cfg(unix)]
pub fn https_cluster_app(
    dir: &FsPath,
    file: &FsPath,
    bind: Option<std::net::SocketAddr>,
) -> std::result::Result<Router, Failure> {
    open_member(dir, cluster::Config::load(file)?.over_https(), bind)
}

/// A member that may keep snapshots of the group's indexes in `places`.
/// Only the leader takes one, and none is restored into a group.
#[cfg(unix)]
pub fn backup_cluster_app(
    dir: &FsPath,
    file: &FsPath,
    bind: Option<std::net::SocketAddr>,
    https: bool,
    places: &BackupPlaces,
) -> std::result::Result<Router, Failure> {
    let config = cluster::Config::load(file)?;
    let config = if https { config.over_https() } else { config };
    let catalog = load_catalog(dir, None, None, None, false, Some((config, bind)))?;
    catalog.backups.allow(dir, places)?;
    Ok(router(catalog))
}

#[cfg(unix)]
fn open_member(
    dir: &FsPath,
    config: cluster::Config,
    bind: Option<std::net::SocketAddr>,
) -> std::result::Result<Router, Failure> {
    let config = (config, bind);
    Ok(router(load_catalog(
        dir,
        None,
        None,
        None,
        false,
        Some(config),
    )?))
}

/// Start or resume publication into a feed bound to this local catalog.
pub fn bound_publisher_app(dir: &FsPath, feed: PathBuf) -> std::result::Result<Router, Failure> {
    open_catalog(dir, Some(replication::Publisher::Bound(feed)), None, None)
}

/// Publish snapshots carrying the local bound publisher identity.
pub fn identified_publisher_app(
    dir: &FsPath,
    feed: PathBuf,
) -> std::result::Result<Router, Failure> {
    open_catalog(
        dir,
        Some(replication::Publisher::Identified(feed)),
        None,
        None,
    )
}

/// Read only identified snapshots from a preselected trusted publisher.
pub fn identified_follower_app(
    dir: &FsPath,
    feed: PathBuf,
    expected: String,
) -> std::result::Result<Router, Failure> {
    replication::validate_publisher(&expected)?;
    open_catalog(
        dir,
        None,
        Some(replication::Follower {
            dir: feed,
            expected: Some(expected),
        }),
        None,
    )
}

/// Wait for exclusive ownership of an authenticated local service.
/// The CLI must reload credentials after this returns, before binding.
pub fn failover_app(
    dir: &FsPath,
    bind: std::net::SocketAddr,
    auth: &FsPath,
) -> std::result::Result<Router, Failure> {
    let identity = serde_json::to_vec(&(bind, auth.canonicalize()?))?;
    open_catalog(dir, None, None, Some(identity))
}

fn open_catalog(
    dir: &FsPath,
    publish: Option<replication::Publisher>,
    follow: Option<replication::Follower>,
    identity: Option<Vec<u8>>,
) -> std::result::Result<Router, Failure> {
    Ok(router(load_catalog(
        dir, publish, follow, identity, false, None,
    )?))
}

fn load_catalog(
    dir: &FsPath,
    publish: Option<replication::Publisher>,
    follow: Option<replication::Follower>,
    identity: Option<Vec<u8>>,
    translog: bool,
    #[cfg(unix)] cluster: Option<(cluster::Config, Option<std::net::SocketAddr>)>,
    #[cfg(not(unix))] cluster: Option<()>,
) -> std::result::Result<Arc<Catalog>, Failure> {
    fs::create_dir_all(dir)?;
    let config = dir.join(".failover.json");
    let lock = File::options()
        .create(true)
        .append(true)
        .open(dir.join(".rustsearch.lock"))?;
    match lock.try_lock() {
        Ok(()) => (),
        Err(std::fs::TryLockError::WouldBlock) if identity.is_some() => {
            if fs::read(&config).ok().as_ref() != identity.as_ref() {
                return Err("active service has no matching failover configuration".into());
            }
            println!("RustSearch waiting for local failover");
            lock.lock()?;
        }
        Err(e) => return Err(e.into()),
    }
    let lock = CatalogLock {
        file: lock,
        owner: std::process::id(),
    };
    // A follower rebuilds transient readers. Its otherwise empty catalog
    // must not publish an empty snapshot after a misconfigured restart.
    let mark_follower = replication::check_role(dir, follow.as_ref())?;
    let standalone = identity.is_none() && publish.is_none() && follow.is_none();
    // Reject incompatible modes before creating a failover identity or opening a feed.
    let mut stream_paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("index-.ds-")
        {
            if !standalone || !entry.file_type()?.is_dir() || stream_paths.len() >= 32 {
                return Err("invalid or incompatible data stream directory".into());
            }
            stream_paths.push(entry.path());
        }
    }
    match (identity, config.try_exists()?) {
        (Some(id), false) => {
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            tmp.write_all(&id)?;
            tmp.as_file().sync_all()?;
            tmp.persist_noclobber(&config)?;
        }
        (Some(id), true) if fs::read(config)? == id => (),
        (None, false) => (),
        _ => return Err("directory requires matching --failover, address and auth file".into()),
    }
    // An earlier process may have stopped after a rename but before sync.
    publication::sync(dir)?;
    #[cfg(not(unix))]
    let _ = cluster;
    #[cfg(unix)]
    let member = match cluster {
        Some((config, bind)) => {
            let mut empty = true;
            for entry in fs::read_dir(dir)? {
                empty &= !entry?.file_name().to_string_lossy().starts_with("index-");
            }
            if !standalone || translog || !stream_paths.is_empty() {
                return Err("--cluster excludes every other mode and data streams".into());
            }
            Some(cluster::prepare(dir, config, empty, bind)?)
        }
        None if dir.join(".consensus").symlink_metadata().is_ok() => {
            return Err("directory belongs to a cluster member, start with --cluster".into());
        }
        None => None,
    };
    let mut indices = HashMap::new();
    let mut closed = std::collections::BTreeSet::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str().and_then(|f| f.strip_prefix("index-")) else {
            continue;
        };
        if name.starts_with(".ds-") {
            continue;
        }
        if !valid_name(name) || !entry.file_type()?.is_dir() {
            return Err("invalid index directory".into());
        }
        if closed::marked(&entry.path()).map_err(|_| "invalid mark of a closed index")? {
            #[cfg(unix)]
            let standalone = standalone && member.is_none();
            if !standalone || closed.len() >= closed::MAX {
                return Err("closed indexes need a standalone server, at most 256 of them".into());
            }
            closed.insert(name.to_owned());
            continue;
        }
        #[allow(unused_mut)]
        let mut opened = Entry::open(&entry.path()).map_err(|_| "failed to open index")?;
        #[cfg(unix)]
        if translog {
            let replayed = opened
                .attach_translog(&entry.path())
                .map_err(|_| "transaction log does not match its index or could not be resolved")?;
            if replayed {
                eprintln!("RustSearch applied one unconfirmed transaction log batch");
            }
        } else if entry.path().join(translog::DIR).symlink_metadata().is_ok() {
            return Err("index has a transaction log, start with --translog".into());
        }
        if opened
            .read()
            .map_err(|_| "unavailable generation")?
            .path
            .is_some()
        {
            publication::sync(&entry.path())?;
        }
        #[cfg(unix)]
        if let Some((handle, _)) = &member {
            opened.cluster = Some(cluster::Binding::new(handle, name));
        }
        indices.insert(name.to_owned(), opened);
    }
    if indices.len() + stream_paths.len() > 32 {
        return Err("too many indexes and streams".into());
    }
    let streams = streams::Registry::load(standalone, stream_paths, 32 - indices.len())?;
    let templates = templates::Templates::load(dir)?;
    let aliases = aliases::Aliases::load(dir, &indices)?;
    for stream in streams.all().map_err(|_| "invalid data streams")? {
        let name = &stream.name;
        if indices.contains_key(name)
            || closed.contains(name)
            || aliases
                .resolve(name)
                .map_err(|_| "invalid alias")?
                .is_some()
            || templates.resolve_stream(name).is_err()
        {
            return Err("invalid stream binding or matching template".into());
        }
    }
    let mut mirror = replication::Mirror::open(dir, publish, follow, !indices.is_empty())?;
    #[cfg(unix)]
    if member.is_some() {
        mirror.restrict();
    }
    let catalog = Arc::new(Catalog {
        #[cfg(unix)]
        cluster: member
            .as_ref()
            .map(|(handle, _)| cluster::Owner(handle.clone())),
        pits: Default::default(),
        ingest: ingest::Pipelines::load(dir)?,
        search_pipelines: search_pipeline::Pipelines::load(dir)?,
        search_templates: search_template::Templates::load(dir)?,
        streams,
        templates,
        aliases,
        backups: backup::Backups::load(dir)?,
        tasks: Default::default(),
        mirror,
        dir: dir.to_owned(),
        translog,
        creating: Mutex::new(()),
        namespace: Default::default(),
        indices: RwLock::new(indices),
        closed: closed::Closed::new(closed),
        slots: Arc::new(Semaphore::new(pressure::WORKERS)),
        waiting: pressure::Waiting::new(pressure::QUEUE),
        _lock: lock,
    });
    replication::start(&catalog)?;
    #[cfg(unix)]
    if let Some((handle, pending)) = member {
        cluster::start(&catalog, &handle, pending)?;
    }
    if let Some(marker) = mark_follower {
        replication::mark_follower(dir, &marker)?;
    }
    Ok(catalog)
}

fn router(catalog: Arc<Catalog>) -> Router {
    let router = Router::new()
        .route("/_bulk", post(global_bulk::handle).put(global_bulk::handle))
        .route("/_mget", get(mget::handle).post(mget::handle))
        .route(
            "/_msearch",
            get(msearch::global)
                .post(msearch::global)
                .layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .merge(pit::routes())
        .merge(backup::routes())
        .merge(tasks::routes())
        .merge(templates::routes())
        .merge(streams::routes())
        .route(
            "/{index}/_rollover",
            post(aliases::rollover::handle).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/{index}/_rollover/{fresh}",
            post(aliases::rollover::handle).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/_aliases",
            post(aliases::change)
                .get(aliases::lookup)
                .layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/_alias",
            get(aliases::lookup)
                .put(aliases::change)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_aliases",
            put(aliases::change).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_aliases/{name}",
            put(aliases::change)
                .post(aliases::change)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_alias",
            get(aliases::lookup)
                .put(aliases::change)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_alias/{name}",
            get(aliases::lookup)
                .put(aliases::change)
                .post(aliases::change)
                .delete(aliases::change)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_aliases/{name}",
            put(aliases::change)
                .post(aliases::change)
                .delete(aliases::change)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_alias/{name}",
            get(aliases::lookup)
                .put(aliases::change)
                .post(aliases::change)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_rustsearch/admission",
            get(pressure::report).layer(DefaultBodyLimit::max(1024)),
        )
        .route("/_rustsearch/replication", get(replication::status))
        .route(
            "/_rustsearch/cluster/members",
            post(replication::members).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/",
            get(|| async {
                Json(json!({"name":"RustSearch","version":{"number":env!("CARGO_PKG_VERSION")}}))
            }),
        )
        .route(
            "/_reindex",
            post(reindex::handle).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/healthz", get(|| async { Json(json!({"ok":true})) }))
        .route("/{index}", put(handle).get(handle).delete(handle))
        .route(
            "/_analyze",
            get(analyze::global)
                .post(analyze::global)
                .layer(DefaultBodyLimit::max(65536)),
        )
        .route(
            "/{index}/_analyze",
            get(analyze::handle)
                .post(analyze::handle)
                .layer(DefaultBodyLimit::max(65536)),
        )
        .route(
            "/_segments",
            get(segments::handle).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_segments",
            get(segments::handle).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_forcemerge",
            post(flush::handle).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_forcemerge",
            post(flush::handle).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_flush",
            get(flush::handle)
                .post(flush::handle)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_flush",
            get(flush::handle)
                .post(flush::handle)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_refresh",
            get(refresh::global)
                .post(refresh::global)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route("/{index}/_refresh", get(handle).post(handle))
        .route(
            "/_mapping",
            get(multi_read::global).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_mappings",
            get(multi_read::global).layer(DefaultBodyLimit::max(1024)),
        )
        .route("/{index}/_mapping", get(handle).put(handle).post(handle))
        .route("/_mapping/field/{fields}", get(field_mapping::handle))
        .route(
            "/{index}/_mapping/field/{fields}",
            get(field_mapping::handle),
        )
        .route(
            "/_field_caps",
            get(field_caps::handle)
                .post(field_caps::handle)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_field_caps",
            get(field_caps::handle)
                .post(field_caps::handle)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route("/{index}/_mappings", get(handle).put(handle).post(handle))
        .route(
            "/{index}/_settings",
            get(handle).merge(put(block::settings).layer(DefaultBodyLimit::max(1024))),
        )
        .route(
            "/{index}/_clone/{target}",
            post(reindex::clone)
                .put(reindex::clone)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_close",
            post(closed::close).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_open",
            post(closed::open).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_block/{block}",
            put(block::add).layer(DefaultBodyLimit::max(1024)),
        )
        .route("/_resolve/index/{name}", get(resolve::handle))
        .route(
            "/_settings",
            get(settings::handle).merge(put(block::everywhere).layer(DefaultBodyLimit::max(1024))),
        )
        .route("/_settings/{name}", get(settings::handle))
        .route("/{index}/_settings/{name}", get(settings::handle))
        .route("/{index}/_setting/{name}", get(settings::handle))
        .route("/_cat/templates", get(templates::cat))
        .route("/_cat/templates/{name}", get(templates::cat))
        .route("/_cat/aliases", get(aliases::cat_aliases))
        .route("/_cat/aliases/{name}", get(aliases::cat_aliases))
        .route("/_cat/count", get(stats::cat_count))
        .route("/_cat/count/{index}", get(stats::cat_count))
        .route(
            "/{index}/_rank_eval",
            get(rank_eval::handle)
                .post(rank_eval::handle)
                .layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route("/_cat/health", get(layout::health))
        .route("/_cat/nodes", get(layout::server))
        .route("/_cat/cluster_manager", get(layout::server))
        .route("/_cat/master", get(layout::server))
        .route("/_cat/plugins", get(layout::server))
        .route("/_cat/pending_tasks", get(layout::server))
        .route("/_cat/nodeattrs", get(layout::server))
        .route("/_cat/fielddata", get(layout::server))
        .route("/_cat/fielddata/{fields}", get(layout::server))
        .route("/_remote/info", get(layout::server))
        .route("/_cat/allocation", get(inventory::handle))
        .route("/_cat/allocation/{node_id}", get(inventory::handle))
        .route("/_cat/segment_replication", get(inventory::handle))
        .route("/_cat/segment_replication/{index}", get(inventory::handle))
        .route("/_cluster/pending_tasks", get(layout::server))
        .route("/_cluster/settings", get(layout::server))
        .route("/_cat/shards", get(layout::handle))
        .route("/_cat/shards/{index}", get(layout::handle))
        .route("/_cat/segments", get(layout::handle))
        .route("/_cat/segments/{index}", get(layout::handle))
        .route("/_stats", get(inventory::handle))
        .route("/_nodes/stats", get(inventory::handle))
        .route("/_nodes/stats/{metric}", get(inventory::handle))
        .route(
            "/_nodes/stats/{metric}/{index_metric}",
            get(inventory::handle),
        )
        .route("/_nodes/{node_id}/stats", get(inventory::handle))
        .route("/_nodes/{node_id}/stats/{metric}", get(inventory::handle))
        .route(
            "/_nodes/{node_id}/stats/{metric}/{index_metric}",
            get(inventory::handle),
        )
        .route("/_recovery", get(inventory::handle))
        .route("/{index}/_recovery", get(inventory::handle))
        .route("/_cat/recovery", get(inventory::handle))
        .route("/_cat/recovery/{index}", get(inventory::handle))
        .route("/_shard_stores", get(inventory::handle))
        .route("/{index}/_shard_stores", get(inventory::handle))
        .route("/_cluster/stats", get(inventory::handle))
        .route("/_cluster/stats/nodes/{node_id}", get(inventory::handle))
        .route(
            "/_cluster/stats/{metric}/nodes/{node_id}",
            get(inventory::handle),
        )
        .route(
            "/_cluster/stats/{metric}/{index_metric}/nodes/{node_id}",
            get(inventory::handle),
        )
        .route("/{index}/_stats", get(inventory::handle))
        .route(
            "/_search_shards",
            get(inventory::handle)
                .post(inventory::handle)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_search_shards",
            get(inventory::handle)
                .post(inventory::handle)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_cache/clear",
            post(inventory::handle).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/{index}/_cache/clear",
            post(inventory::handle).layer(DefaultBodyLimit::max(1024)),
        )
        .route("/_stats/docs", get(stats::global))
        .route("/{index}/_stats/docs", get(handle))
        .route("/{index}/_source/{id}", get(handle))
        .route("/{index}/_explain/{id}", get(handle).post(handle))
        .route(
            "/{index}/_termvectors/{id}",
            get(term_vectors::stored)
                .post(term_vectors::stored)
                .layer(DefaultBodyLimit::max(65536)),
        )
        .route(
            "/{index}/_mtermvectors",
            get(term_vectors::many)
                .post(term_vectors::many)
                .layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route(
            "/_mtermvectors",
            get(term_vectors::everywhere)
                .post(term_vectors::everywhere)
                .layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route(
            "/{index}/_termvectors",
            get(term_vectors::supplied)
                .post(term_vectors::supplied)
                .layer(DefaultBodyLimit::max(65536)),
        )
        .route(
            "/{index}/_msearch",
            get(msearch::handle)
                .post(msearch::handle)
                .layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route("/{index}/_mget", post(handle).get(handle))
        .route("/{index}/_doc", post(handle))
        .route("/{index}/_create/{id}", post(handle).put(handle))
        .route(
            "/{index}/_doc/{id}",
            put(handle).post(handle).get(handle).delete(handle),
        )
        .route("/{index}/_update/{id}", post(handle))
        .route("/{index}/_bulk", post(handle).put(handle))
        .route("/{index}/_delete_by_query", post(handle))
        .route("/{index}/_update_by_query", post(handle))
        .route("/{index}/_search", post(handle).get(handle))
        .route(
            "/_count",
            get(multi_read::global)
                .post(multi_read::global)
                .layer(DefaultBodyLimit::max(65536)),
        )
        .route("/{index}/_count", post(handle).get(handle))
        .route(
            "/_validate/query",
            get(multi_read::global)
                .post(multi_read::global)
                .layer(DefaultBodyLimit::max(65536)),
        )
        .route(
            "/{index}/_validate/query",
            get(handle).post(handle).layer(DefaultBodyLimit::max(65536)),
        )
        .merge(dashboard::routes())
        .merge(ingest::routes())
        .merge(search_pipeline::routes())
        .merge(search_template::routes())
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
        .with_state(catalog.clone());
    compression::wrap(encode::wrap(tasks::wrap(router, catalog)))
}

// The HTTP future owns the receiver. A disconnect drops it, while the
// blocking worker keeps its permit until it has actually stopped.
async fn worker(
    slot: tokio::sync::OwnedSemaphorePermit,
    execute: impl FnOnce(&dyn Fn() -> bool) -> Result<Response> + Send + 'static,
) -> Result<Response> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let result = execute(&|| sender.is_closed());
        let _ = sender.send(result);
    });
    receiver.await.map_err(|_| ApiError::internal())?
}

type RequestGrants = (
    Option<axum::Extension<ScopedGrant>>,
    Option<axum::Extension<PitOwner>>,
    Option<axum::Extension<SourceGrant>>,
    Option<axum::Extension<DocumentCondition>>,
    Option<axum::Extension<EditableFields>>,
);

async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    (method, uri): (Method, axum::http::Uri),
    Query(options): Query<Vec<(String, String)>>,
    (scoped, owner, source_grant, condition, editable): RequestGrants,
    headers: axum::http::HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if headers.contains_key("origin") {
        return Err(invalid("browser requests are disabled"));
    }
    let route = uri.path().split('/').nth(2);
    // With an ID, POST stores the document exactly like PUT.
    let method = if route == Some("_doc") && method == Method::POST && path.contains_key("id") {
        Method::PUT
    } else {
        method
    };
    let search = route == Some("_search");
    let scroll = search && options.iter().any(|(key, _)| key == "scroll");
    let deadline = deadline::Deadline::parse(&headers, search && !scroll)?;
    if scroll {
        if scoped.is_some() {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "security_exception",
                "admin required".into(),
            ));
        }
        let name = path.get("index").ok_or_else(|| invalid("missing index"))?;
        let [(_, ttl)] = options.as_slice() else {
            return Err(invalid("expected only scroll"));
        };
        if method == Method::HEAD || !valid_name(name) {
            return Err(invalid("scroll requires GET or POST on a physical index"));
        }
        return pit::scroll::open(catalog, name.clone(), owner.map(|x| x.0), ttl, bytes).await;
    }
    let writing = matches!(
        route,
        Some("_doc" | "_bulk" | "_update" | "_create" | "_delete_by_query" | "_update_by_query")
    ) && !matches!(method, Method::GET | Method::HEAD);
    let task = tasks::current();
    let slot = if writing {
        pressure::indexing(&catalog)?
    } else {
        let queueable = bytes.len() <= 65536
            && matches!(route, Some("_search" | "_count" | "_explain" | "_validate"));
        deadline
            .run(admission(&catalog.slots, &catalog.waiting, queueable))
            .await?
    };
    let charge = writing
        .then(|| catalog.waiting.charge(bytes.len()))
        .transpose()?;
    let task = worker(slot, move |cancelled| {
        let _charge = charge;
        if let Some(axum::Extension(grant)) = source_grant {
            if method != Method::GET
                || !grant.matches(uri.path())
                || uri.query().is_some()
                || !bytes.is_empty()
            {
                return Ok(StatusCode::FORBIDDEN.into_response());
            }
            return grant.project(&catalog);
        }
        let name = path.get("index").ok_or_else(|| invalid("missing index"))?;
        let action = match uri.path().split('/').nth(2) {
            Some("_mappings") => "_mapping",
            other => other.unwrap_or(""),
        };
        let multi = matches!(action, "_count" | "_search") && name.contains(',');
        if !multi && !valid_name(name) {
            return Err(invalid("invalid index name"));
        }
        if action == "_refresh" && (!bytes.is_empty() || method == Method::HEAD) {
            return Err(invalid("refresh expects GET or POST without a body"));
        }
        let modifying = !matches!(method, Method::GET | Method::HEAD)
            && !matches!(
                action,
                "_search" | "_count" | "_mget" | "_refresh" | "_explain" | "_validate"
            );
        // A group orders index creation and deletion against every write.
        let structural = action.is_empty() && matches!(method, Method::PUT | Method::DELETE);
        #[cfg(unix)]
        let cluster = catalog.cluster.as_ref().map(|owner| owner.0.clone());
        #[cfg(unix)]
        let (_shared_order, _exclusive_order) = match &cluster {
            Some(_) if modifying && !(writing || structural) => {
                return Err(cluster::unsupported());
            }
            Some(_) if headers.contains_key("x-rustsearch-import-id") => {
                return Err(cluster::unsupported());
            }
            Some(group) if structural => (
                None,
                Some(group.order.write().map_err(|_| ApiError::internal())?),
            ),
            Some(group) if writing => (
                Some(group.order.read().map_err(|_| ApiError::internal())?),
                None,
            ),
            _ => (None, None),
        };
        #[cfg(not(unix))]
        let _ = structural;
        // The match above already limited a member to replicated writes.
        #[cfg(unix)]
        let _mark = if cluster.is_some() {
            None
        } else {
            catalog.mirror.write_guard(modifying)?
        };
        #[cfg(not(unix))]
        let _mark = catalog.mirror.write_guard(modifying)?;
        // Ingest may take time. A deleted and recreated stream is a different target.
        let observed_stream = if writing {
            catalog.streams.identity(name)?
        } else {
            None
        };
        let mut bulk_pipeline = None;
        let (options, bytes) =
            if let Some(position) = options.iter().position(|(key, _)| key == "pipeline") {
                if !matches!(action, "_doc" | "_create" | "_bulk")
                    || !matches!(method, Method::PUT | Method::POST)
                    || headers.contains_key("x-rustsearch-import-id")
                {
                    return Err(invalid(
                        "pipeline requires an unmarked document or bulk write",
                    ));
                }
                let mut options = options;
                let (_, id) = options.remove(position);
                if action == "_bulk" {
                    bulk_pipeline = Some(catalog.ingest.resolve(&id)?);
                    (options, bytes)
                } else {
                    (options, catalog.ingest.transform(&id, &bytes)?)
                }
            } else {
                (options, bytes)
            };
        let mut options = options;
        // op_type=create turns an index request into a create.
        let mut forced_create = false;
        if action == "_doc"
            && matches!(method, Method::PUT | Method::POST)
            && let Some(at) = options.iter().position(|(key, _)| key == "op_type")
        {
            forced_create = match options.remove(at).1.as_str() {
                "create" => true,
                "index" => false,
                _ => return Err(invalid("op_type must be index or create")),
            };
        }
        let sweep = if matches!(action, "_delete_by_query" | "_update_by_query") {
            Some(Sweep::take(&mut options)?)
        } else {
            None
        };
        let explain = action == "_validate" && validate::explain(&mut options)?;
        let require_alias = aliases::require_alias(
            &mut options,
            writing && matches!(method, Method::PUT | Method::POST),
        )?;
        let pipeline = catalog.search_pipelines.select(action, &mut options)?;
        let mut page = if action == "_search" {
            page::Page::take(&mut options)?
        } else {
            page::Page::default()
        };
        let typed_keys =
            if action == "_search" && options.len() == 1 && options[0].0 == "typed_keys" {
                Some(
                    options[0]
                        .1
                        .parse::<bool>()
                        .map_err(|_| invalid("expected boolean typed_keys"))?,
                )
            } else {
                None
            };
        let guard = precondition(
            if typed_keys.is_some() { &[] } else { &options },
            writing,
            matches!(action, "_doc" | "_update")
                && !(action == "_doc" && method == Method::POST)
                && !forced_create,
            action == "_doc" && matches!(method, Method::PUT | Method::DELETE) && !forced_create,
        )?;
        let start = Instant::now();
        let missing = || {
            ApiError(
                StatusCode::NOT_FOUND,
                "index_not_found_exception",
                "unknown index".into(),
            )
        };
        let mut import_headers = headers.get_all("x-rustsearch-import-id").iter();
        let import_id = import_headers
            .next()
            .map(|value| {
                if !matches!(action, "_create" | "_bulk") || import_headers.next().is_some() {
                    return Err(invalid("expected one import marker for create or bulk"));
                }
                value
                    .to_str()
                    .ok()
                    .filter(|id| valid_import_id(id))
                    .ok_or_else(|| invalid("invalid import marker"))
            })
            .transpose()?;
        if multi {
            if typed_keys.is_some() || pipeline.is_some() || page.any() {
                return Err(invalid("multi-index search does not support URL options"));
            }
            return Ok(Json(multi_count::run(
                &catalog,
                name,
                &bytes,
                scoped.is_some(),
                (action == "_search").then_some(start),
                cancelled,
            )?)
            .into_response());
        }
        #[cfg(unix)]
        if let Some(group) = &cluster
            && action.is_empty()
            && method == Method::DELETE
        {
            // The member thread removes the index on every member.
            let term = catalog
                .indices
                .read()
                .map_err(|_| ApiError::internal())?
                .get(name)
                .ok_or_else(missing)?
                .read()?
                .index
                .clock()
                .primary_term;
            group.delete(name, term)?;
            return Ok(Json(json!({"acknowledged":true})).into_response());
        }
        if action.is_empty() && method == Method::DELETE {
            let _creator = catalog.creating.lock().map_err(|_| ApiError::internal())?;
            let mut indices = catalog.indices.write().map_err(|_| ApiError::internal())?;
            catalog.namespace.retry(&catalog.dir)?;
            if catalog.is_stream(name)? {
                return Err(invalid("use the data stream administration endpoint"));
            }
            catalog.aliases.check_delete(name)?;
            // A closed index has nothing open, only its directory goes.
            if !catalog.closed.contains(name)? {
                indices.get(name).ok_or_else(missing)?.confirm_current()?;
            }
            let trash = tempfile::Builder::new()
                .prefix(".deleted-")
                .tempdir_in(&catalog.dir)?;
            // Unix can replace an empty directory in the same parent.
            // Keep the entire old index offline on an uncertain rename.
            #[cfg(unix)]
            let retired = trash.path();
            #[cfg(not(unix))]
            let retired = trash.path().join("old");
            fs::rename(catalog.dir.join(format!("index-{name}")), retired)?;
            catalog.pits.invalidate(name);
            indices.remove(name);
            catalog.closed.change(name, false)?;
            if let Err(error) = catalog.namespace.confirm(&catalog.dir) {
                let _retained = trash.keep();
                return Err(error);
            }
            drop(indices);
            drop(_creator);
            // The namespace change already committed. Files in a failed cleanup
            // remain outside the index namespace and can be removed offline.
            if trash.close().is_err() {
                eprintln!("unable to reclaim a deleted index directory");
            }
            return Ok(Json(json!({"acknowledged":true})).into_response());
        }
        let auto_id = action == "_doc" && method == Method::POST;
        let generated = auto_id.then(generate_id).transpose()?;
        let document_id = || {
            generated
                .as_ref()
                .or_else(|| path.get("id"))
                .map(String::as_str)
                .ok_or_else(|| invalid("missing id"))
        };
        let create_only = action == "_create" || auto_id || forced_create;
        let explicit = action.is_empty() && method == Method::PUT;
        let mut indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
        if catalog.closed.contains(name)? {
            return if action.is_empty() && method == Method::HEAD {
                // It exists, and its name is taken.
                Ok(StatusCode::OK.into_response())
            } else if explicit {
                Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "resource_already_exists_exception",
                    "index already exists".into(),
                ))
            } else {
                Err(closed::refused())
            };
        }
        // Check before resolving aliases or streams and keep this guard
        // through execution. No separate preflight can pin the physical name.
        if headers.contains_key("x-rustsearch-physical-read") && !indices.contains_key(name) {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "security_exception",
                "physical index required".into(),
            ));
        }
        let logical = name;
        let stream = catalog.streams.get(name)?;
        if sweep.is_some() && !indices.contains_key(name) {
            // A logical name can read more indexes than it writes to.
            return Err(
                if stream.is_some() || catalog.aliases.resolve(name)?.is_some() {
                    invalid("delete by query requires a physical index")
                } else {
                    missing()
                },
            );
        }
        if writing && stream.as_ref().map(|s| s.uuid()) != observed_stream.as_deref() {
            return Err(conflict());
        }
        if stream.is_some()
            && (import_id.is_some()
                || require_alias
                || !matches!(guard, Guard::None)
                || !(create_only
                    || matches!(
                        action,
                        "_bulk"
                            | "_search"
                            | "_count"
                            | "_mapping"
                            | "_settings"
                            | "_stats"
                            | "_validate"
                    )))
        {
            return Err(invalid(
                "data streams require create-only writes or supported reads",
            ));
        }
        let mut pinned = None;
        let resolved = if stream.is_some() || indices.contains_key(name) {
            None
        } else if writing {
            pinned = catalog
                .aliases
                .pin_write(name, scoped.is_some(), import_id.is_some())?;
            if let Some((target, _)) = &pinned {
                let entry = indices.get(target).ok_or_else(ApiError::internal)?;
                if entry.import_id.is_some() {
                    return Err(invalid("use the physical import target"));
                }
            }
            None
        } else if let Some(mut targets) = catalog.aliases.members(name, &indices)? {
            if targets.len() > 1 {
                if modifying || pipeline.is_some() || typed_keys.is_some() {
                    return Err(invalid("unsupported multi-target alias request"));
                }
                if action == "_search" {
                    let body = if bytes.is_empty() {
                        json!({})
                    } else {
                        parse_json(&bytes)?
                    };
                    let (query, keys) = multi_search::parse(body)?;
                    let entries = targets
                        .into_iter()
                        .map(|(name, entry)| (name.as_str(), entry))
                        .collect();
                    return Ok(Json(multi_search::page(
                        entries, query, keys, start, false, cancelled,
                    )?)
                    .into_response());
                }
                if action == "_validate" {
                    return validate::query(targets.into_iter(), &bytes, explain, cancelled);
                }
                return read_set(action, targets.into_iter(), &bytes, cancelled);
            }
            Some(targets.pop().ok_or_else(ApiError::internal)?.0.clone())
        } else {
            None
        };
        if require_alias && pinned.is_none() {
            return Err(missing());
        }
        if resolved.is_some() && (modifying || action == "_refresh") {
            return Err(invalid("unsupported alias operation"));
        }
        let name = stream
            .as_ref()
            .map(|s| &s.active.name)
            .or_else(|| pinned.as_ref().map(|(target, _)| target))
            .or(resolved.as_ref())
            .unwrap_or(name);
        // This read guard prevents index replacement between verification and
        // commit. A guarded import must never implicitly recreate a missing index.
        if let Some(expected) = import_id
            && indices.get(name).and_then(|e| e.import_id.as_deref()) != Some(expected)
        {
            return Err(ApiError(
                StatusCode::CONFLICT,
                CONFLICT,
                "import target changed".into(),
            ));
        }
        if matches!(guard, Guard::Revision(_)) && !indices.contains_key(name) {
            return Err(conflict());
        }
        if stream.is_none() && bulk_pipeline.is_some() && !indices.contains_key(name) {
            return Err(invalid("bulk pipelines require an existing index"));
        }
        if explicit
            || (stream.is_none()
                && !indices.contains_key(name)
                && (create_only
                    || (action == "_doc" && method == Method::PUT)
                    || action == "_bulk"))
        {
            drop(indices);
            // Serialize creators only. Existing indexes remain searchable while
            // another index is inferred, populated and committed in staging.
            let _creator = catalog.creating.lock().map_err(|_| ApiError::internal())?;
            indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
            if !indices.contains_key(name) {
                if catalog.closed.contains(name)? {
                    return Err(closed::refused());
                }
                if catalog.aliases.resolve(name)?.is_some() {
                    return Err(invalid("aliases are read only"));
                }
                if catalog.is_stream(name)? {
                    return Err(invalid("name reserved by a data stream"));
                }
                if catalog.capacity(indices.len())? >= 32 {
                    return Err(invalid("this server supports up to 32 open indexes"));
                }
                drop(indices);
                #[cfg(unix)]
                if let Some(group) = &cluster {
                    if !explicit {
                        // A member that is behind may not hold the index yet.
                        group.leading()?;
                        return Err(invalid(
                            "create the index with explicit mappings before writing in cluster mode",
                        ));
                    }
                    let Initial::Empty(schema, None) = initial_mapping(&bytes, None)? else {
                        return Err(cluster::unsupported());
                    };
                    // The member thread takes the creation lock to apply it.
                    drop(_creator);
                    group.create(name, schema)?;
                    return Ok(Json(
                        json!({"acknowledged":true,"shards_acknowledged":true,"index":name}),
                    )
                    .into_response());
                }
                let mut template = catalog.templates.resolve(name)?;
                let initial = match action {
                    "_doc" | "_create" => {
                        Initial::Doc(document_id()?, parse_json(&bytes)?, guard.next(None, None)?)
                    }
                    "_bulk" => {
                        let changes = parse_bulk(name, &bytes)?;
                        // Deletes and updates never create an index.
                        if changes.iter().all(|item| item.value.is_none())
                            || changes.iter().any(|item| item.patch.is_some())
                        {
                            return Err(missing());
                        }
                        Initial::Batch(changes)
                    }
                    _ => initial_mapping(&bytes, template.take())?,
                };
                return create(&catalog, name, initial, start, template);
            }
            if explicit {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "resource_already_exists_exception",
                    "index already exists".into(),
                ));
            }
        }
        let entry = if let Some(stream) = &stream {
            &stream.active.entry
        } else {
            indices.get(name).ok_or_else(missing)?
        };
        // Before every other action, so that none can answer without it.
        if let Some(axum::Extension(condition)) = condition {
            if !matches!(method, Method::GET | Method::POST) {
                return Ok(StatusCode::FORBIDDEN.into_response());
            }
            let active = entry.read()?;
            return condition.read(&active.index, name, action, &path, &bytes, cancelled);
        }
        if action == "_refresh" {
            refresh::reload(entry, cancelled)?;
            return Ok(Json(json!({"_shards":shards()})).into_response());
        }
        let _guard = if writing {
            catalog.namespace.retry(&catalog.dir)?;
            // A bulk request reports a block for every action.
            Some(if action == "_bulk" {
                entry.exclusive()?
            } else {
                entry.writer(name)?
            })
        } else {
            None
        };
        // An edit grant changes one existing document and nothing else.
        if editable.is_some() && action != "_update" {
            return Ok(StatusCode::FORBIDDEN.into_response());
        }
        if matches!(action, "_doc" | "_update" | "_create") {
            let mut response = document(
                entry,
                name,
                document_id()?,
                (method, &bytes),
                create_only,
                guard,
                editable.as_deref(),
            )?;
            if editable.is_some_and(|grant| grant.condition.is_some()) {
                response.extensions_mut().insert(Conditioned);
            }
            return Ok(response);
        }
        if let Some(sweep) = sweep {
            if action == "_update_by_query" {
                let stop = task.as_deref();
                return Ok(Json(update_by_query(
                    entry,
                    name,
                    &bytes,
                    sweep,
                    start,
                    (cancelled, stop),
                )?)
                .into_response());
            }
            return Ok(Json(delete_by_query(
                entry, name, &bytes, sweep, start, cancelled,
            )?)
            .into_response());
        }
        if action == "_bulk" {
            let batch = parse_bulk(logical, &bytes)?;
            // A resumable import replays whole documents only.
            if entry.import_id.is_some() && batch.iter().any(|item| item.patch.is_some()) {
                return Err(invalid("an import index accepts no update actions"));
            }
            return Ok(Json(bulk(
                entry,
                name,
                batch,
                start,
                false,
                bulk_pipeline.as_deref(),
            )?)
            .into_response());
        }
        if matches!(action, "_mapping" | "_mappings")
            && matches!(method, Method::PUT | Method::POST)
        {
            if stream.is_some() {
                return Err(invalid(
                    "change the mapping of a data stream through its template",
                ));
            }
            catalog.namespace.retry(&catalog.dir)?;
            let _writes = entry.exclusive()?;
            entry.extend_mapping(&catalog.dir.join(format!("index-{name}")), &bytes)?;
            return Ok(Json(json!({"acknowledged":true})).into_response());
        }
        let targets = || {
            stream
                .iter()
                .flat_map(|s| s.targets())
                .chain(stream.is_none().then_some((name, entry)))
        };
        if action == "_validate" {
            return validate::query(targets(), &bytes, explain, cancelled);
        }
        if matches!(action, "" | "_mapping" | "_settings" | "_stats" | "_count") {
            return read_set(action, targets(), &bytes, cancelled);
        }
        let active = entry.read()?;
        let index = &active.index;
        let result = match action {
            "_explain" => return explain::document(index, name, &path["id"], &bytes),
            "_source" => index.get(&path["id"])?.ok_or_else(|| {
                ApiError(
                    StatusCode::NOT_FOUND,
                    "document_missing_exception",
                    "missing document".into(),
                )
            })?,
            "_mget" => return mget::multi_get(index, name, &bytes),
            "_search" => {
                let mut body = if bytes.is_empty() {
                    json!({})
                } else {
                    parse_json(&bytes)?
                };
                if body.get("suggest").is_some() {
                    if bytes.len() > 4096
                        || typed_keys.is_some()
                        || page.any()
                        || pipeline.is_some()
                        || stream.is_some()
                        || resolved.is_some()
                    {
                        return Err(invalid(
                            "suggest requires a physical index, no options and at most 4 KiB",
                        ));
                    }
                    return Ok(Json(suggest::run(index, &body, start, cancelled)?).into_response());
                }
                if stream.as_ref().is_some_and(|s| {
                    s.rolled()
                        || body["sort"].as_array().is_some_and(|keys| {
                            keys.len() == 3
                                || keys
                                    .first()
                                    .is_some_and(|field| field.get("@timestamp").is_some())
                        })
                        || body["sort"].get("@timestamp").is_some()
                }) {
                    if typed_keys.is_some() || pipeline.is_some() || page.any() {
                        return Err(invalid("backing index search does not support URL options"));
                    }
                    drop(active);
                    let (query, keys) = multi_search::parse(body)?;
                    let entries = targets()
                        .map(|(name, entry)| (name.as_str(), entry))
                        .collect();
                    return Ok(Json(multi_search::page(
                        entries, query, keys, start, true, cancelled,
                    )?)
                    .into_response());
                }
                let fusion = body["query"].get("rustsearch_rrf").is_some();
                if fusion || body["query"].get("knn").is_some() {
                    if pipeline.is_some() || page.any() {
                        return Err(invalid(
                            "knn does not support a search pipeline or URL options",
                        ));
                    }
                    let result = if fusion {
                        let (req, text) = vectors::rrf(&body)?;
                        index.rrf_checked(req, text, cancelled)?
                    } else {
                        index.knn_checked(vectors::parse(&body)?, cancelled)?
                    };
                    return Ok(Json(query::output(
                        &rustsearch_core::Search::default(),
                        name,
                        result,
                        vec![],
                        start.elapsed().as_millis(),
                    )?)
                    .into_response());
                }
                page.prepare(&mut body)?;
                let source = source_filter::Filter::take(&mut body)?;
                let revision = hit_revision::Wanted::take(&mut body)?;
                let highlight = highlight::take(index, &mut body)?;
                let (mut query, mut terms) = query::parse(&body, false)?;
                if let Some(pipeline) = pipeline {
                    pipeline.apply(&mut query, index.schema())?;
                }
                if typed_keys == Some(true) {
                    query::type_keys(&mut query, &mut terms, index.schema())?;
                }
                let result = index.search_with_long_keys(&query, cancelled)?;
                let revision = revision.note(&result);
                let mut out =
                    query::output(&query, name, result, terms, start.elapsed().as_millis())?;
                revision.apply(&mut out)?;
                if let Some(highlight) = highlight {
                    highlight.apply(index, &mut out, cancelled)?;
                }
                source.apply(&mut out)?;
                page.apply(&mut out)?;
                out["took"] = json!(start.elapsed().as_millis());
                out
            }
            _ => return Err(invalid("unsupported operation")),
        };
        Ok(Json(result).into_response())
    });
    deadline.run(task).await
}

fn read_set<'a>(
    action: &str,
    targets: impl Iterator<Item = (&'a String, &'a Entry)>,
    bytes: &[u8],
    cancelled: &dyn Fn() -> bool,
) -> Result<Response> {
    if action.is_empty() || action == "_mapping" {
        return multi_read::mappings(targets, cancelled);
    }
    if action == "_settings" {
        if !bytes.is_empty() {
            return Err(invalid("settings does not accept a body"));
        }
        let mut out = serde_json::Map::new();
        for (target, entry) in targets {
            out.insert(target.clone(), settings::report(target, entry));
        }
        return Ok(Json(Value::Object(out)).into_response());
    }
    if action == "_stats" {
        if !bytes.is_empty() {
            return Err(invalid("document stats does not accept a body"));
        }
        let mut rows = Vec::new();
        for (target, entry) in targets {
            rows.push((target, entry.read()?.index.doc_stats()));
        }
        return Ok(Json(stats::report(rows)).into_response());
    }
    if action == "_count" {
        let body = if bytes.is_empty() {
            json!({})
        } else {
            parse_json(bytes)?
        };
        let count = query::parse(&body, true)?.0;
        return Ok(Json(multi_count::count(
            targets.map(|(_, entry)| entry),
            &count,
            cancelled,
        )?)
        .into_response());
    }
    Err(invalid("operation requires one alias target"))
}

fn parse_json(bytes: &[u8]) -> Result<Value> {
    serde_json::from_slice(bytes).map_err(|_| invalid("malformed JSON"))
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

fn generate_id() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| ApiError::internal())?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

const CONFLICT: &str = "version_conflict_engine_exception";

fn conflict() -> ApiError {
    ApiError(
        StatusCode::CONFLICT,
        CONFLICT,
        "document revision does not match".into(),
    )
}

fn precondition(
    options: &[(String, String)],
    writing: bool,
    conditional: bool,
    versioned: bool,
) -> Result<Guard> {
    let mut version = None;
    let mut kind = None;
    let mut refresh = false;
    let mut seq = None;
    let mut term = None;
    for (name, value) in options {
        let number = || {
            value
                .parse::<u64>()
                .ok()
                .filter(|n| *n <= i64::MAX as u64)
                .ok_or_else(|| invalid("invalid revision number"))
        };
        match name.as_str() {
            "refresh"
                if writing
                    && !refresh
                    && matches!(value.as_str(), "true" | "false" | "wait_for") =>
            {
                refresh = true
            }
            "version" if versioned && version.is_none() => version = Some(number()?),
            "version_type" if versioned && kind.is_none() => kind = Some(value.as_str()),
            "if_seq_no" if writing && conditional && seq.is_none() => seq = Some(number()?),
            "if_primary_term" if writing && conditional && term.is_none() => term = Some(number()?),
            _ => return Err(invalid("unsupported or repeated query parameter")),
        }
    }
    versions::guard(revision_pair(seq, term)?, version, kind)
}

fn revision_pair(seq: Option<u64>, term: Option<u64>) -> Result<Option<Revision>> {
    match (seq, term) {
        (None, None) => Ok(None),
        (Some(seq_no), Some(primary_term)) if primary_term > 0 => Ok(Some(Revision {
            seq_no,
            primary_term,
        })),
        _ => Err(invalid(
            "provide if_seq_no and a positive if_primary_term together",
        )),
    }
}

fn shards() -> Value {
    json!({"total":1,"successful":1,"failed":0})
}

fn with_revision(mut value: Value, revision: Option<Revision>) -> Value {
    if let Some(rev) = revision {
        value["_seq_no"] = json!(rev.seq_no);
        value["_primary_term"] = json!(rev.primary_term);
    }
    value
}

fn document(
    entry: &Entry,
    name: &str,
    id: &str,
    (method, bytes): (Method, &[u8]),
    create_only: bool,
    guard: Guard,
    editable: Option<&EditableFields>,
) -> Result<Response> {
    let active = entry.read()?;
    let covered = editable.map_or(Ok(true), |grant| grant.covers(&active.index, id))?;
    let (previous, rev, version) = match active.index.get_revision(id)? {
        Some((source, rev, version)) if covered => (Some(source), rev, version),
        _ => (None, None, 0),
    };
    if matches!(method, Method::GET | Method::HEAD) {
        return Ok(match previous {
            Some(source) => Json(with_revision(
                json!({"_index":name,"_id":id,"found":true,"_source":source,"_version":version}),
                rev,
            ))
            .into_response(),
            None => (
                StatusCode::NOT_FOUND,
                Json(json!({"_index":name,"_id":id,"found":false})),
            )
                .into_response(),
        });
    }
    let current = if previous.is_some() {
        Some(version)
    } else {
        active.index.deleted_version(id)?
    };
    let next = guard.next(rev, current)?;
    drop(active);
    // The caller holds the per-index write lock from lookup through commit.
    if create_only && previous.is_some() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            CONFLICT,
            "document already exists".into(),
        ));
    }
    let (status, result) = match method {
        Method::DELETE => {
            entry.apply(vec![(id.into(), None, next)], false)?;
            if previous.is_none() {
                (StatusCode::NOT_FOUND, "not_found")
            } else {
                (StatusCode::OK, "deleted")
            }
        }
        Method::POST if !create_only => {
            let missing = || {
                ApiError(
                    StatusCode::NOT_FOUND,
                    "document_missing_exception",
                    "missing document".into(),
                )
            };
            let body = parse_json(bytes)?;
            if let Some(script) = body.get("script") {
                // The increment reads an existing value. It never creates.
                let mut value = previous.ok_or_else(missing)?;
                increment::apply(&entry.read()?.index, &mut value, bytes, script)?;
                entry.put(id, value, next)?;
                (StatusCode::OK, "updated")
            } else {
                let (doc, patch) = Patch::parse(body)?;
                let existed = previous.is_some();
                if let (Some(fields), Some(stored)) = (editable, &previous) {
                    fields.check(stored, &doc)?;
                }
                let value = patch.settle(previous, doc).ok_or_else(missing)?;
                entry.put(id, value, next)?;
                if existed {
                    (StatusCode::OK, "updated")
                } else {
                    (StatusCode::CREATED, "created")
                }
            }
        }
        Method::PUT | Method::POST => {
            let value = parse_json(bytes)?;
            if entry.stream && !streams::timestamp(&value) {
                return Err(invalid("stream requires a single RFC3339 @timestamp"));
            }
            entry.put(id, value, next)?;
            if previous.is_some() {
                (StatusCode::OK, "updated")
            } else {
                (StatusCode::CREATED, "created")
            }
        }
        _ => return Err(invalid("unsupported document method")),
    };
    let revision = entry.read()?.index.last_revision();
    Ok((
        status,
        Json(with_revision(
            json!({"_index":name,"_id":id,"result":result,"_version":next,"_shards":shards()}),
            revision,
        )),
    )
        .into_response())
}

type Changes = Vec<(String, Option<Value>, u64)>;

struct BulkItem {
    id: String,
    value: Option<Value>,
    create_only: bool,
    generated: bool,
    guard: Guard,
    /// Set for an update action. The value is then the doc to merge.
    patch: Option<Patch>,
}

/// What an update action does when its document is missing.
struct Patch {
    as_upsert: bool,
    upsert: Option<Value>,
}

impl Patch {
    /// Split the body of an update into the doc and the upsert rules.
    fn parse(mut body: Value) -> Result<(Value, Self)> {
        let fields = query::object(&body, &["doc", "doc_as_upsert", "upsert"])?;
        let as_upsert = match fields.get("doc_as_upsert") {
            None => false,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => return Err(invalid("expected boolean doc_as_upsert")),
        };
        if !body["doc"].is_object()
            || fields
                .get("upsert")
                .is_some_and(|upsert| !upsert.is_object())
        {
            return Err(invalid("expected doc object and, if given, upsert object"));
        }
        let upsert = body.get_mut("upsert").map(Value::take);
        Ok((body["doc"].take(), Self { as_upsert, upsert }))
    }

    /// The document to store, or nothing when it is missing and the
    /// request does not create it. The separate upsert is stored without
    /// the doc.
    fn settle(self, previous: Option<Value>, doc: Value) -> Option<Value> {
        match previous {
            Some(mut value) => {
                merge_document(&mut value, doc);
                Some(value)
            }
            None if self.as_upsert => Some(doc),
            None => self.upsert,
        }
    }
}

enum Initial<'a> {
    Empty(query::Schema, Option<String>),
    Doc(&'a str, Value, u64),
    Batch(Vec<BulkItem>),
}

// Template-backed writes use the same fixed schema as explicit index creation.
fn initial_index(
    root: &FsPath,
    template: Option<query::Schema>,
    infer: impl FnOnce() -> Result<query::Schema>,
) -> Result<(Index, Option<tempfile::TempDir>)> {
    if let Some(schema) = template {
        return Ok((Index::create(root, schema)?, None));
    }
    let schema = infer()?;
    let generation = new_generation(root)?;
    Ok((Index::create(generation.path(), schema)?, Some(generation)))
}

// Only publish a complete first write. A failed initialization drops staging
// without reserving a name or persisting an incomplete inferred mapping.
fn create(
    catalog: &Catalog,
    name: &str,
    initial: Initial<'_>,
    start: Instant,
    template: Option<query::Schema>,
) -> Result<Response> {
    let dest = catalog.dir.join(format!("index-{name}"));
    let staging = tempfile::Builder::new()
        .prefix(".creating-")
        .tempdir_in(&catalog.dir)?;
    let response = match initial {
        Initial::Empty(schema, import_id) => {
            drop(Index::create(staging.path(), schema)?);
            // Publish the import marker and index in the same directory rename.
            // A reindexed or restored copy never inherits this ownership marker.
            if let Some(id) = import_id {
                let mut marker = File::create_new(staging.path().join(IMPORT_MARKER))?;
                marker.write_all(id.as_bytes())?;
                marker.sync_all()?;
            }
            Json(json!({"acknowledged":true,"shards_acknowledged":true,"index":name}))
                .into_response()
        }
        Initial::Doc(id, source, version) => {
            let (index, generation) = initial_index(staging.path(), template, || {
                infer::schema(std::iter::once(&source))
            })?;
            index.write_versioned(vec![(id.into(), Some(source), version)], false)?;
            let revision = index.last_revision();
            drop(index);
            if let Some(generation) = generation {
                publish(generation)?;
            }
            (
                StatusCode::CREATED,
                Json(with_revision(
                    json!({"_index":name,"_id":id,"result":"created","_version":version,"_shards":shards()}),
                    revision,
                )),
            )
                .into_response()
        }
        Initial::Batch(changes) => {
            if changes
                .iter()
                .all(|item| matches!(item.guard, Guard::Revision(_)))
            {
                let items = changes
                    .iter()
                    .map(|item| {
                        bulk_conflict(
                            name,
                            &item.id,
                            if item.value.is_some() {
                                "index"
                            } else {
                                "delete"
                            },
                            "missing document",
                        )
                    })
                    .collect::<Vec<_>>();
                return Ok(Json(
                    json!({"took":start.elapsed().as_millis(),"errors":true,"items":items}),
                )
                .into_response());
            }
            let (index, generation) = initial_index(staging.path(), template, || {
                infer::schema(
                    changes
                        .iter()
                        .filter(|item| !matches!(item.guard, Guard::Revision(_)))
                        .filter_map(|item| item.value.as_ref()),
                )
            })?;
            let entry = Entry::new(index, None);
            let result = bulk(&entry, name, changes, start, true, None)?;
            drop(entry);
            if let Some(generation) = generation {
                publish(generation)?;
            }
            Json(result).into_response()
        }
    };
    sync_directory(staging.path())?;
    fs::rename(staging.path(), &dest)?;
    let opened = match Entry::open(&dest).and_then(|entry| catalog.logged(entry, &dest)) {
        Ok(index) => index,
        Err(error) => {
            fs::rename(&dest, staging.path())?;
            return Err(error);
        }
    };
    let mut indices = catalog.indices.write().map_err(|_| ApiError::internal())?;
    indices.insert(name.to_owned(), opened);
    catalog.namespace.confirm(&catalog.dir)?;
    Ok(response)
}

fn parse_bulk(name: &str, bytes: &[u8]) -> Result<Vec<BulkItem>> {
    let mut changes = Vec::new();
    let mut seen = HashSet::new();
    parse_bulk_items(bytes, |target, item| {
        if target.is_some_and(|target| target != name) {
            return Err(invalid("different target index"));
        }
        if !seen.insert(item.id.clone()) {
            return Err(invalid("duplicate id in batch"));
        }
        changes.push(item);
        Ok(())
    })?;
    Ok(changes)
}

fn parse_bulk_items(
    bytes: &[u8],
    mut append: impl FnMut(Option<&str>, BulkItem) -> Result<()>,
) -> Result<()> {
    let data = std::str::from_utf8(bytes).map_err(|_| invalid("expected UTF-8 NDJSON"))?;
    let mut lines = data.lines();
    let mut count = 0;
    while let Some(line) = lines.next() {
        if count >= 10000 {
            return Err(invalid("at most 10000 bulk items"));
        }
        count += 1;
        let meta = parse_json(line.as_bytes())?;
        let (op, info) = query::single(&meta)?;
        let info = query::object(
            info,
            &[
                "_id",
                "_index",
                "if_seq_no",
                "if_primary_term",
                "version",
                "version_type",
            ],
        )?;
        let number = |key: &str| {
            info.get(key)
                .map(|v| {
                    v.as_u64()
                        .filter(|n| *n <= i64::MAX as u64)
                        .ok_or_else(|| invalid("invalid revision number"))
                })
                .transpose()
        };
        let guard = versions::guard(
            revision_pair(number("if_seq_no")?, number("if_primary_term")?)?,
            number("version")?,
            info.get("version_type").map(query::string).transpose()?,
        )?;
        if !matches!(guard, Guard::None)
            && (!info.contains_key("_id") || !matches!(op, "index" | "delete" | "update"))
        {
            return Err(invalid(
                "bulk conditions require index, update or delete with a stable _id",
            ));
        }
        if op == "update" && matches!(guard, Guard::External(..)) {
            return Err(invalid("a bulk update accepts only a revision condition"));
        }
        let target = info.get("_index").map(query::string).transpose()?;
        let id = match info.get("_id") {
            Some(id) => query::string(id)?.to_owned(),
            None if matches!(op, "index" | "create") => generate_id()?,
            None => return Err(invalid("missing _id")),
        };
        rustsearch_core::validate_id(&id)?;
        let value = match op {
            "index" | "create" => Some(parse_json(
                lines
                    .next()
                    .ok_or_else(|| invalid("missing source"))?
                    .as_bytes(),
            )?),
            "delete" => None,
            "update" => None,
            _ => return Err(invalid("expected index, create, update or delete action")),
        };
        let (value, patch) = if op == "update" {
            let body = parse_json(
                lines
                    .next()
                    .ok_or_else(|| invalid("missing update body"))?
                    .as_bytes(),
            )?;
            let (doc, patch) = Patch::parse(body)?;
            (Some(doc), Some(patch))
        } else {
            (value, None)
        };
        append(
            target,
            BulkItem {
                id,
                value,
                create_only: op == "create",
                generated: !info.contains_key("_id"),
                guard,
                patch,
            },
        )?;
    }
    if count == 0 {
        return Err(invalid("empty bulk request"));
    }
    Ok(())
}

fn bulk_conflict(name: &str, id: &str, op: &str, reason: &str) -> Value {
    json!({op:{"_index":name,"_id":id,"status":409,
        "error":{"type":CONFLICT,"reason":reason}}})
}

fn bulk(
    entry: &Entry,
    name: &str,
    batch: Vec<BulkItem>,
    start: Instant,
    initial: bool,
    pipeline: Option<&ingest::Pipeline>,
) -> Result<Value> {
    let (errors, items) = bulk_items(entry, name, batch, initial, pipeline)?;
    Ok(bulk_result(start, errors, items))
}

/// The most documents one delete by query removes. An index remembers at
/// most 32,768 deletions of the last minute, so larger sweeps cannot pass.
const SWEEP_LIMIT: usize = 10_000;

/// URL options of a delete by query.
struct Sweep {
    max_docs: Option<usize>,
    batch: usize,
}

impl Sweep {
    /// Take the options this route knows. What is left is checked like on
    /// any other write.
    fn take(options: &mut Vec<(String, String)>) -> Result<Self> {
        let mut sweep = Self {
            max_docs: None,
            batch: 1000,
        };
        let mut seen = Vec::new();
        let mut rest = Vec::new();
        for (name, value) in options.drain(..) {
            let number = |highest: usize| {
                value
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=highest).contains(n))
                    .ok_or_else(|| invalid("by query option out of range"))
            };
            let known = matches!(
                name.as_str(),
                "max_docs" | "scroll_size" | "conflicts" | "wait_for_completion"
            );
            if known && seen.contains(&name) {
                return Err(invalid("repeated query parameter"));
            }
            match name.as_str() {
                "max_docs" => sweep.max_docs = Some(number(SWEEP_LIMIT)?),
                "scroll_size" => sweep.batch = number(10_000)?,
                // The request holds the write guard, so nothing conflicts.
                "conflicts" if matches!(value.as_str(), "abort" | "proceed") => {}
                "wait_for_completion" if value == "true" => {}
                "conflicts" | "wait_for_completion" => {
                    return Err(invalid("unsupported by query option"));
                }
                _ => {
                    rest.push((name, value));
                    continue;
                }
            }
            seen.push(name);
        }
        *options = rest;
        Ok(sweep)
    }

    /// Combine max_docs of the body with the query parameter.
    fn limit(&self, body: Option<&Value>) -> Result<Option<usize>> {
        Ok(match (body, self.max_docs) {
            (Some(_), Some(_)) => return Err(invalid("max_docs given twice")),
            (Some(value), None) => Some(
                value
                    .as_u64()
                    .filter(|n| (1..=SWEEP_LIMIT as u64).contains(n))
                    .ok_or_else(|| invalid("max_docs must be 1 to 10000"))?
                    as usize,
            ),
            (None, given) => given,
        })
    }
}

/// Write every matching document again, changed by an optional long
/// increment, under the write guard of the index. All new sources are
/// computed before the first batch, so a document the script cannot change
/// refuses the whole request without writing.
fn update_by_query(
    entry: &Entry,
    name: &str,
    bytes: &[u8],
    sweep: Sweep,
    start: Instant,
    // The first ends the preparation when the client leaves. Once documents
    // change only an administrator stops it.
    (cancelled, stop): (&dyn Fn() -> bool, Option<&tasks::Task>),
) -> Result<Value> {
    if entry.stream {
        return Err(invalid("a data stream accepts only new documents"));
    }
    let request = increment::ByQuery::parse(bytes)?;
    let max_docs = sweep.limit(request.max_docs.as_ref())?;
    let asked = request
        .query
        .clone()
        .unwrap_or_else(|| json!({"match_all": {}}));
    let changed = {
        let active = entry.read()?;
        let index = &active.index;
        let (count, _) = query::parse(&json!({"query": asked, "size": 0}), false)?;
        let matching = index.search_checked(&count, cancelled)?.total;
        let planned = match max_docs {
            Some(most) => matching.min(most),
            // Refuse instead of changing an arbitrary part.
            None if matching > SWEEP_LIMIT => {
                return Err(invalid(
                    "more than 10000 documents match, narrow the query or pass max_docs",
                ));
            }
            None => matching,
        };
        let mut changed = Vec::with_capacity(planned);
        if planned > 0 {
            let (search, _) = query::parse(&json!({"query": asked, "size": planned}), false)?;
            for hit in index.search_checked(&search, cancelled)?.hits {
                if cancelled() {
                    return Err(ApiError::internal());
                }
                let mut value = index.get(&hit.id)?.ok_or_else(ApiError::internal)?;
                request.apply(index, &mut value)?;
                changed.push((hit.id, value));
            }
            if changed.len() != planned {
                return Err(ApiError::internal());
            }
        }
        changed
    };
    let total = changed.len();
    let (mut updated, mut batches) = (0, 0);
    let mut rest = changed.into_iter().peekable();
    while rest.peek().is_some() {
        stop.map_or(Ok(()), tasks::Task::check)?;
        let batch: Vec<BulkItem> = rest
            .by_ref()
            .take(sweep.batch)
            .map(|(id, value)| BulkItem {
                id,
                value: Some(value),
                create_only: false,
                generated: false,
                guard: Guard::None,
                patch: None,
            })
            .collect();
        let expected = batch.len();
        let (errors, items) = bulk_items(entry, name, batch, false, None)?;
        let written = items
            .iter()
            .filter(|item| item["index"]["status"] == 200)
            .count();
        if errors || written != expected {
            return Err(ApiError::internal());
        }
        updated += written;
        batches += 1;
    }
    Ok(json!({
        "took": start.elapsed().as_millis() as u64,
        "timed_out": false,
        "total": total,
        "updated": updated,
        "deleted": 0,
        "batches": batches,
        "version_conflicts": 0,
        "noops": 0,
        "retries": {"bulk": 0, "search": 0},
        "throttled_millis": 0,
        "requests_per_second": -1.0,
        "throttled_until_millis": 0,
        "failures": [],
    }))
}

/// Delete every document that matches, in batches, under the write guard
/// of the index. No other write runs in between, so the documents found
/// are the documents deleted.
fn delete_by_query(
    entry: &Entry,
    name: &str,
    bytes: &[u8],
    sweep: Sweep,
    start: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<Value> {
    let body = parse_json(bytes)?;
    let fields = query::object(&body, &["query", "max_docs"])?;
    let asked = fields
        .get("query")
        .ok_or_else(|| invalid("delete by query requires a query"))?;
    let max_docs = sweep.limit(fields.get("max_docs"))?;
    let mut total = None;
    let (mut deleted, mut batches) = (0, 0);
    loop {
        let size = total.map_or(sweep.batch, |total: usize| {
            (total - deleted).min(sweep.batch)
        });
        if size == 0 {
            break;
        }
        let (search, _) = query::parse(&json!({"query": asked, "size": size}), false)?;
        let found = entry.read()?.index.search_checked(&search, cancelled)?;
        let planned = match total {
            Some(planned) => planned,
            None => {
                let planned = match max_docs {
                    Some(most) => found.total.min(most),
                    // Refuse instead of deleting an arbitrary part.
                    None if found.total > SWEEP_LIMIT => {
                        return Err(invalid(
                            "more than 10000 documents match, narrow the query or pass max_docs",
                        ));
                    }
                    None => found.total,
                };
                total = Some(planned);
                planned
            }
        };
        let batch: Vec<BulkItem> = found
            .hits
            .into_iter()
            .take(planned - deleted)
            .map(|hit| BulkItem {
                id: hit.id,
                value: None,
                create_only: false,
                generated: false,
                guard: Guard::None,
                patch: None,
            })
            .collect();
        if batch.is_empty() {
            break;
        }
        let expected = batch.len();
        let (errors, items) = bulk_items(entry, name, batch, false, None)?;
        let removed = items
            .iter()
            .filter(|item| item["delete"]["status"] == 200)
            .count();
        if errors || removed != expected {
            return Err(ApiError::internal());
        }
        deleted += removed;
        batches += 1;
    }
    let total = total.unwrap_or(0);
    if deleted != total {
        return Err(ApiError::internal());
    }
    Ok(json!({
        "took": start.elapsed().as_millis() as u64,
        "timed_out": false,
        "total": total,
        "deleted": deleted,
        "batches": batches,
        "version_conflicts": 0,
        "noops": 0,
        "retries": {"bulk": 0, "search": 0},
        "throttled_millis": 0,
        "requests_per_second": -1.0,
        "throttled_until_millis": 0,
        "failures": [],
    }))
}

fn bulk_result(start: Instant, errors: bool, items: Vec<Value>) -> Value {
    let mut result = json!({"took":start.elapsed().as_millis(),"errors":errors});
    result["items"] = Value::Array(items);
    result
}

const BULK_OUTPUT_LIMIT: usize = 8 * 1024 * 1024;

// A failed processor must not turn a write into a delete or consume a revision.
// Fatal errors, including the shared request limit, abort before publication.
enum Prepared {
    Ready(BulkItem),
    Rejected(Value),
}

impl BulkItem {
    fn prepare(
        mut self,
        name: &str,
        pipeline: &ingest::Pipeline,
        remaining: &mut usize,
    ) -> Result<Prepared> {
        if self.patch.is_some() {
            // A processor would see the doc, not the document it becomes.
            return Err(invalid("bulk pipelines do not apply to update actions"));
        }
        if let Some(source) = self.value.take() {
            match pipeline.bulk_source(source, remaining) {
                Ok(doc) => self.value = Some(doc),
                Err(ApiError(StatusCode::BAD_REQUEST, kind, reason)) => {
                    let op = if self.create_only { "create" } else { "index" };
                    return Ok(Prepared::Rejected(json!({op:{
                        "_index":name,"_id":self.id,"status":400,"error":{"type":kind,"reason":reason}
                    }})));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(Prepared::Ready(self))
    }
}

fn bulk_items(
    entry: &Entry,
    name: &str,
    batch: Vec<BulkItem>,
    initial: bool,
    pipeline: Option<&ingest::Pipeline>,
) -> Result<(bool, Vec<Value>)> {
    if entry.stream
        && batch
            .iter()
            .any(|item| !item.create_only || !matches!(item.guard, Guard::None))
    {
        return Err(invalid("data stream bulk accepts only create actions"));
    }
    if entry.block.active() {
        let ApiError(status, kind, reason) = block::refused(name);
        let items = batch.iter().map(|item| {
            let op = match (&item.patch, &item.value) {
                (Some(_), _) => "update",
                (_, None) => "delete",
                _ if item.create_only => "create",
                _ => "index",
            };
            json!({op:{"_index":name,"_id":item.id,"status":status.as_u16(),"error":{"type":kind,"reason":reason}}})
        });
        return Ok((!batch.is_empty(), items.collect()));
    }
    let mut remaining = BULK_OUTPUT_LIMIT;
    let active = entry.read()?;
    let mut items = Vec::with_capacity(batch.len());
    let mut changes = Vec::with_capacity(batch.len());
    let mut positions = Vec::with_capacity(batch.len());
    let mut errors = false;
    for mut item in batch {
        if let Some(p) = pipeline {
            item = match item.prepare(name, p, &mut remaining)? {
                Prepared::Ready(item) => item,
                Prepared::Rejected(error) => {
                    items.push(error);
                    errors = true;
                    continue;
                }
            };
        }
        let BulkItem {
            id,
            value,
            create_only,
            generated,
            guard,
            patch,
        } = item;
        if entry.stream && !value.as_ref().is_some_and(streams::timestamp) {
            errors = true;
            items.push(json!({"create":{"_index":name,"_id":id,"status":400,"error":{"type":"mapper_parsing_exception","reason":"stream requires a single RFC3339 @timestamp"}}}));
            continue;
        }
        let observed = if initial {
            None
        } else {
            active.index.get_revision(&id)?
        };
        let previous = observed.is_some();
        let current = match &observed {
            Some(row) => Some(row.2),
            None => active.index.deleted_version(&id)?,
        };
        let patched = patch.is_some();
        let (source, revision) = match observed {
            Some((source, rev, _)) => (Some(source), rev),
            None => (None, None),
        };
        let next = match guard.next(revision, current) {
            Ok(next) => next,
            Err(error) if error.0 == StatusCode::CONFLICT => {
                errors = true;
                let op = match (patched, value.is_some()) {
                    (true, _) => "update",
                    (false, true) => "index",
                    (false, false) => "delete",
                };
                items.push(bulk_conflict(
                    name,
                    &id,
                    op,
                    "document revision does not match",
                ));
                continue;
            }
            Err(error) => return Err(error),
        };
        // An update becomes the merged document, or the document its
        // upsert rules create.
        let value = match (patch, value) {
            (Some(patch), Some(doc)) => match patch.settle(source, doc) {
                Some(value) => Some(value),
                None => {
                    errors = true;
                    items.push(json!({"update":{"_index":name,"_id":id,"status":404,
                        "error":{"type":"document_missing_exception","reason":"missing document"}}}));
                    continue;
                }
            },
            (_, value) => value,
        };
        if previous && (create_only || generated) {
            errors = true;
            let op = if create_only { "create" } else { "index" };
            items.push(bulk_conflict(name, &id, op, "document already exists"));
            continue;
        }
        let (op, status, result) = match (value.is_some(), previous) {
            (true, true) if patched => ("update", 200, "updated"),
            (true, false) if patched => ("update", 201, "created"),
            (true, true) => ("index", 200, "updated"),
            (true, false) if create_only => ("create", 201, "created"),
            (true, false) => ("index", 201, "created"),
            (false, true) => ("delete", 200, "deleted"),
            (false, false) => ("delete", 404, "not_found"),
        };
        positions.push(items.len());
        items.push(json!({op:{"_index":name,"_id":id,"status":status,"result":result,"_version":next,"_shards":shards()}}));
        changes.push((id, value, next));
    }
    drop(active);
    // Exclude conflicting documents from both schema inference and indexing.
    // Keep original positions for item failures returned by the storage layer.
    let outcomes = if changes.is_empty() {
        Vec::new()
    } else {
        entry.apply(changes, !initial)?
    };
    for (position, error) in positions.into_iter().zip(outcomes) {
        let item = &mut items[position];
        if let Some(reason) = error {
            let action = item
                .as_object_mut()
                .and_then(|v| v.values_mut().next())
                .and_then(Value::as_object_mut)
                .ok_or_else(ApiError::internal)?;
            action.remove("result");
            action.remove("_version");
            action.remove("_shards");
            action.insert("status".into(), json!(400));
            action.insert(
                "error".into(),
                json!({"type":"mapper_parsing_exception","reason":reason}),
            );
            errors = true;
        }
    }
    // Under the exclusive writer lock each accepted item consumed one number.
    // Rejected rows never reached the writer and must not shift later tokens.
    let mut revision = entry.read()?.index.last_revision();
    for row in items.iter_mut().rev() {
        let action = row
            .as_object_mut()
            .and_then(|v| v.values_mut().next())
            .ok_or_else(ApiError::internal)?;
        if action.get("error").is_some() {
            continue;
        }
        let current = revision.ok_or_else(ApiError::internal)?;
        *action = with_revision(action.take(), Some(current));
        revision = current
            .seq_no
            .checked_sub(1)
            .map(|seq_no| Revision { seq_no, ..current });
    }
    Ok((errors, items))
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    #[tokio::test]
    async fn disconnect_stops_an_active_worker_and_releases_capacity() {
        use std::{io::Write, net::TcpStream, time::Duration};
        use tokio::{net::TcpListener, sync::Notify, time::timeout};

        let slots = Arc::new(Semaphore::new(1));
        let started = Arc::new(Notify::new());
        let stopped = Arc::new(Notify::new());
        let app = Router::new().route(
            "/",
            get({
                let slots = slots.clone();
                let started = started.clone();
                let stopped = stopped.clone();
                move || async move {
                    let slot = slots.try_acquire_owned().unwrap();
                    worker(slot, move |cancelled| {
                        started.notify_one();
                        let deadline = Instant::now() + Duration::from_secs(5);
                        while !cancelled() {
                            if Instant::now() >= deadline {
                                return Err(ApiError::internal());
                            }
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        stopped.notify_one();
                        Ok(StatusCode::OK.into_response())
                    })
                    .await
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let limit = Duration::from_secs(3);
        timeout(limit, started.notified()).await.unwrap();
        assert_eq!(slots.available_permits(), 0);
        drop(client);
        timeout(limit, stopped.notified()).await.unwrap();
        let slot = timeout(limit, slots.acquire_owned())
            .await
            .unwrap()
            .unwrap();
        let result = worker(slot, |cancelled| {
            assert!(!cancelled());
            Ok(StatusCode::OK.into_response())
        })
        .await
        .unwrap_or_else(|_| panic!("worker failed"));
        assert_eq!(result.status(), StatusCode::OK);
        task.abort();
    }
    #[tokio::test]
    async fn bounded_queue_releases_capacity_after_timeout_and_cancel() {
        let slots = Arc::new(Semaphore::new(0));
        let waiting = pressure::Waiting::new(1);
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
