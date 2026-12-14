//! Admin inventory of visible segments only. No claims about background commits.
use super::{
    ApiError, Catalog, Result, ScopedGrant, admission, invalid, multi_read, valid_name, worker,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

#[derive(Serialize)]
struct Report<'a> {
    _shards: Totals,
    indices: BTreeMap<&'a str, Index>,
}
#[derive(Serialize)]
struct Totals {
    total: usize,
    successful: usize,
    failed: usize,
}
#[derive(Serialize)]
struct Index {
    shards: BTreeMap<&'static str, [Shard; 1]>,
}
#[derive(Serialize)]
struct Shard {
    num_search_segments: usize,
    segments: BTreeMap<String, Segment>,
}
#[derive(Serialize)]
struct Segment {
    num_docs: u32,
    deleted_docs: u32,
    size_in_bytes: u64,
    search: bool,
}

pub(super) async fn handle(
    State(c): State<Arc<Catalog>>,
    Path(mut params): Path<HashMap<String, String>>,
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
            "segment inventory requires admin".into(),
        ));
    }
    let target = params.remove("index");
    if target.as_deref().is_some_and(|name| !valid_name(name))
        || method != Method::GET
        || headers.contains_key("origin")
        || options.is_some()
        || !bytes.is_empty()
    {
        return Err(invalid(
            "expected GET with no body or options and exact names",
        ));
    }
    let slot = admission(&c.slots, &c.waiting, false).await?;
    worker(slot, move |cancelled| {
        multi_read::with_readers(&c, target.as_deref(), |readers| {
            // At most 32 readers x 128 rows. Each row has a 32-byte ID and fixed-size counters.
            let total = readers.len();
            let mut indices = BTreeMap::new();
            for (name, entry) in readers {
                if cancelled() {
                    return Err(ApiError::internal());
                }
                let rows = entry.read()?.index.segment_stats(cancelled)?;
                let mut segments = BTreeMap::new();
                for row in rows {
                    let item = Segment {
                        num_docs: row.num_docs,
                        deleted_docs: row.deleted_docs,
                        size_in_bytes: row.size_in_bytes,
                        search: true,
                    };
                    if segments.insert(row.id, item).is_some() {
                        return Err(ApiError::internal());
                    }
                }
                let shard = Shard {
                    num_search_segments: segments.len(),
                    segments,
                };
                let index = Index {
                    shards: BTreeMap::from([("0", [shard])]),
                };
                if indices.insert(name.as_str(), index).is_some() {
                    return Err(ApiError::internal());
                }
            }
            if cancelled() {
                return Err(ApiError::internal());
            }
            Ok(Json(Report {
                _shards: Totals {
                    total,
                    successful: total,
                    failed: 0,
                },
                indices,
            })
            .into_response())
        })
    })
    .await
}
