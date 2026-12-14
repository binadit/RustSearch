//! Synchronous local reindex. The destination must be new. No remote sources,
//! scripts, partial copies, background tasks or writes to the original index.
use super::{
    ApiError, Catalog, Entry, Result, admission, invalid, new_generation, parse_json, publish,
    query, sync_directory, valid_name,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use rustsearch_core::{Error, Index};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{Arc, TryLockError},
    time::Instant,
};
use tokio::sync::oneshot;

const MAX_DOCUMENTS: u64 = 100_000;
const MAX_BYTES: usize = 256 * 1024 * 1024;
const BATCH_BYTES: usize = 4 * 1024 * 1024;
const BATCH_DOCUMENTS: usize = 512;

pub(super) async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Query(options): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>> {
    if headers.contains_key("origin") || bytes.len() > 16 * 1024 {
        return Err(invalid(
            "expected a local reindex request of at most 16 KiB",
        ));
    }
    let (mut refresh, mut wait) = (false, false);
    for (key, value) in options {
        match (key.as_str(), value.as_str()) {
            ("refresh", "true" | "false") if !refresh => refresh = true,
            ("wait_for_completion", "true") if !wait => wait = true,
            _ => {
                return Err(invalid(
                    "only synchronous local reindex with optional refresh is supported",
                ));
            }
        }
    }
    let body = parse_json(&bytes)?;
    query::object(&body, &["source", "dest"])?;
    let source = index_name(&body["source"])?;
    let dest = index_name(&body["dest"])?;
    if source == dest {
        return Err(invalid("source and destination must differ"));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    let (sender, receiver) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let result = run(&catalog, &source, &dest, || sender.is_closed());
        let _ = sender.send(result);
    });
    receiver.await.map_err(|_| ApiError::internal())?
}

fn index_name(spec: &Value) -> Result<String> {
    query::object(spec, &["index"])?;
    let name = query::string(&spec["index"])?;
    if !valid_name(name) {
        return Err(invalid("expected one local index name"));
    }
    Ok(name.into())
}

fn existing() -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        "resource_already_exists_exception",
        "destination index already exists".into(),
    )
}

fn run(
    catalog: &Catalog,
    source: &str,
    dest: &str,
    cancelled: impl Fn() -> bool,
) -> Result<Json<Value>> {
    let start = Instant::now();
    let _mark = catalog.mirror.write_guard(true)?;
    // Avoid accumulating blocked copies when another creator owns the namespace.
    let _creation = catalog.creating.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "busy",
            "index creation already in progress".into(),
        ),
        TryLockError::Poisoned(_) => ApiError::internal(),
    })?;
    let path = catalog.dir.join(format!("index-{dest}"));
    let indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
    if indices.contains_key(dest)
        || catalog.aliases.resolve(dest)?.is_some()
        || catalog.is_stream(dest)?
        || path.symlink_metadata().is_ok()
    {
        return Err(existing());
    }
    if catalog.is_stream(source)? {
        return Err(invalid("reindex requires a physical source index"));
    }
    // A data stream template reserves its namespace. Reindex still copies
    // the source schema unchanged for ordinary destinations.
    catalog.templates.resolve(dest)?;
    if catalog.capacity(indices.len())? >= 32 {
        return Err(invalid("this server supports up to 32 open indexes"));
    }
    let entry = indices.get(source).ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "index_not_found_exception",
            "unknown source index".into(),
        )
    })?;
    let active = entry.read()?;
    if active.index.num_docs() > MAX_DOCUMENTS {
        return Err(invalid("reindex supports at most 100000 documents"));
    }
    let staging = tempfile::Builder::new()
        .prefix(".reindex-")
        .tempdir_in(&catalog.dir)?;
    let dynamic = active.path.is_some();
    let generation = dynamic
        .then(|| new_generation(staging.path()))
        .transpose()?;
    let target = generation.as_ref().map_or(staging.path(), |dir| dir.path());
    let schema = active.index.schema().clone();
    let (total, batches) = copy(&active.index, target, &cancelled)?;
    drop(active);
    drop(indices);
    if let Some(dir) = generation {
        publish(dir)?;
    }
    sync_directory(staging.path())?;
    // Verify the exact on-disk layout through the restart path before rename.
    {
        let staged = Entry::open(staging.path())?;
        let read = staged.read()?;
        if read.index.num_docs() != total
            || read.index.schema() != &schema
            || read.path.is_some() != dynamic
        {
            return Err(ApiError::internal());
        }
    }
    let mut indices = catalog.indices.write().map_err(|_| ApiError::internal())?;
    if cancelled() {
        return Err(invalid("reindex cancelled"));
    }
    if indices.contains_key(dest) || path.symlink_metadata().is_ok() {
        return Err(existing());
    }
    fs::rename(staging.path(), &path)?;
    let opened = match Entry::open(&path) {
        Ok(entry) => entry,
        Err(error) => {
            fs::rename(&path, staging.path())?;
            return Err(error);
        }
    };
    indices.insert(dest.into(), opened);
    confirm_publication(sync_directory(&catalog.dir))?;
    Ok(Json(json!({
        "took":start.elapsed().as_millis(),"timed_out":false,"total":total,"created":total,
        "updated":0,"deleted":0,"batches":batches,"version_conflicts":0,"noops":0,
        "retries":{"bulk":0,"search":0},"throttled_millis":0,"requests_per_second":-1,
        "throttled_until_millis":0,"failures":[]
    })))
}

fn confirm_publication(synced: std::io::Result<()>) -> Result<()> {
    synced.map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "publication_uncertain",
            "destination visible but directory sync failed, verify before retrying".into(),
        )
    })
}

#[test]
fn sync_error_cannot_acknowledge_durable_publication() {
    assert!(confirm_publication(Err(std::io::Error::other("sync failed"))).is_err());
    assert!(confirm_publication(Ok(())).is_ok());
}

// visit_documents pins one committed reader, even if writes continue. A new
// Index issues independent revisions, unlike an in-place schema rebuild.
fn copy(source: &Index, path: &Path, cancelled: &impl Fn() -> bool) -> Result<(u64, usize)> {
    let target = Index::create(path, source.schema().clone())?;
    let (mut total, mut batches, mut bytes, mut used) = (0, 0, 0, 0);
    let mut batch = Vec::new();
    source.visit_documents(|id, doc| {
        if cancelled() {
            return Err(Error::Invalid("reindex cancelled".into()));
        }
        let size = id.len() + serde_json::to_vec(&doc).map_err(|_| Error::Corrupt)?.len();
        total += 1;
        bytes += size;
        if total > MAX_DOCUMENTS || bytes > MAX_BYTES {
            return Err(Error::Invalid(
                "reindex exceeds 100000 documents or 256 MiB".into(),
            ));
        }
        if !batch.is_empty() && (batch.len() >= BATCH_DOCUMENTS || used + size > BATCH_BYTES) {
            target.bulk(std::mem::take(&mut batch))?;
            batches += 1;
            used = 0;
        }
        used += size;
        batch.push((id, Some(doc)));
        Ok(())
    })?;
    if !batch.is_empty() {
        target.bulk(batch)?;
        batches += 1;
    }
    Ok((total, batches))
}
