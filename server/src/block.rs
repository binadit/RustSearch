//! Stop document writes to one index. The mark is a file beside the index,
//! so it survives a restart. It is set while holding the write lock: after
//! the reply no earlier write is still running.
use super::{
    ApiError, Catalog, Entry, Result, ScopedGrant, admission, invalid, parse_json, worker,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::ErrorKind,
    path::Path as FsPath,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const MARKER: &str = ".write-block";

#[derive(Default)]
pub(super) struct Block(AtomicBool);

pub(super) fn refused(name: &str) -> ApiError {
    ApiError(
        StatusCode::FORBIDDEN,
        "cluster_block_exception",
        format!("index [{name}] blocked by: [FORBIDDEN/8/index write (api)];"),
    )
}

impl Block {
    pub(super) fn open(root: &FsPath) -> Result<Self> {
        match root.join(MARKER).symlink_metadata() {
            Ok(meta) if meta.is_file() => Ok(Self(AtomicBool::new(true))),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            _ => Err(ApiError::internal()),
        }
    }

    pub(super) fn active(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// The caller holds the write lock of the index.
    pub(super) fn set(&self, root: &FsPath, blocked: bool) -> Result<()> {
        let marker = root.join(MARKER);
        if blocked {
            // Refuse first. Should the disk fail, writes stay refused until
            // a restart or another request settles it.
            self.0.store(true, Ordering::Release);
            match File::create_new(&marker) {
                Ok(file) => file.sync_all()?,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
            super::sync_directory(root)?;
        } else {
            match fs::remove_file(&marker) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            super::sync_directory(root)?;
            self.0.store(false, Ordering::Release);
        }
        Ok(())
    }
}

/// `index.blocks.write` in any of the spellings that OpenSearch takes.
pub(super) fn wanted(body: &Value) -> Result<bool> {
    let unsupported = || invalid("only index.blocks.write can change on an existing index");
    let mut value = body;
    let mut path = String::new();
    // Every level holds one name, so nothing is ignored in silence.
    while let Value::Object(fields) = value {
        let (key, below) = fields
            .iter()
            .next()
            .filter(|_| fields.len() == 1)
            .ok_or_else(unsupported)?;
        value = below;
        if path.is_empty() && key == "settings" && below.is_object() {
            continue;
        }
        if !path.is_empty() {
            path.push('.');
        }
        path.push_str(key);
        if path.len() > 64 {
            return Err(unsupported());
        }
    }
    if path.strip_prefix("index.").unwrap_or(&path) != "blocks.write" {
        return Err(unsupported());
    }
    match value {
        Value::Bool(flag) => Ok(*flag),
        Value::Null => Ok(false),
        Value::String(text) if text == "true" => Ok(true),
        Value::String(text) if text == "false" => Ok(false),
        _ => Err(invalid("index.blocks.write must be true or false")),
    }
}

async fn change(catalog: Arc<Catalog>, name: String, blocked: bool) -> Result<()> {
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    worker(slot, move |_| {
        #[cfg(unix)]
        let group = catalog.cluster.as_ref().map(|owner| owner.0.clone());
        #[cfg(unix)]
        let _order = match &group {
            Some(group) => Some(group.order.read().map_err(|_| ApiError::internal())?),
            None => None,
        };
        #[cfg(unix)]
        let grouped = group.is_some();
        #[cfg(not(unix))]
        let grouped = false;
        if !grouped {
            catalog.mirror.require_writer()?;
        }
        // The guard keeps the index from being removed or replaced.
        let indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let Some(entry) = indices.get(&name) else {
            if catalog.aliases.resolve(&name)?.is_some() || catalog.is_stream(&name)? {
                return Err(invalid("block a physical index by its own name"));
            }
            return Err(catalog.absent(&name, "unknown index"));
        };
        let _writes = entry.exclusive()?;
        #[cfg(unix)]
        if let Some(group) = &group {
            // The log puts the block after every earlier write on each member.
            let term = entry.read()?.index.clock().primary_term;
            group.block(&name, term, blocked)?;
            return Ok(StatusCode::OK.into_response());
        }
        let root = catalog.dir.join(format!("index-{name}"));
        entry.block.set(&root, blocked)?;
        Ok(StatusCode::OK.into_response())
    })
    .await
    .map(drop)
}

/// `PUT /{index}/_block/write`.
pub(super) async fn add(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<BTreeMap<String, String>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if headers.contains_key("origin") || options.is_some() || !bytes.is_empty() {
        return Err(invalid("a block takes no options and no body"));
    }
    if path.get("block").map(String::as_str) != Some("write") {
        return Err(invalid("only the write block is supported"));
    }
    let name = path.get("index").cloned().unwrap_or_default();
    change(catalog, name.clone(), true).await?;
    Ok(Json(json!({
        "acknowledged": true, "shards_acknowledged": true,
        "indices": [{"name": name, "blocked": true}]
    }))
    .into_response())
}

/// `PUT /_settings` with only the write block, for every index in turn. An
/// index that is made meanwhile is not included.
pub(super) async fn everywhere(
    State(catalog): State<Arc<Catalog>>,
    scoped: Option<Extension<ScopedGrant>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>> {
    if scoped.is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "settings of every index require admin".into(),
        ));
    }
    if headers.contains_key("origin") || options.is_some() {
        return Err(invalid("a settings change takes no options"));
    }
    let blocked = wanted(&parse_json(&bytes)?)?;
    let mut names: Vec<_> = {
        let indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
        indices.keys().cloned().collect()
    };
    names.sort_unstable();
    for name in names {
        match change(catalog.clone(), name.clone(), blocked).await {
            Ok(()) => {}
            // Deleted since the list was made.
            Err(ApiError(_, "index_not_found_exception", _)) => {}
            Err(ApiError(status, kind, reason)) => {
                let reason = format!(
                    "stopped at index [{name}], those before it in order of name have changed: {reason}"
                );
                return Err(ApiError(status, kind, reason));
            }
        }
    }
    Ok(Json(json!({"acknowledged": true})))
}

/// `PUT /{index}/_settings` with only the write block.
pub(super) async fn settings(
    State(catalog): State<Arc<Catalog>>,
    Path(name): Path<String>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>> {
    if headers.contains_key("origin") || options.is_some() {
        return Err(invalid("a settings change takes no options"));
    }
    let body = parse_json(&bytes)?;
    change(catalog, name, wanted(&body)?).await?;
    Ok(Json(json!({"acknowledged": true})))
}

impl Entry {
    /// The lock for a change of documents.
    pub(super) fn writer(&self, name: &str) -> Result<std::sync::MutexGuard<'_, ()>> {
        let guard = self.exclusive()?;
        if self.block.active() {
            return Err(refused(name));
        }
        Ok(guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_setting_has_many_spellings() {
        for (body, expected) in [
            (json!({"index.blocks.write": true}), true),
            (json!({"blocks.write": "true"}), true),
            (json!({"index": {"blocks": {"write": true}}}), true),
            (json!({"index": {"blocks.write": false}}), false),
            (
                json!({"settings": {"index": {"blocks": {"write": "false"}}}}),
                false,
            ),
            (json!({"settings": {"index.blocks.write": null}}), false),
        ] {
            assert_eq!(wanted(&body).unwrap(), expected, "{body}");
        }
        for body in [
            json!({}),
            json!(true),
            json!({"settings": {}}),
            json!({"write": true}),
            json!({"index.blocks.write": 1}),
            json!({"index.blocks.write": "yes"}),
            json!({"index.blocks.read": true}),
            json!({"index.blocks.write": true, "index.refresh_interval": "1s"}),
            json!({"index": {"blocks": {"write": true, "read": true}}}),
            json!({"index": {"settings": {"blocks.write": true}}}),
        ] {
            assert!(wanted(&body).is_err(), "{body}");
        }
    }

    #[test]
    fn the_mark_is_read_back_and_nothing_else_is_accepted_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let block = Block::open(dir.path()).unwrap();
        assert!(!block.active());
        for blocked in [true, true, false, false, true] {
            block.set(dir.path(), blocked).unwrap();
            assert_eq!(block.active(), blocked);
            assert_eq!(Block::open(dir.path()).unwrap().active(), blocked);
        }
        block.set(dir.path(), false).unwrap();
        fs::create_dir(dir.path().join(MARKER)).unwrap();
        assert!(Block::open(dir.path()).is_err());
    }
}
