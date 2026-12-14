//! Administrative fan-out over explicit indexes or every live local reader.
use super::{ApiError, Catalog, Result, invalid, parse_json, query, valid_name};
use axum::{
    Extension,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
    response::Response,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) async fn global(
    State(catalog): State<Arc<Catalog>>,
    RawQuery(options): RawQuery,
    scoped: Option<Extension<super::ScopedGrant>>,
    method: Method,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if scoped.is_some() || headers.contains_key("x-rustsearch-physical-read") {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "global count requires admin".into(),
        ));
    }
    if method == Method::HEAD || headers.contains_key("origin") || options.is_some() {
        return Err(invalid("expected GET or POST without options"));
    }
    let slot = super::admission(&catalog.slots, &catalog.waiting, true).await?;
    super::worker(slot, move |cancelled| {
        // Keep the catalog stable through execution. Resolve live stream
        // generations once, including any unavailable slot as a hard failure.
        let indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let streams = catalog.streams.all()?;
        let targets = indices
            .iter()
            .chain(streams.iter().flat_map(|stream| stream.targets()));
        super::read_set("_count", targets, &bytes, cancelled)
    })
    .await
}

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
        if cancelled() {
            return Err(ApiError::internal());
        }
        shards += 1;
        let result = entry.read()?.index.search_checked(query, cancelled)?;
        count = count
            .checked_add(result.total)
            .ok_or_else(ApiError::internal)?;
    }
    Ok(json!({"count":count,"_shards":{"total":shards,"successful":shards,"failed":0}}))
}

#[test]
fn cancel_between_readers_aborts_the_whole_count() {
    use std::cell::Cell;
    let dir = tempfile::tempdir().unwrap();
    let index = rustsearch_core::Index::create(
        dir.path(),
        std::collections::BTreeMap::from([("n".into(), rustsearch_core::FieldType::Long)]),
    )
    .unwrap();
    let entry = super::Entry::new(index, None);
    let cancelled = Cell::new(false);
    let entries = (0..3).map(|i| {
        assert!(i < 2, "reached another reader after cancellation");
        cancelled.set(i == 1);
        &entry
    });
    let query = rustsearch_core::Search {
        size: 0,
        ..Default::default()
    };
    assert!(count(entries, &query, &|| cancelled.get()).is_err());
    assert!(cancelled.get());
}
