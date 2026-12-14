//! Select explicit leaf mappings from one physical index.
use super::{ApiError, Catalog, Result, admission, invalid, query, valid_name, worker};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};

const MAX_FIELDS: usize = 64;

pub(super) async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Path((name, fields)): Path<(String, String)>,
    RawQuery(options): RawQuery,
    method: Method,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if method != Method::GET
        || headers.contains_key("origin")
        || headers.contains_key("x-rustsearch-physical-read")
        || options.is_some()
        || !bytes.is_empty()
    {
        return Err(invalid("expected GET without options or body"));
    }
    if !valid_name(&name) || fields.len() > MAX_FIELDS * 129 - 1 {
        return Err(invalid("expected one physical index and 1 to 64 fields"));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    worker(slot, move |cancelled| {
        let mut names = BTreeSet::new();
        for field in fields.split(',') {
            rustsearch_core::validate_field_name(field)?;
            if names.len() == MAX_FIELDS || !names.insert(field) {
                return Err(invalid("expected at most 64 unique fields"));
            }
        }
        let mapping = {
            let indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
            let entry = indices.get(&name).ok_or_else(|| {
                ApiError(
                    StatusCode::NOT_FOUND,
                    "index_not_found_exception",
                    "unknown physical index".into(),
                )
            })?;
            query::describe(entry.read()?.index.schema())
        };
        let mut out = serde_json::Map::new();
        for field in names {
            if cancelled() {
                return Err(ApiError::internal());
            }
            if let Some((leaf, definition)) = lookup(&mapping, field) {
                out.insert(
                    field.to_owned(),
                    json!({"full_name":field,"mapping":{(leaf):definition}}),
                );
            }
        }
        Ok(Json(json!({(name):{"mappings":out}})).into_response())
    })
    .await
}

// The outer key is the full path but the inner mapping uses just the leaf.
// Exclude containers and metadata, including importer ownership markers.
fn lookup<'a, 'b>(mapping: &'a Value, path: &'b str) -> Option<(&'b str, &'a Value)> {
    let mut node = mapping;
    let mut leaf = "";
    for segment in path.split('.') {
        let branch = if node["type"] == "text" {
            "fields"
        } else {
            "properties"
        };
        node = node.get(branch)?.get(segment)?;
        leaf = segment;
    }
    (node.get("properties").is_none()).then_some((leaf, node))
}
