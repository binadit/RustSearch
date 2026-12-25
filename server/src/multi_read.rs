//! Read a stable set of live local indexes, excluding alias duplicates.
use super::{
    ApiError, Catalog, Entry, Result, ScopedGrant, admission, invalid, query, read_set, validate,
    worker,
};
use axum::{
    Extension,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) async fn global(
    State(catalog): State<Arc<Catalog>>,
    RawQuery(options): RawQuery,
    scoped: Option<Extension<ScopedGrant>>,
    (method, uri): (Method, Uri),
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    let action = match uri.path() {
        "/_count" => "_count",
        "/_validate/query" => "_validate",
        "/_mapping" | "/_mappings" => "_mapping",
        _ => return Err(invalid("unsupported global read route")),
    };
    if scoped.is_some() || headers.contains_key("x-rustsearch-physical-read") {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "global reads require admin".into(),
        ));
    }
    if method == Method::HEAD || headers.contains_key("origin") || options.is_some() {
        return Err(invalid("unsupported global read request"));
    }
    let query = action != "_mapping";
    if !query && !bytes.is_empty() {
        return Err(invalid("mapping reads do not accept a body"));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, query).await?;
    worker(slot, move |cancelled| {
        // Keep the catalog stable through execution. Resolve live stream
        // generations once, including any unavailable slot as a hard failure.
        let indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let streams = catalog.streams.all()?;
        let targets = indices
            .iter()
            .chain(streams.iter().flat_map(|stream| stream.targets()));
        if action == "_validate" {
            return validate::query(targets, &bytes, false, cancelled);
        }
        read_set(action, targets, &bytes, cancelled)
    })
    .await
}

const MAX_BYTES: usize = 4 * 1024 * 1024;
#[derive(Serialize)]
struct Mapping {
    mappings: Value,
}

// Build only one expanded schema at a time (at most 256 fields, 16 levels).
// Include delimiters and the final brace in the shared response budget.
fn append(output: &mut Vec<u8>, name: &str, mappings: Value) -> Result<()> {
    let key = serde_json::to_string(name).map_err(|_| ApiError::internal())?;
    let row = serde_json::to_vec(&Mapping { mappings }).map_err(|_| ApiError::internal())?;
    let comma = output.len() > 1;
    if key.len() + row.len() + 2 + usize::from(comma) > MAX_BYTES - output.len() {
        return Err(invalid(
            "mapping response exceeds 4 MiB, use individual targets",
        ));
    }
    if comma {
        output.push(b',');
    }
    output.extend_from_slice(key.as_bytes());
    output.push(b':');
    output.extend_from_slice(&row);
    Ok(())
}

pub(super) fn mappings<'a>(
    targets: impl Iterator<Item = (&'a String, &'a Entry)>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Response> {
    let mut output = vec![b'{'];
    let mut sorted: Vec<_> = targets.collect();
    sorted.sort_unstable_by_key(|(name, _)| *name);
    for (target, entry) in sorted {
        if cancelled() {
            return Err(ApiError::internal());
        }
        let mut mapping = query::describe(entry.read()?.index.schema());
        if let Some(id) = &entry.import_id {
            mapping["_meta"] = json!({"rustsearch_import_id":id});
        }
        append(&mut output, target, mapping)?;
    }
    output.push(b'}');
    Ok(([(header::CONTENT_TYPE, "application/json")], output).into_response())
}

#[test]
fn response_budget_covers_separators_and_closing_brace() {
    let mut out = vec![b'{'; 2];
    append(&mut out, "a", json!({})).ok().unwrap();
    let row = out.len() - 2;
    let mut exact = vec![0; MAX_BYTES - row - 1];
    append(&mut exact, "a", json!({})).ok().unwrap();
    assert_eq!(exact.len() + 1, MAX_BYTES);
    let mut over = vec![0; MAX_BYTES - row];
    assert!(append(&mut over, "a", json!({})).is_err());
    assert_eq!(over.len(), MAX_BYTES - row);
}

pub(super) fn with_readers<T>(
    catalog: &Catalog,
    target: Option<&str>,
    read: impl FnOnce(Vec<(&String, &Entry)>) -> Result<T>,
) -> Result<T> {
    // Keep the catalog stable and hold all selected stream generations
    // until the inventory is complete. Aliases never add global rows.
    let entries = catalog.indices.read().map_err(|_| ApiError::internal())?;
    let streams = if let Some(name) = target {
        catalog.streams.get(name)?.into_iter().collect()
    } else {
        catalog.streams.all()?
    };
    let mut readers = Vec::new();
    if let Some(name) = target {
        if streams.is_empty() {
            if let Some(group) = catalog.aliases.members(name, &entries)? {
                readers.extend(group);
            } else {
                readers.push(entries.get_key_value(name).ok_or_else(|| {
                    ApiError(
                        StatusCode::NOT_FOUND,
                        "index_not_found_exception",
                        "unknown index".into(),
                    )
                })?);
            }
        }
    } else {
        readers.extend(entries.iter());
    }
    readers.extend(streams.iter().flat_map(|s| s.targets()));
    readers.sort_unstable_by_key(|row| row.0);
    read(readers)
}
