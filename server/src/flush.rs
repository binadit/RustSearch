//! Unix directory fences for already committed local indexes, never a new commit,
//! and explicit segment merges over the same indexes.
use super::{
    ApiError, Catalog, Entry, Result, ScopedGrant, admission, invalid, publication, valid_name,
    worker,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{collections::HashMap, sync::Arc, time::Duration};

#[derive(Clone, Copy, PartialEq)]
enum Work {
    Flush,
    Merge,
}

fn failed() -> ApiError {
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "flush_failed",
        "local directory sync failed".into(),
    )
}

fn sync_entry(entry: &Entry, cancelled: &dyn Fn() -> bool) -> Result<()> {
    // Match generation replacement lock order. Entry::writer() would retry
    // pending publication, which a flush must never silently resolve.
    let _writes = entry.writes.lock().map_err(|_| ApiError::internal())?;
    if cancelled() {
        return Err(ApiError::internal());
    }
    let generation = entry.read()?;
    entry.current_sync.require_confirmed()?;
    generation
        .index
        .flush_committed()
        .map_err(|err| match err {
            rustsearch_core::Error::WriterUnavailable => ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "writer_unavailable",
                "reopen the index and verify revisions before retrying".into(),
            ),
            _ => failed(),
        })?;
    if let Some(path) = &generation.path {
        let root = path.parent().ok_or_else(ApiError::internal)?;
        publication::sync(root).map_err(|_| failed())?;
    }
    Ok(())
}

/// Leave one segment without deleted rows. The content does not change.
fn merge_entry(entry: &Entry, cancelled: &dyn Fn() -> bool) -> Result<()> {
    let _writes = entry.writes.lock().map_err(|_| ApiError::internal())?;
    let generation = entry.read()?;
    entry.current_sync.require_confirmed()?;
    if generation
        .index
        .force_merge(Duration::from_secs(20), cancelled)?
    {
        return Ok(());
    }
    Err(ApiError(
        StatusCode::TOO_MANY_REQUESTS,
        "busy",
        "background merges are still running, retry later".into(),
    ))
}

fn execute(
    c: &Catalog,
    target: Option<&str>,
    work: Work,
    cancelled: &dyn Fn() -> bool,
) -> Result<Response> {
    let visit = match work {
        Work::Flush => sync_entry,
        Work::Merge => merge_entry,
    };
    // Keep creation, retirement, rollover and alias changes outside this pass.
    // Wait for only one entry writer at a time.
    let _creating = c.creating.try_lock().map_err(|error| match error {
        std::sync::TryLockError::Poisoned(_) => ApiError::internal(),
        std::sync::TryLockError::WouldBlock => ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "busy",
            "catalog change, flush or merge in progress".into(),
        ),
    })?;
    let indices = c.indices.read().map_err(|_| ApiError::internal())?;
    c.namespace.require_confirmed()?;
    let streams = if let Some(name) = target {
        if c.aliases.resolve(name)?.is_some() {
            return Err(invalid("expected a physical index or stream"));
        }
        let stream = c.streams.get(name)?;
        if stream.is_none() && !indices.contains_key(name) {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "index_not_found_exception",
                "unknown index".into(),
            ));
        }
        stream.into_iter().collect()
    } else {
        c.streams.all()?
    };
    let mut total = 0usize;
    for (_, entry) in indices
        .iter()
        .filter(|(name, _)| target.is_none_or(|key| key == name.as_str()))
    {
        if cancelled() {
            return Err(ApiError::internal());
        }
        visit(entry, cancelled)?;
        total += 1;
    }
    for stream in streams {
        for (_, entry) in stream.targets() {
            if cancelled() {
                return Err(ApiError::internal());
            }
            visit(entry, cancelled)?;
            total += 1;
        }
        if work == Work::Merge {
            continue;
        }
        let root = c.dir.join(format!("index-.ds-{}-000001", stream.name));
        publication::sync(&root).map_err(|_| failed())?;
    }
    if cancelled() {
        return Err(ApiError::internal());
    }
    if work == Work::Flush {
        publication::sync(&c.dir).map_err(|_| failed())?;
    }
    Ok(Json(json!({"_shards":{"total":total,"successful":total,"failed":0}})).into_response())
}

pub(super) async fn handle(
    State(c): State<Arc<Catalog>>,
    Path(params): Path<HashMap<String, String>>,
    RawQuery(options): RawQuery,
    scoped: Option<Extension<ScopedGrant>>,
    (method, uri): (Method, Uri),
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if scoped.is_some() || headers.contains_key("x-rustsearch-physical-read") {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "flush and merge require admin".into(),
        ));
    }
    let work = if uri.path().ends_with("/_forcemerge") {
        Work::Merge
    } else {
        Work::Flush
    };
    // Fewer segments than one do not exist, and other targets are refused
    // instead of quietly doing more work than was asked.
    let accepted = match options.as_deref() {
        None => true,
        Some(text) => work == Work::Merge && text == "max_num_segments=1",
    };
    let target = params.get("index").cloned();
    if target.as_deref().is_some_and(|name| !valid_name(name))
        || method == Method::HEAD
        || headers.contains_key("origin")
        || !accepted
        || !bytes.is_empty()
    {
        return Err(invalid(
            "expected exact names and no body or options, except max_num_segments=1 on a merge",
        ));
    }
    c.mirror.require_writer()?;
    if work == Work::Flush && !cfg!(unix) {
        return Err(ApiError(
            StatusCode::NOT_IMPLEMENTED,
            "unsupported_operation",
            "directory flush requires Unix".into(),
        ));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    worker(slot, move |cancelled| {
        execute(&c, target.as_deref(), work, cancelled)
    })
    .await
}
