//! Document counts from local reader snapshots. Aliases never add a shard.
use super::{ApiError, Catalog, Result, admission, invalid, worker};
use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};
use std::sync::Arc;

pub(super) async fn global(
    State(catalog): State<Arc<Catalog>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if headers.contains_key("origin") || !bytes.is_empty() || options.is_some_and(|s| !s.is_empty())
    {
        return Err(invalid(
            "expected local document stats without parameters or body",
        ));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    worker(slot, move |cancelled| {
        let entries = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let streams = catalog.streams.all()?;
        let mut rows =
            Vec::with_capacity(entries.len() + streams.iter().map(|s| s.len()).sum::<usize>());
        for (name, entry) in entries
            .iter()
            .chain(streams.iter().flat_map(|s| s.targets()))
        {
            if cancelled() {
                return Err(ApiError::internal());
            }
            rows.push((name, entry.read()?.index.doc_stats()));
        }
        Ok(Json(report(rows)).into_response())
    })
    .await
}

fn counts(count: u64, deleted: u64) -> Value {
    let stats = json!({"docs":{"count":count,"deleted":deleted}});
    json!({"primaries":stats,"total":stats})
}

pub(super) fn report<'a>(rows: impl IntoIterator<Item = (&'a String, (u64, u64))>) -> Value {
    let mut indices = Map::new();
    let (mut live, mut deleted) = (0, 0);
    for (name, (n, d)) in rows {
        live += n;
        deleted += d;
        indices.insert(name.clone(), counts(n, d));
    }
    let shards = indices.len();
    let all = if shards == 0 {
        json!({"primaries":{},"total":{}})
    } else {
        counts(live, deleted)
    };
    json!({"_shards":{"total":shards,"successful":shards,"failed":0},"_all":all,"indices":indices})
}
