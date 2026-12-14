//! Administrative fan-out over ordinary local indexes only.
use super::{ApiError, Catalog, Result, invalid, parse_json, query, valid_name};
use axum::http::StatusCode;
use serde_json::{Value, json};

pub(super) fn count(
    catalog: &Catalog,
    names: &str,
    bytes: &[u8],
    scoped: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Value> {
    if scoped {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "multi-index counts require admin".into(),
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
    let (query, _) = query::parse(&body, true)?;
    // Hold the catalog read guard across preflight and execution so a delete
    // and recreate cannot replace a target. Acquire only one generation at a time.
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
    let shards = entries.len();
    let mut count = 0usize;
    for entry in entries {
        let result = entry.read()?.index.search_checked(&query, cancelled)?;
        count = count
            .checked_add(result.total)
            .ok_or_else(ApiError::internal)?;
    }
    Ok(json!({"count":count,"_shards":{"total":shards,"successful":shards,"failed":0}}))
}
