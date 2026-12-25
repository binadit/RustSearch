//! Single-writer replication between trusted local processes. A completed
//! snapshot is replaced atomically. The reader installs all indexes together.
use super::{ApiError, Catalog, Entry, Failure, Index, Result, valid_name};
use axum::{Json, extract::State, http::StatusCode};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
type Outcome<T> = std::result::Result<T, Failure>;
const NAME: &str = "current.rsnap";
const ROLE_FILE: &str = ".follower.json";
pub(super) const FOLLOWER: &[u8] = br#"{"role":"follower","version":1}"#;

/// Called under the catalog lock, before any failover or feed initialization.
/// Only a first successful sync needs to persist the role.
pub(super) fn check_role(data: &Path, follow: Option<&Follower>) -> Outcome<Option<Vec<u8>>> {
    let marker = follow.map(|f| match &f.expected {
        None => FOLLOWER.to_vec(),
        Some(id) => format!(r#"{{"role":"follower","version":2,"publisher":"{id}"}}"#).into_bytes(),
    });
    let path = data.join(ROLE_FILE);
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(marker),
        Err(e) => return Err(e.into()),
    };
    let Some(marker) = marker else {
        return Err("follower data directory requires --follow".into());
    };
    if !meta.is_file() || meta.len() != marker.len() as u64 || fs::read(path)? != marker {
        return Err("invalid follower role marker".into());
    }
    Ok(None)
}

pub(super) fn mark_follower(data: &Path, marker: &[u8]) -> Outcome<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(data)?;
    tmp.write_all(marker)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(data.join(ROLE_FILE))?;
    super::publication::sync(data)?;
    Ok(())
}

