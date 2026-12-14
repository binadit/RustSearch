//! Reload committed local readers without triggering a write or snapshot.
use super::{ApiError, Catalog, Entry, Result, admission, invalid, worker};
use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, Method},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::sync::Arc;

pub(super) fn reload(entry: &Entry, cancelled: &dyn Fn() -> bool) -> Result<()> {
    // Match the single-index lock order so a dynamic mapping replacement
    // cannot change the active reader between selection and reload.
    let _writes = entry.writes.lock().map_err(|_| ApiError::internal())?;
    if cancelled() {
        return Err(ApiError::internal());
    }
    entry.read()?.index.refresh()?;
    Ok(())
}

pub(super) async fn global(
    State(c): State<Arc<Catalog>>,
    RawQuery(options): RawQuery,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    if method == Method::HEAD
        || headers.contains_key("origin")
        || !body.is_empty()
        || options.is_some()
    {
        return Err(invalid("expected GET or POST without options or body"));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    worker(slot, move |cancelled| {
        // Keep the catalog stable through the pass. Hold at most one writer
        // lock at a time. Aliases never add a second copy of a physical reader.
        let indexes = c.indices.read().map_err(|_| ApiError::internal())?;
        let streams = c.streams.all()?;
        let backings = streams
            .iter()
            .flat_map(|s| s.targets().map(|(_, entry)| entry));
        let mut count = 0usize;
        for entry in indexes.values().chain(backings) {
            if cancelled() {
                return Err(ApiError::internal());
            }
            reload(entry, cancelled)?;
            count += 1;
        }
        Ok(Json(json!({"_shards":{"total":count,"successful":count,"failed":0}})).into_response())
    })
    .await
}
