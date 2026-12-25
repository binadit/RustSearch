//! Document counts from local reader snapshots. Aliases never add a shard.
use super::{ApiError, Catalog, Result, admission, invalid, worker};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, sync::Arc, time::SystemTime};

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

pub(super) async fn cat_count(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    let target = path.get("index").cloned();
    if headers.contains_key("origin")
        || !bytes.is_empty()
        || target.as_deref().is_some_and(|s| !super::valid_name(s))
    {
        return Err(invalid(
            "expected local CAT count with at most one exact target and no body",
        ));
    }
    let selected = super::cat::Table::Count.columns(&options)?;
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    worker(slot, move |cancelled| {
        let count = live_count(&catalog, target.as_deref(), cancelled)?.to_string();
        let (epoch, timestamp) = clock()?;
        let mut row = Map::new();
        for (key, kind) in selected {
            let value = match kind {
                "epoch" => &epoch,
                "timestamp" => &timestamp,
                _ => &count,
            };
            row.insert(key.to_owned(), Value::String(value.clone()));
        }
        Ok(Json([row]).into_response())
    })
    .await
}

/// Seconds since 1970 and the UTC time of day, as the CAT tables show them.
pub(super) fn clock() -> Result<(String, String)> {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| ApiError::internal())?
        .as_secs();
    let (hours, minutes, seconds) = (now / 3600 % 24, now / 60 % 60, now % 60);
    Ok((
        now.to_string(),
        format!("{hours:02}:{minutes:02}:{seconds:02}"),
    ))
}

fn live_count(
    catalog: &Catalog,
    target: Option<&str>,
    cancelled: &dyn Fn() -> bool,
) -> Result<u64> {
    let entries = catalog.indices.read().map_err(|_| ApiError::internal())?;
    let add = |sum: u64, entry: &super::Entry| {
        if cancelled() {
            return Err(ApiError::internal());
        }
        sum.checked_add(entry.read()?.index.num_docs())
            .ok_or_else(ApiError::internal)
    };
    if let Some(name) = target {
        if let Some(stream) = catalog.streams.get(name)? {
            return stream.targets().map(|(_, entry)| entry).try_fold(0, add);
        }
        if let Some(members) = catalog.aliases.members(name, &entries)? {
            return members.into_iter().map(|(_, entry)| entry).try_fold(0, add);
        }
        let entry = entries.get(name).ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                "index_not_found_exception",
                "unknown index".into(),
            )
        })?;
        return add(0, entry);
    }
    let streams = catalog.streams.all()?;
    let backing = streams
        .iter()
        .flat_map(|s| s.targets().map(|(_, entry)| entry));
    entries.values().chain(backing).try_fold(0, add)
}