mod binding;
pub(super) struct Follower {
    pub dir: PathBuf,
    pub expected: Option<String>,
}
pub(super) enum Publisher {
    Identified(PathBuf),
    Bound(PathBuf),
    Legacy(PathBuf),
}
struct Feed {
    dir: PathBuf,
    primary: bool,
    _lock: Option<File>,
    publisher_id: Option<String>,
    generation: Mutex<String>,
    storage: Mutex<Option<tempfile::TempDir>>,
    error: AtomicBool,
    writes: AtomicU64,
}
pub(super) struct Mirror(Option<Feed>, bool);
pub(super) struct Dirty<'a>(&'a AtomicU64);
impl Drop for Dirty<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Release);
    }
}
impl Mirror {
    pub fn open(
        data: &Path,
        publish: Option<Publisher>,
        follow: Option<Follower>,
        existing: bool,
    ) -> Outcome<Self> {
        let identified = matches!(publish, Some(Publisher::Identified(_)));
        let mut publisher_id = None;
        let (dir, primary, bound) = match (publish, follow) {
            (None, None) => return Ok(Self(None, false)),
            (Some(Publisher::Legacy(d)), None) => (d, true, false),
            (Some(Publisher::Bound(d) | Publisher::Identified(d)), None) => (d, true, true),
            (None, Some(f)) if !existing => {
                publisher_id = f.expected;
                (f.dir, false, false)
            }
            _ => {
                return Err(
                    "select one replication role and use an empty replica data directory".into(),
                );
            }
        };
        if primary {
            fs::create_dir_all(&dir)?;
        }
        let dir = dir.canonicalize()?;
        let data = data.canonicalize()?;
        if data.starts_with(&dir) || dir.starts_with(&data) {
            return Err("use separate data and feed paths".into());
        }
        let lock = if primary {
            let (lock, owner) = binding::lock(&data, &dir, bound, identified)?;
            publisher_id = owner;
            Some(lock)
        } else {
            None
        };
        Ok(Self(
            Some(Feed {
                dir,
                primary,
                _lock: lock,
                publisher_id,
                generation: Mutex::default(),
                storage: Mutex::default(),
                error: AtomicBool::new(false),
                writes: AtomicU64::new(1),
            }),
            false,
        ))
    }
    /// A cluster member accepts only the writes its group can order.
    #[cfg(unix)]
    pub fn restrict(&mut self) {
        self.1 = true;
    }
    pub fn require_writer(&self) -> Result<()> {
        #[cfg(unix)]
        if self.1 {
            return Err(crate::cluster::unsupported());
        }
        match &self.0 {
            Some(f) if !f.primary => Err(ApiError(
                StatusCode::FORBIDDEN,
                "cluster_block_exception",
                "read-only replica".into(),
            )),
            _ => Ok(()),
        }
    }
    /// No other process learns the state of this catalog.
    pub fn require_standalone(&self) -> Result<()> {
        self.require_writer()?;
        if self.0.is_some() {
            return Err(crate::invalid("not available while publishing snapshots"));
        }
        Ok(())
    }
    /// A point in time reads one local view and belongs to this process, so
    /// a group member can hold one. A read-only replica still refuses.
    pub fn require_sessions(&self) -> Result<()> {
        if self.1 {
            return Ok(());
        }
        self.require_writer()
    }
    pub fn write_guard(&self, write: bool) -> Result<Option<Dirty<'_>>> {
        if write {
            self.require_writer()?;
        }
        match &self.0 {
            Some(f) if write => Ok(Some(Dirty(&f.writes))),
            _ => Ok(None),
        }
    }
}
pub(super) async fn status(State(c): State<Arc<Catalog>>) -> Json<Value> {
    #[cfg(unix)]
    if let Some(owner) = &c.cluster {
        return Json(owner.0.status());
    }
    let Some(f) = &c.mirror.0 else {
        return Json(json!({"role":"standalone"}));
    };
    Json(
        json!({"role":if f.primary{"primary"}else{"replica"},"generation":f.generation.lock().ok().map(|g|g.clone()),"error":f.error.load(Ordering::Acquire)}),
    )
}
/// Add or remove one member of a local write group, on its leader.
pub(super) async fn members(
    State(c): State<Arc<Catalog>>,
    body: axum::body::Bytes,
) -> Result<Json<Value>> {
    #[cfg(unix)]
    if c.cluster.is_some() {
        use crate::{cluster::Change, invalid, query};
        let request: Value =
            serde_json::from_slice(&body).map_err(|_| invalid("expected a JSON object"))?;
        let change = match query::single(&request)? {
            ("remove", id) => Change::Remove(
                id.as_u64()
                    .and_then(|id| u8::try_from(id).ok())
                    .filter(|id| *id != 0)
                    .ok_or_else(|| invalid("expected a member id from 1 to 255"))?,
            ),
            ("add", member) => Change::Add(
                serde_json::from_value(member.clone())
                    .map_err(|_| invalid("expected id, peer and http of the new member"))?,
            ),
            _ => return Err(invalid("expected add or remove")),
        };
        // Waits for a majority, so it must not hold an async worker.
        return tokio::task::spawn_blocking(move || match &c.cluster {
            Some(owner) => owner.0.reconfigure(change),
            None => Err(ApiError::internal()),
        })
        .await
        .map_err(|_| ApiError::internal())?
        .map(|()| Json(json!({"acknowledged": true})));
    }
    let _ = (c, body);
    Err(crate::invalid(
        "this server is not a member of a local write group",
    ))
}
pub(super) fn start(c: &Arc<Catalog>) -> Outcome<()> {
    let Some(feed) = &c.mirror.0 else {
        return Ok(());
    };
    let mut last = feed.writes.load(Ordering::Acquire);
    synchronize(c, feed)?;
    let owner = Arc::downgrade(c);
    std::thread::Builder::new()
        .name("snapshot".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let Some(c) = owner.upgrade() else { break };
                let Some(f) = &c.mirror.0 else { break };
                let current = f.writes.load(Ordering::Acquire);
                if f.primary && current == last {
                    continue;
                }
                match synchronize(&c, f) {
                    Ok(()) => {
                        last = current;
                        f.error.store(false, Ordering::Release);
                    }
                    Err(_) => {
                        if !f.error.swap(true, Ordering::AcqRel) {
                            eprintln!(
                                "Replication failed. Retaining last good generation and retrying."
                            );
                        }
                    }
                }
            }
        })?;
    Ok(())
}
fn synchronize(c: &Catalog, feed: &Feed) -> Outcome<()> {
    let generation = if feed.primary {
        export(c, &feed.dir, feed.publisher_id.as_deref())?
    } else {
        restore(c, feed)?
    };
    *feed.generation.lock().map_err(|_| "status lock")? = generation;
    Ok(())
}

