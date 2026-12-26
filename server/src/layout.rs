//! Admin tables of shards and searchable segments, one row each. Every
//! index of this server is one shard without replicas.
use super::{
    ApiError, Catalog, Result, ScopedGrant, admission, cat, invalid, multi_read, stats, valid_name,
    worker,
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

pub(super) async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(mut options): Query<Vec<(String, String)>>,
    scoped: Option<Extension<ScopedGrant>>,
    uri: Uri,
    body: Bytes,
) -> Result<Response> {
    if scoped.is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "shard and segment tables require admin".into(),
        ));
    }
    let target = path.get("index").cloned();
    if !body.is_empty() || target.as_deref().is_some_and(|name| !valid_name(name)) {
        return Err(invalid("expected at most one exact name and no body"));
    }
    let segments = uri.path().starts_with("/_cat/segments");
    // Plain byte counts on request, as numbers to calculate with.
    let plain = segments
        && options
            .iter()
            .any(|(key, value)| key == "bytes" && value == "b");
    if plain {
        let before = options.len();
        options.retain(|(key, _)| key != "bytes");
        if options.len() + 1 != before {
            return Err(invalid("unsupported or repeated CAT parameter"));
        }
    }
    let table = if segments {
        cat::Table::Segments
    } else {
        cat::Table::Shards
    };
    let columns = table.columns(&options)?;
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    worker(slot, move |cancelled| {
        multi_read::with_readers(&catalog, target.as_deref(), |readers| {
            let mut rows = Vec::new();
            let mut push = |name: &str, values: &[(&str, String)]| -> Result<()> {
                let mut row = Map::new();
                for &(label, kind) in &columns {
                    let value = match kind {
                        "index" => name,
                        "shard" => "0",
                        "prirep" => "p",
                        "state" => "STARTED",
                        "node" => "RustSearch",
                        "searchable" => "true",
                        _ => values
                            .iter()
                            .find(|(key, _)| *key == kind)
                            .map(|(_, value)| value.as_str())
                            .ok_or_else(ApiError::internal)?,
                    };
                    row.insert(label.to_owned(), Value::from(value));
                }
                rows.push(row);
                Ok(())
            };
            for (name, entry) in readers {
                if cancelled() {
                    return Err(ApiError::internal());
                }
                let entry = entry.read()?;
                if !segments {
                    push(name, &[("docs", entry.index.num_docs().to_string())])?;
                    continue;
                }
                for segment in entry.index.segment_stats(cancelled)? {
                    let size = if plain {
                        segment.size_in_bytes.to_string()
                    } else {
                        human(segment.size_in_bytes)
                    };
                    push(
                        name,
                        &[
                            ("segment", segment.id),
                            ("docs.count", segment.num_docs.to_string()),
                            ("docs.deleted", segment.deleted_docs.to_string()),
                            ("size", size),
                        ],
                    )?;
                }
            }
            Ok(Json(rows).into_response())
        })
    })
    .await
}

/// One row for this server. A reader that cannot be used fails the request.
pub(super) async fn health(
    State(catalog): State<Arc<Catalog>>,
    Query(options): Query<Vec<(String, String)>>,
    scoped: Option<Extension<ScopedGrant>>,
    body: Bytes,
) -> Result<Response> {
    if scoped.is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "the health table requires admin".into(),
        ));
    }
    if !body.is_empty() {
        return Err(invalid("expected no body"));
    }
    let columns = cat::Table::Health.columns(&options)?;
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    worker(slot, move |_| {
        multi_read::with_readers(&catalog, None, |readers| {
            for (_, entry) in &readers {
                drop(entry.read()?);
            }
            let count = readers.len().to_string();
            let (epoch, timestamp) = stats::clock()?;
            let mut row = Map::new();
            for &(label, kind) in &columns {
                let value = match kind {
                    "epoch" => epoch.as_str(),
                    "timestamp" => timestamp.as_str(),
                    "cluster" => "rustsearch-local",
                    "status" => "green",
                    "node.total" | "node.data" => "1",
                    "shards" | "pri" => count.as_str(),
                    "relo" | "init" | "unassign" => "0",
                    "active_shards_percent" => "100.0%",
                    _ => return Err(ApiError::internal()),
                };
                row.insert(label.to_owned(), Value::from(value));
            }
            Ok(Json([row]).into_response())
        })
    })
    .await
}

/// Tables about this server that need no index: itself, and what it never
/// has, plugins and queued tasks.
pub(super) async fn server(
    Query(options): Query<Vec<(String, String)>>,
    scoped: Option<Extension<ScopedGrant>>,
    uri: Uri,
    body: Bytes,
) -> Result<Json<Value>> {
    if scoped.is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "tables about the server require admin".into(),
        ));
    }
    if !body.is_empty() {
        return Err(invalid("expected no body"));
    }
    let (table, present) = match uri.path() {
        "/_cat/nodes" => (cat::Table::Nodes, true),
        "/_cat/cluster_manager" | "/_cat/master" => (cat::Table::Manager, true),
        "/_cat/plugins" => (cat::Table::Plugins, false),
        "/_cat/pending_tasks" => (cat::Table::Pending, false),
        "/_cat/nodeattrs" => (cat::Table::Attributes, false),
        // Sorting and grouping read columns on disk, never a cache in memory.
        path if path.starts_with("/_cat/fielddata") => (cat::Table::Fielddata, false),
        path => {
            if !options.is_empty() {
                return Err(invalid("cluster settings and tasks take no options"));
            }
            return match path {
                // Nothing can be set for the whole server at run time.
                "/_cluster/settings" => Ok(Json(json!({"persistent":{},"transient":{}}))),
                "/_remote/info" => Ok(Json(json!({}))),
                "/_cluster/pending_tasks" => Ok(Json(json!({"tasks":[]}))),
                _ => Err(ApiError::internal()),
            };
        }
    };
    let columns = table.columns(&options)?;
    let mut rows = Vec::new();
    if present {
        let mut row = Map::new();
        for (label, kind) in columns {
            let value = match kind {
                "id" => "local",
                "name" | "node" => "RustSearch",
                "node.role" => "dim",
                "node.roles" => "cluster_manager,data,ingest",
                "cluster_manager" => "*",
                "version" => env!("CARGO_PKG_VERSION"),
                _ => return Err(ApiError::internal()),
            };
            row.insert(label.to_owned(), Value::from(value));
        }
        rows.push(Value::Object(row));
    }
    Ok(Json(Value::Array(rows)))
}

/// One decimal, cut off instead of rounded, and none when it is zero.
fn human(bytes: u64) -> String {
    let (mut unit, mut scale) = ("b", 1u64);
    for (name, size) in [
        ("kb", 1 << 10),
        ("mb", 1 << 20),
        ("gb", 1 << 30),
        ("tb", 1 << 40),
    ] {
        if bytes >= size {
            (unit, scale) = (name, size);
        }
    }
    let tenths = u128::from(bytes) * 10 / u128::from(scale);
    match tenths % 10 {
        0 => format!("{}{unit}", tenths / 10),
        rest => format!("{}.{rest}{unit}", tenths / 10),
    }
}

#[cfg(test)]
mod tests {
    use super::human;
    #[test]
    fn sizes_are_cut_to_one_decimal() {
        for (bytes, text) in [
            (0, "0b"),
            (1023, "1023b"),
            (1024, "1kb"),
            (3958, "3.8kb"),
            (1048575, "1023.9kb"),
            (1048576, "1mb"),
            (5 << 30, "5gb"),
            (u64::MAX, "16777215.9tb"),
        ] {
            assert_eq!(human(bytes), text);
        }
    }
}
