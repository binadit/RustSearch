//! Tell which indexes, aliases and data streams a list of names stands for.
use super::{ApiError, Catalog, Result, ScopedGrant, admission, field_caps::glob, invalid, worker};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

/// Names and patterns with `*`. An exclusion is refused, not ignored.
fn parse(list: &str) -> Result<Vec<String>> {
    let names: Vec<String> = list
        .split(',')
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    let plain = |name: &String| {
        name.len() <= 128
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.*".contains(&c))
    };
    if names.is_empty() || names.len() > 64 || !names.iter().all(plain) {
        return Err(invalid(
            "expected 1 to 64 index names or patterns with * and no exclusions",
        ));
    }
    Ok(names)
}

/// A pattern finds the hidden index behind a stream only when it starts
/// with a dot as well.
fn selected(patterns: &[String], name: &str, hidden: bool) -> bool {
    patterns.iter().any(|pattern| {
        if pattern.contains('*') {
            (!hidden || pattern.starts_with('.')) && glob(pattern, name)
        } else {
            pattern == name
        }
    })
}

pub(super) async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Path(list): Path<String>,
    RawQuery(options): RawQuery,
    scoped: Option<Extension<ScopedGrant>>,
    method: Method,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if scoped.is_some() || headers.contains_key("x-rustsearch-physical-read") {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "resolving names requires admin".into(),
        ));
    }
    if method == Method::HEAD
        || headers.contains_key("origin")
        || options.is_some()
        || !bytes.is_empty()
    {
        return Err(invalid("resolving names takes no options and no body"));
    }
    let patterns = parse(&list)?;
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    worker(slot, move |_cancelled| {
        // The same lock order as every other reader of all three maps.
        let physical = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let bindings = catalog.aliases.read()?;
        let streams = catalog.streams.all()?;
        let mut indices: BTreeMap<&str, Value> = BTreeMap::new();
        for name in physical.keys().filter(|n| selected(&patterns, n, false)) {
            let mut row = json!({"name": name, "attributes": ["open"]});
            let aliases: Vec<&str> = bindings
                .each()
                .filter(|(_, targets)| targets.contains(name))
                .map(|(alias, _)| alias.as_str())
                .collect();
            if !aliases.is_empty() {
                row["aliases"] = json!(aliases);
            }
            indices.insert(name, row);
        }
        // None of these has an alias.
        let closed = catalog.closed.names()?;
        for name in closed.iter().filter(|n| selected(&patterns, n, false)) {
            indices.insert(name, json!({"name": name, "attributes": ["closed"]}));
        }
        let mut found: BTreeMap<&str, Value> = BTreeMap::new();
        for stream in &streams {
            let backing: Vec<&str> = stream.targets().map(|(name, _)| name.as_str()).collect();
            for name in backing.iter().filter(|n| selected(&patterns, n, true)) {
                indices.insert(
                    name,
                    json!({"name": name, "attributes": ["hidden", "open"], "data_stream": stream.name}),
                );
            }
            if selected(&patterns, &stream.name, false) {
                found.insert(
                    &stream.name,
                    json!({"name": stream.name, "backing_indices": backing, "timestamp_field": "@timestamp"}),
                );
            }
        }
        let aliases: Vec<Value> = bindings
            .each()
            .filter(|(alias, _)| selected(&patterns, alias, false))
            .map(|(alias, targets)| json!({"name": alias, "indices": targets}))
            .collect();
        Ok(Json(json!({
            "indices": indices.into_values().collect::<Vec<_>>(),
            "aliases": aliases,
            "data_streams": found.into_values().collect::<Vec<_>>(),
        }))
        .into_response())
    })
    .await
}
