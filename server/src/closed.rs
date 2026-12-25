//! Close an index: its files stay where they are, but no reader or writer is
//! open and every request for it is refused. The mark is a file beside the
//! index, so a restart leaves it closed.
use super::{ApiError, Catalog, Entry, Result, admission, invalid, valid_name, worker};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::ErrorKind,
    path::Path as FsPath,
    sync::{Arc, MutexGuard, RwLock},
};

const MARKER: &str = ".closed";
/// A closed index costs a name and disk space, nothing else.
pub(super) const MAX: usize = 256;

/// Names of closed indexes. Changes happen under `indices.write()`, so a
/// reader of the open indexes sees a name in exactly one of the two.
#[derive(Default)]
pub(super) struct Closed(RwLock<BTreeSet<String>>);

/// Whether this index directory was closed, checked before it is opened.
pub(super) fn marked(root: &FsPath) -> Result<bool> {
    match root.join(MARKER).symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        _ => Err(ApiError::internal()),
    }
}

impl Closed {
    pub(super) fn new(names: BTreeSet<String>) -> Self {
        Self(RwLock::new(names))
    }

    pub(super) fn contains(&self, name: &str) -> Result<bool> {
        Ok(self
            .0
            .read()
            .map_err(|_| ApiError::internal())?
            .contains(name))
    }

    pub(super) fn names(&self) -> Result<Vec<String>> {
        let names = self.0.read().map_err(|_| ApiError::internal())?;
        Ok(names.iter().cloned().collect())
    }

    pub(super) fn change(&self, name: &str, closed: bool) -> Result<()> {
        let mut names = self.0.write().map_err(|_| ApiError::internal())?;
        if closed {
            names.insert(name.to_owned());
        } else {
            names.remove(name);
        }
        Ok(())
    }
}

pub(super) fn refused() -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        "index_closed_exception",
        "closed".into(),
    )
}

impl Catalog {
    /// Why this name is not among the open indexes.
    pub(super) fn absent(&self, name: &str, reason: &str) -> ApiError {
        match self.closed.contains(name) {
            Ok(true) => refused(),
            Ok(false) => ApiError(
                StatusCode::NOT_FOUND,
                "index_not_found_exception",
                reason.into(),
            ),
            Err(error) => error,
        }
    }

    fn changing(&self) -> Result<MutexGuard<'_, ()>> {
        self.creating.try_lock().map_err(|_| {
            ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "catalog change, flush or merge in progress".into(),
            )
        })
    }

    /// Neither exists as an open or closed index: say what the name is.
    fn unknown(&self, name: &str) -> Result<ApiError> {
        Ok(
            if self.aliases.resolve(name)?.is_some() || self.is_stream(name)? {
                invalid("open or close a physical index by its own name")
            } else {
                self.absent(name, "unknown index")
            },
        )
    }

    /// False when the index was closed already.
    fn close(&self, name: &str) -> Result<bool> {
        let _creation = self.changing()?;
        // Waits for every request that still uses an index.
        let mut indices = self.indices.write().map_err(|_| ApiError::internal())?;
        self.namespace.retry(&self.dir)?;
        let Some(entry) = indices.get(name) else {
            return if self.closed.contains(name)? {
                Ok(false)
            } else {
                Err(self.unknown(name)?)
            };
        };
        self.aliases.check_free(name, "closing")?;
        if self.closed.names()?.len() >= MAX {
            return Err(invalid("this server keeps up to 256 closed indexes"));
        }
        entry.confirm_current()?;
        let root = self.dir.join(format!("index-{name}"));
        let marker = root.join(MARKER);
        if let Err(error) = File::create_new(&marker)
            .and_then(|file| file.sync_all())
            .and_then(|()| super::sync_directory(&root))
        {
            // Still open here, so a restart should not find it closed.
            let _ = fs::remove_file(&marker);
            return Err(error.into());
        }
        self.pits.invalidate(name);
        self.closed.change(name, true)?;
        indices.remove(name);
        Ok(true)
    }

    fn open(&self, name: &str) -> Result<()> {
        let _creation = self.changing()?;
        {
            let indices = self.indices.read().map_err(|_| ApiError::internal())?;
            if indices.contains_key(name) {
                return Ok(());
            }
            if !self.closed.contains(name)? {
                return Err(self.unknown(name)?);
            }
            if self.capacity(indices.len())? >= 32 {
                return Err(invalid("this server supports up to 32 open indexes"));
            }
        }
        let root = self.dir.join(format!("index-{name}"));
        #[cfg(unix)]
        if !self.translog && root.join(super::translog::DIR).symlink_metadata().is_ok() {
            return Err(invalid(
                "index has a transaction log, start with --translog",
            ));
        }
        // Other indexes keep answering while this one is read from disk.
        let entry = self.logged(Entry::open(&root)?, &root)?;
        if entry.read()?.path.is_some() {
            super::publication::sync(&root)?;
        }
        let mut indices = self.indices.write().map_err(|_| ApiError::internal())?;
        fs::remove_file(root.join(MARKER))?;
        // From here on a restart opens it as well.
        self.closed.change(name, false)?;
        indices.insert(name.to_owned(), entry);
        super::sync_directory(&root)?;
        Ok(())
    }
}

async fn change(
    catalog: Arc<Catalog>,
    name: String,
    options: Option<String>,
    headers: HeaderMap,
    bytes: Bytes,
    close: bool,
) -> Result<Response> {
    if !valid_name(&name)
        || headers.contains_key("origin")
        || options.is_some()
        || !bytes.is_empty()
    {
        return Err(invalid(
            "expected one exact index without options and without a body",
        ));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    worker(slot, move |_| {
        // A snapshot and a group name every open index. A closed one would
        // look deleted to the other side.
        catalog.mirror.require_standalone()?;
        let mut reply = json!({"acknowledged": true, "shards_acknowledged": true});
        if close {
            let changed = catalog.close(&name)?;
            reply["shards_acknowledged"] = json!(changed);
            reply["indices"] = if changed {
                json!({name: {"closed": true}})
            } else {
                json!({})
            };
        } else {
            catalog.open(&name)?;
        }
        Ok(Json::<Value>(reply).into_response())
    })
    .await
}

/// `POST /{index}/_close`.
pub(super) async fn close(
    State(catalog): State<Arc<Catalog>>,
    Path(name): Path<String>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    change(catalog, name, options, headers, bytes, true).await
}

/// `POST /{index}/_open`.
pub(super) async fn open(
    State(catalog): State<Arc<Catalog>>,
    Path(name): Path<String>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    change(catalog, name, options, headers, bytes, false).await
}