fn export(c: &Catalog, dir: &Path, publisher: Option<&str>) -> Outcome<String> {
    let mut file = tempfile::Builder::new()
        .prefix(if publisher.is_some() { "rs3-" } else { "rs2-" })
        .rand_bytes(20)
        .tempfile_in(dir)?;
    let id = file
        .path()
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("snapshot name")?
        .to_owned();
    {
        let mut writer = BufWriter::new(file.as_file_mut());
        let mut crc = crc32fast::Hasher::new();
        let mut row = |value: Value| -> std::io::Result<()> {
            let mut line = serde_json::to_vec(&value)?;
            line.push(b'\n');
            writer.write_all(&line)?;
            crc.update(&line);
            Ok(())
        };
        if let Some(owner) = publisher {
            row(json!([id, owner]))?;
        } else {
            row(json!([id]))?;
        }
        let indexes = c.indices.read().map_err(|_| "catalog lock")?;
        for (name, entry) in indexes.iter() {
            let gen_data = entry.read().map_err(|_| "index lock")?;
            row(json!([
                name,
                gen_data.index.schema(),
                gen_data.path.is_some()
            ]))?;
            let deleted = gen_data.index.visit_versioned(|key, doc, version| {
                row(json!([null, key, doc, version]))?;
                Ok(())
            })?;
            row(json!([null, deleted]))?;
        }
        writeln!(writer, "{}", crc.finalize())?;
        writer.flush()?;
    }
    file.as_file().sync_all()?;
    file.persist(dir.join(NAME))?;
    Ok(id)
}

fn restore(c: &Catalog, f: &Feed) -> Outcome<String> {
    let previous = f.generation.lock().map_err(|_| "status lock")?.clone();
    let Some(snapshot) = decode(
        &f.dir.join(NAME),
        &c.dir,
        &previous,
        f.publisher_id.as_deref(),
    )?
    else {
        return Ok(previous);
    };
    let old = std::mem::replace(
        &mut *c.indices.write().map_err(|_| "catalog lock")?,
        snapshot.indexes,
    );
    drop(old);
    *f.storage.lock().map_err(|_| "storage lock")? = Some(snapshot.storage);
    Ok(snapshot.id)
}
struct Snapshot {
    indexes: HashMap<String, Entry>,
    storage: tempfile::TempDir,
    id: String,
}

pub(super) fn validate_publisher(expected: &str) -> Outcome<()> {
    if expected.len() != 32
        || !expected
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err("expected 32 lowercase hex characters for publisher".into());
    }
    Ok(())
}

/// Restore only an identified snapshot from a preselected trusted publisher.
pub fn restore_identified_snapshot(file: &Path, destination: &Path, expected: &str) -> Outcome<()> {
    validate_publisher(expected)?;
    restore_to(file, destination, Some(expected))
}

/// Rebuild a trusted snapshot in a new directory without replacing existing data.
pub fn restore_snapshot(file: &Path, destination: &Path) -> Outcome<()> {
    restore_to(file, destination, None)
}

