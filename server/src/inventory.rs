//! Admin answers about the one shard of every local index: its documents and
//! bytes, where a search for it goes, and the caches it does not have.
use super::{
    ApiError, Catalog, Result, ScopedGrant, admission, cat, invalid, multi_read, valid_name, worker,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, PartialEq)]
enum Ask {
    Stats,
    Shards,
    Caches,
    Node,
    Cluster,
    Recovery,
    RecoveryTable,
    /// Shards per node, and copies that follow a primary.
    Allocation,
    Copies,
    Stores,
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
        _ if uri.path().starts_with("/_nodes/") => Ask::Node,
        _ if uri.path().starts_with("/_cat/recovery") => Ask::RecoveryTable,
        _ if uri.path().starts_with("/_cat/allocation") => Ask::Allocation,
        _ if uri.path().starts_with("/_cat/segment_replication") => Ask::Copies,
        _ if uri.path().starts_with("/_cluster/stats") => Ask::Cluster,
        Some("_recovery") => Ask::Recovery,
        Some("_shard_stores") => Ask::Stores,
        Some("_stats") => Ask::Stats,
        Some("_search_shards") => Ask::Shards,
        Some("clear") => Ask::Caches,
        _ => return Err(ApiError::internal()),
    };
    // One node, and of its statistics only those about the indexes.
    let node = path.get("node_id").map(String::as_str);
    if !matches!(
        node,
        None | Some("_local" | "local" | "_all" | "RustSearch")
    ) {
        return Err(invalid("this server only knows itself, as _local"));
    }
    if path.get("metric").is_some_and(|metric| metric != "indices") {
        return Err(invalid("only the metric indices is supported"));
    }
    let only = match path.get("index_metric").map(String::as_str) {
        None => None,
        Some("docs") => Some("docs"),
        Some("store") => Some("store"),
        _ => return Err(invalid("only the index metrics docs and store exist")),
    };
    let part = path.contains_key("metric");
    let table = match ask {
        Ask::RecoveryTable => Some(cat::Table::Recovery),
        Ask::Allocation => Some(cat::Table::Allocation),
        Ask::Copies => Some(cat::Table::Replication),
        _ => None,
    };
    let columns = match &table {
        Some(table) => table.columns(&options)?,
        None => Vec::new(),
    };
    // Which caches to clear makes no difference, because there are none.
    let mut known = vec!["query", "request", "fielddata", "file"];
    // Every shard was recovered before it could be listed.
    let mut active = false;
    for (name, value) in options.iter().filter(|_| table.is_none()) {
        match (ask, name.as_str(), value.as_str()) {
            (Ask::Recovery, "active_only", "true") => {
                active = true;
                continue;
            }
            (Ask::Recovery, "active_only", "false") => continue,
            _ => {}
        }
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
        let answer = multi_read::with_readers(&catalog, target.as_deref(), |readers| {
            let count = readers.len();
            let shards = json!({"total":count,"successful":count,"failed":0});
            let mut indices = Map::new();
            let mut groups = Vec::new();
            let mut rows = Vec::new();
            let mut sum = (0u64, 0u64, 0u64);
            for (name, entry) in readers {
                if cancelled() {
                    return Err(ApiError::internal());
                }
                let entry = entry.read()?;
                match ask {
                    // Only shards without a usable copy would be listed.
                    Ask::Caches | Ask::Stores | Ask::Allocation | Ask::Copies => {}
                    Ask::Recovery if active => {}
                    Ask::Recovery => {
                        let shard = json!({"id":0,"stage":"DONE","primary":true,
                            "target":{"id":"local","name":"RustSearch"}});
                        indices.insert(name.clone(), json!({"shards":[shard]}));
                    }
                    Ask::RecoveryTable => {
                        let mut row = Map::new();
                        for &(label, kind) in &columns {
                            let value = match kind {
                                "index" => name.as_str(),
                                "shard" => "0",
                                "stage" => "done",
                                "target_node" => "RustSearch",
                                _ => return Err(ApiError::internal()),
                            };
                            row.insert(label.to_owned(), value.into());
                        }
                        rows.push(Value::Object(row));
                    }
                    Ask::Shards => {
                        indices.insert(name.clone(), json!({}));
                        groups.push(json!([{"state":"STARTED","primary":true,"node":"local",
                            "relocating_node":null,"shard":0,"index":name}]));
                    }
                    Ask::Stats | Ask::Node | Ask::Cluster => {
                        let (live, deleted) = entry.index.doc_stats();
                        let rows = entry.index.segment_stats(cancelled)?;
                        let bytes = rows.iter().map(|row| row.size_in_bytes).sum();
                        sum = (sum.0 + live, sum.1 + deleted, sum.2 + bytes);
                        indices.insert(name.clone(), stats(live, deleted, bytes));
                    }
                }
            }
            let node = json!({"total":1,"successful":1,"failed":0});
            Ok(Json(match ask {
                Ask::Recovery => Value::Object(indices),
                Ask::RecoveryTable | Ask::Copies => Value::Array(rows),
                Ask::Allocation => {
                    let mut row = Map::new();
                    for &(label, kind) in &columns {
                        let value = match kind {
                            "shards" => count.to_string(),
                            _ => "RustSearch".to_owned(),
                        };
                        row.insert(label.to_owned(), value.into());
                    }
                    json!([row])
                }
                Ask::Stores => json!({ "indices": indices }),
                Ask::Node => {
                    let mut all = section(sum.0, sum.1, sum.2);
                    if let (Some(only), Some(parts)) = (only, all.as_object_mut()) {
                        parts.retain(|name, _| name == only);
                    }
                    json!({"_nodes":node,"cluster_name":"rustsearch-local","nodes":{"local":{
                        "timestamp":now()?,"name":"RustSearch","roles":["data"],
                        "indices":all}}})
                }
                Ask::Cluster => {
                    let mut all = section(sum.0, sum.1, sum.2);
                    all["count"] = json!(count);
                    all["shards"] = json!({"total":count,"primaries":count,"replication":0.0});
                    if let (Some(only), Some(parts)) = (only, all.as_object_mut()) {
                        parts.retain(|name, _| name == only);
                    }
                    // As for the health of the cluster: every reader is open.
                    let mut answer = json!({"_nodes":node,"cluster_name":"rustsearch-local",
                        "timestamp":now()?,"status":"green","indices":all});
                    if !part {
                        answer["nodes"] = json!({"count":{"total":1},"versions":[env!("CARGO_PKG_VERSION")]});
                    }
                    answer
                }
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
        });
        match answer {
            // As OpenSearch does: a search for an unknown name goes nowhere.
            Err(ApiError(_, "index_not_found_exception", _)) if ask == Ask::Shards => {
                Ok(Json(json!({"nodes":{},"indices":{},"shards":[]})).into_response())
            }
            answer => answer,
        }
    })
    .await
}

fn section(live: u64, deleted: u64, bytes: u64) -> Value {
    json!({"docs":{"count":live,"deleted":deleted},"store":{"size_in_bytes":bytes}})
}

/// Milliseconds since 1970.
fn now() -> Result<u64> {
    let age = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ApiError::internal())?;
    u64::try_from(age.as_millis()).map_err(|_| ApiError::internal())
}

/// Without replicas the primary is everything.
fn stats(live: u64, deleted: u64, bytes: u64) -> Value {
    let one = section(live, deleted, bytes);
    json!({"primaries":one,"total":one})
}
