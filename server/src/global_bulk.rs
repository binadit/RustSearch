//! Admin-only multi-index bulk. Validate all targets before taking the first
//! writer lock. Each index commits independently, never as a distributed transaction.
use super::{
    ApiError, BulkItem, Catalog, Result, admission, bulk_items, bulk_result, invalid,
    parse_bulk_items, precondition, valid_name, worker,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
    time::Instant,
};

#[derive(Default)]
struct Batch {
    ids: HashSet<String>,
    positions: Vec<usize>,
    changes: Vec<BulkItem>,
}

pub(super) async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Query(options): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if headers.contains_key("origin") || headers.contains_key("x-rustsearch-import-id") {
        return Err(invalid(
            "global bulk does not support browsers or import markers",
        ));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    worker(slot, move |_| {
        catalog.mirror.require_writer()?;
        precondition(&options, true, false, false)?;
        let start = Instant::now();
        let mut batches = BTreeMap::<String, Batch>::new();
        let mut items = Vec::new();
        parse_bulk_items(&bytes, |target, item| {
            let name = target
                .filter(|name| valid_name(name))
                .ok_or_else(|| invalid("global bulk requires an explicit physical _index"))?;
            let batch = batches.entry(name.to_owned()).or_default();
            if !batch.ids.insert(item.id.clone()) {
                return Err(invalid("duplicate id in batch"));
            }
            batch.positions.push(items.len());
            batch.changes.push(item);
            items.push(Value::Null);
            Ok(())
        })?;
        drop(bytes);

        // A catalog read guard pins all entries against replacement. No alias
        // is ever followed and the global endpoint cannot create an index.
        let indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let mut targets = Vec::with_capacity(batches.len());
        for (name, batch) in batches {
            let Some(entry) = indices.get(&name) else {
                if catalog.aliases.resolve(&name)?.is_some() || catalog.is_stream(&name)? {
                    return Err(invalid("global bulk requires physical indexes"));
                }
                return Err(ApiError(
                    StatusCode::NOT_FOUND,
                    "index_not_found_exception",
                    format!("unknown index [{name}]"),
                ));
            };
            if entry.import_id.is_some() {
                return Err(invalid("use scoped bulk for an import index"));
            }
            targets.push((name, entry, batch.positions, batch.changes));
        }

        let _mark = catalog.mirror.write_guard(true)?;
        let mut errors = false;
        for (name, entry, positions, changes) in targets {
            let (failed, results) = {
                let _guard = entry.writes.lock().map_err(|_| ApiError::internal())?;
                bulk_items(entry, &name, changes, false, None)?
            };
            errors |= failed;
            for (position, result) in positions.into_iter().zip(results) {
                items[position] = result;
            }
        }
        Ok(Json(bulk_result(start, errors, items)).into_response())
    })
    .await
}