fn restore_to(file: &Path, destination: &Path, expected: Option<&str>) -> Outcome<()> {
    if destination.symlink_metadata().is_ok() {
        return Err("restore needs a new data directory".into());
    }
    let parent = destination
        .parent()
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let snapshot = decode(file, parent, "", expected)?.ok_or("missing snapshot")?;
    drop(snapshot.indexes);
    for entry in fs::read_dir(snapshot.storage.path())? {
        let path = entry?.path();
        drop(Entry::open(&path).map_err(|_| "unable to reopen restored index")?);
    }
    fs::rename(snapshot.storage.path(), destination)?;
    Ok(())
}
fn decode(
    file: &Path,
    parent: &Path,
    previous: &str,
    expected: Option<&str>,
) -> Outcome<Option<Snapshot>> {
    let mut reader = BufReader::new(File::open(file)?);
    let mut crc = crc32fast::Hasher::new();
    let mut storage = None;
    let mut indexes = HashMap::new();
    let mut id = String::new();
    let mut versioned = false;
    let mut current = None;
    let mut batch = Vec::new();
    let mut bytes = 0;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        reader
            .by_ref()
            .take(64 * 1024 * 1024)
            .read_until(b'\n', &mut buf)?;
        if buf.last() != Some(&b'\n') {
            return Err("short or oversized snapshot record".into());
        }
        let record: Value = serde_json::from_slice(&buf)?;
        if !record.is_array() {
            if id.is_empty()
                || record.as_u64() != Some(u64::from(crc.finalize()))
                || !reader.fill_buf()?.is_empty()
            {
                return Err("bad snapshot checksum".into());
            }
            if let Some((name, index)) = current.take() {
                if versioned {
                    return Err("missing deletion history".into());
                }
                finish(&mut indexes, name, index, batch, None)?
            }
            break;
        }
        crc.update(&buf);
        let mut fields = match record {
            Value::Array(v) => v,
            _ => return Err("expected array".into()),
        };
        match fields.len() {
            1 | 2 if id.is_empty() => {
                // Check identity on the same open file before the unchanged-generation shortcut.
                let identified = match expected {
                    Some(owner) if fields.len() == 2 && fields[1].as_str() == Some(owner) => true,
                    None if fields.len() == 1 => false,
                    _ => return Err("snapshot publisher mismatch".into()),
                };
                id = fields[0]
                    .as_str()
                    .filter(|s| {
                        s.len() == 24
                            && if identified {
                                s.starts_with("rs3-")
                            } else {
                                s.starts_with("rs1-") || s.starts_with("rs2-")
                            }
                    })
                    .ok_or("unknown snapshot format")?
                    .to_owned();
                versioned = identified || id.starts_with("rs2-");
                if previous == id {
                    return Ok(None);
                }
                storage = Some(
                    tempfile::Builder::new()
                        .prefix(".reader-")
                        .tempdir_in(parent)?,
                );
            }
            3 if !id.is_empty() && fields[0].is_string() => {
                if let Some((name, index)) = current.take() {
                    if versioned {
                        return Err("missing deletion history".into());
                    }
                    finish(&mut indexes, name, index, std::mem::take(&mut batch), None)?
                }
                let name = fields[0]
                    .as_str()
                    .filter(|s| valid_name(s))
                    .ok_or("bad index name")?
                    .to_owned();
                if indexes.len() >= 32 || indexes.contains_key(&name) {
                    return Err("invalid snapshot index count".into());
                }
                let path = storage
                    .as_ref()
                    .ok_or("missing header")?
                    .path()
                    .join(format!("index-{name}"));
                let path = if fields[2].as_bool().ok_or("bad schema mode")? {
                    fs::create_dir(&path)?;
                    fs::write(path.join("CURRENT"), "generation-restored")?;
                    path.join("generation-restored")
                } else {
                    path
                };
                current = Some((
                    name,
                    Index::create(path, serde_json::from_value(fields[1].take())?)?,
                ));
                bytes = 0;
            }
            2 if versioned && fields[0].is_null() && fields[1].is_object() => {
                let (name, index) = current.take().ok_or("missing snapshot index")?;
                finish(
                    &mut indexes,
                    name,
                    index,
                    std::mem::take(&mut batch),
                    Some(fields[1].take()),
                )?;
            }
            n if n == (if versioned { 4 } else { 3 }) && fields[0].is_null() => {
                let (_, index) = current.as_ref().ok_or("missing schema")?;
                batch.push((
                    fields[1].as_str().ok_or("missing id")?.to_owned(),
                    Some(fields[2].take()),
                    if versioned {
                        fields[3]
                            .as_u64()
                            .filter(|v| *v <= i64::MAX as u64)
                            .ok_or("invalid document version")?
                    } else {
                        1
                    },
                ));
                bytes += buf.len();
                if batch.len() >= 1000 || bytes >= 8 * 1024 * 1024 {
                    index.write_versioned(std::mem::take(&mut batch), false)?;
                    bytes = 0;
                }
            }
            _ => return Err("invalid snapshot record".into()),
        }
    }
    Ok(Some(Snapshot {
        indexes,
        storage: storage.ok_or("missing snapshot")?,
        id,
    }))
}
fn finish(
    indexes: &mut HashMap<String, Entry>,
    name: String,
    index: Index,
    batch: super::Changes,
    deleted: Option<Value>,
) -> Outcome<()> {
    if !batch.is_empty() {
        index.write_versioned(batch, false)?;
    }
    if let Some(history) = deleted {
        index.restore_deletions(history)?;
    }
    indexes.insert(name, Entry::new(index, None));
    Ok(())
}

#[cfg(test)]
mod identified_tests {
    use super::*;
    #[test]
    fn publisher_must_match_even_for_the_current_generation() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join(NAME);
        let id = "rs3-00000000000000000000";
        let a = "a".repeat(32);
        let b = "b".repeat(32);
        let header = format!("{}\n", json!([id, a]));
        fs::write(
            &file,
            format!("{header}{}\n", crc32fast::hash(header.as_bytes())),
        )
        .unwrap();
        assert!(decode(&file, temp.path(), "", Some(&a)).unwrap().is_some());
        assert!(decode(&file, temp.path(), id, Some(&a)).unwrap().is_none());
        assert!(decode(&file, temp.path(), id, Some(&b)).is_err());
        assert!(decode(&file, temp.path(), id, None).is_err());
        fs::write(
            &file,
            format!(
                "{}\n{}\n",
                json!([id, b]),
                crc32fast::hash(header.as_bytes())
            ),
        )
        .unwrap();
        assert!(decode(&file, temp.path(), "", Some(&b)).is_err());
    }
}
