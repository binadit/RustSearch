//! Admin answers about the one shard of every local index: its documents and
//! bytes, where a search for it goes, and the caches it does not have.
use super::{
    ApiError, Catalog, Result, ScopedGrant, admission, invalid, multi_read, valid_name, worker,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Copy, PartialEq)]
enum Ask {
    Stats,
    Shards,
    Caches,
}

pub(super) async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    scoped: Option<Extension<ScopedGrant>>,
    uri: Uri,
    body: Bytes,
) -> Result<Response> {
    if scoped.is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "answers about shards require admin".into(),
        ));
    }
    let target = path.get("index").cloned();
    if !body.is_empty() || target.as_deref().is_some_and(|name| !valid_name(name)) {
        return Err(invalid("expected at most one exact name and no body"));
    }
    let ask = match uri.path().rsplit('/').next() {
        Some("_stats") => Ask::Stats,
        Some("_search_shards") => Ask::Shards,
        Some("clear") => Ask::Caches,
        _ => return Err(ApiError::internal()),
    };
    // Which caches to clear makes no difference, because there are none.
    let mut known = vec!["query", "request", "fielddata", "file"];
    for (name, value) in &options {
        let at = known.iter().position(|known| known == name);
        match at {
            Some(at) if ask == Ask::Caches && matches!(value.as_str(), "true" | "false") => {
                known.swap_remove(at);
            }
            _ => return Err(invalid("unsupported or repeated query parameter")),
        }
    }
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    worker(slot, move |cancelled| {
        multi_read::with_readers(&catalog, target.as_deref(), |readers| {
            let count = readers.len();
            let shards = json!({"total":count,"successful":count,"failed":0});
            let mut indices = Map::new();
            let mut groups = Vec::new();
            let mut sum = (0u64, 0u64, 0u64);
            for (name, entry) in readers {
                if cancelled() {
                    return Err(ApiError::internal());
                }
                let entry = entry.read()?;
                match ask {
                    Ask::Caches => {}
                    Ask::Shards => {
                        indices.insert(name.clone(), json!({}));
                        groups.push(json!([{"state":"STARTED","primary":true,"node":"local",
                            "relocating_node":null,"shard":0,"index":name}]));
                    }
                    Ask::Stats => {
                        let (live, deleted) = entry.index.doc_stats();
                        let rows = entry.index.segment_stats(cancelled)?;
                        let bytes = rows.iter().map(|row| row.size_in_bytes).sum();
                        sum = (sum.0 + live, sum.1 + deleted, sum.2 + bytes);
                        indices.insert(name.clone(), stats(live, deleted, bytes));
                    }
                }
            }
            Ok(Json(match ask {
                Ask::Caches => json!({"_shards":shards}),
                Ask::Shards => {
                    json!({"nodes":{"local":{"name":"RustSearch"}},"indices":indices,"shards":groups})
                }
                Ask::Stats => {
                    let all = if count == 0 {
                        json!({"primaries":{},"total":{}})
                    } else {
                        stats(sum.0, sum.1, sum.2)
                    };
                    json!({"_shards":shards,"_all":all,"indices":indices})
                }
            })
            .into_response())
        })
    })
    .await
}

/// Without replicas the primary is everything.
fn stats(live: u64, deleted: u64, bytes: u64) -> Value {
    let one = json!({"docs":{"count":live,"deleted":deleted},"store":{"size_in_bytes":bytes}});
    json!({"primaries":one,"total":one})
}
