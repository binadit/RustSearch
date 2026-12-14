//! Administrative fan-out over ordinary local indexes only.
use super::{ApiError, Catalog, Result, invalid, parse_json, query, valid_name};
use axum::http::StatusCode;
use serde_json::{Value, json};

pub(super) fn run(
    catalog: &Catalog,
    names: &str,
    bytes: &[u8],
    scoped: bool,
    search: Option<std::time::Instant>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Value> {
    if scoped {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "multi-index requests require admin".into(),
        ));
    }
    let mut targets = Vec::with_capacity(16);
    for name in names.split(',') {
        if targets.len() == 16 || !valid_name(name) || targets.contains(&name) {
            return Err(invalid("expected 2 to 16 distinct physical index names"));
        }
        targets.push(name);
    }
    let body = if bytes.is_empty() {
        json!({})
    } else {
        parse_json(bytes)?
    };
    let request = match search {
        Some(_) => super::multi_search::parse(body)?,
        None => (query::parse(&body, true)?.0, 0),
    };
    // Hold the catalog read guard across preflight and execution so a delete
    // and recreate cannot replace a target.
    let indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
    let entries = targets
        .iter()
        .map(|name| {
            indices.get(*name).ok_or_else(|| {
                ApiError(
                    StatusCode::NOT_FOUND,
                    "index_not_found_exception",
                    "unknown index".into(),
                )
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let (query, keys) = request;
    if let Some(start) = search {
        return super::multi_search::page(
            targets.into_iter().zip(entries).collect(),
            query,
            keys,
            start,
            false,
            cancelled,
        );
    }
    count(entries, &query, cancelled)
}

pub(super) fn count<'a>(
    entries: impl IntoIterator<Item = &'a super::Entry>,
    query: &rustsearch_core::Search,
    cancelled: &dyn Fn() -> bool,
) -> Result<Value> {
    let mut shards = 0usize;
    let mut count = 0usize;
    for entry in entries {
        shards += 1;
        let result = entry.read()?.index.search_checked(query, cancelled)?;
        count = count
            .checked_add(result.total)
            .ok_or_else(ApiError::internal)?;
    }
    Ok(json!({"count":count,"_shards":{"total":shards,"successful":shards,"failed":0}}))
}
