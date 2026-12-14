//! Read-only local inventory. "Green" describes the open readers on this process,
//! not write health, disk integrity, replication or consensus across machines.
use super::{ApiError, Catalog, Result, admission, invalid};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{StatusCode, Uri, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{collections::HashMap, net::IpAddr, sync::Arc};

pub(super) fn routes() -> Router<Arc<Catalog>> {
    Router::new()
        .route(
            "/_dashboard",
            get(|| async { asset("text/html", include_str!("dashboard.html")) }),
        )
        .route(
            "/_dashboard/app.css",
            get(|| async { asset("text/css", include_str!("dashboard.css")) }),
        )
        .route(
            "/_dashboard/app.js",
            get(|| async { asset("text/javascript", include_str!("dashboard.js")) }),
        )
        .route("/_cluster/health", get(inventory))
        .route(
            "/_cat/indices",
            get(indices).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_cat/indices/{index}",
            get(indices).layer(DefaultBodyLimit::max(1024)),
        )
        .route("/_nodes", get(inventory))
        .route("/_nodes/_local", get(inventory))
        .route_layer(middleware::from_fn(local))
}

fn asset(kind: &'static str, text: &'static str) -> Response {
    (
        [(header::CONTENT_TYPE, format!("{kind}; charset=utf-8"))],
        text,
    )
        .into_response()
}

// Keep the embedded Router local even without the CLI's listener middleware.
async fn local(req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    if headers.contains_key(header::HOST) {
        let Some(authority) = host.and_then(|s| s.parse::<Authority>().ok()) else {
            return StatusCode::FORBIDDEN.into_response();
        };
        let name = authority.host().trim_matches(['[', ']']);
        if authority.as_str().contains('@')
            || !(name == "localhost" || name.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()))
        {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    for origin in headers.get_all(header::ORIGIN) {
        let Some(origin) = origin.to_str().ok().and_then(|s| s.strip_prefix("http://")) else {
            return StatusCode::FORBIDDEN.into_response();
        };
        if Some(origin) != host {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let mut res = next.run(req).await;
    for (name, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-frame-options", "DENY"),
        ("x-content-type-options", "nosniff"),
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
    ] {
        res.headers_mut()
            .insert(name, axum::http::HeaderValue::from_static(value));
    }
    res
}

async fn inventory(
    State(catalog): State<Arc<Catalog>>,
    uri: Uri,
    Query(options): Query<Vec<(String, String)>>,
) -> Result<Json<Value>> {
    if !options.is_empty() {
        return Err(invalid("unsupported inventory parameter"));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let entries = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let streams = catalog.streams.all()?;
        let mut total = 0;
        for entry in entries.values().chain(
            streams
                .iter()
                .flat_map(|s| s.targets().map(|(_, entry)| entry)),
        ) {
            total += entry.read()?.index.num_docs();
        }
        let count = entries.len() + streams.iter().map(|s| s.len()).sum::<usize>();
        drop(entries);
        let value = if uri.path() == "/_cluster/health" {
            json!({"cluster_name":"rustsearch-local","scope":"local_readers","status":"green",
                "number_of_nodes":1,"number_of_data_nodes":1,"number_of_indices":count,
                "timed_out":false})
        } else {
            json!({"cluster_name":"rustsearch-local","_nodes":{"total":1,"successful":1,"failed":0},
                "nodes":{"local":{"name":"RustSearch","version":env!("CARGO_PKG_VERSION"),
                    "roles":["data"],"indices":{"count":count,"docs":{"count":total}}}}})
        };
        Ok(Json(value))
    })
    .await
    .map_err(|_| ApiError::internal())?
}

async fn indices(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<Vec<(String, String)>>,
    body: Bytes,
) -> Result<Response> {
    let target = path.get("index").cloned();
    if !body.is_empty() || target.as_deref().is_some_and(|s| !super::valid_name(s)) {
        return Err(invalid(
            "expected at most one exact inventory target and no body",
        ));
    }
    let columns = super::cat::Table::Indices.columns(&options)?;
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    super::worker(slot, move |cancelled| {
        // Keep the catalog stable and hold all selected stream generations
        // until every count has been collected. Aliases never add global rows.
        let entries = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let streams = if let Some(name) = &target {
            catalog.streams.get(name)?.into_iter().collect()
        } else {
            catalog.streams.all()?
        };
        let mut readers = Vec::new();
        if let Some(name) = target {
            if streams.is_empty() {
                if let Some(group) = catalog.aliases.members(&name, &entries)? {
                    readers.extend(group);
                } else {
                    readers.push(entries.get_key_value(&name).ok_or_else(|| {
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
        let mut rows = Vec::with_capacity(readers.len());
        for (name, entry) in readers {
            if cancelled() {
                return Err(ApiError::internal());
            }
            let count = entry.read()?.index.num_docs().to_string();
            let mut row = serde_json::Map::new();
            for &(label, kind) in &columns {
                let value = match kind {
                    "index" => name.as_str(),
                    "docs.count" => count.as_str(),
                    "status" => "open",
                    "health" => "green",
                    _ => return Err(ApiError::internal()),
                };
                row.insert(label.to_owned(), Value::String(value.to_owned()));
            }
            rows.push(row);
        }
        Ok(Json(rows).into_response())
    })
    .await
}
