//! Read-only local inventory. "Green" describes the open readers on this process,
//! not write health, disk integrity, replication or consensus across machines.
use super::{ApiError, Catalog, Result, admission, invalid};
use axum::{
    Json, Router,
    extract::{Query, Request, State},
    http::{StatusCode, Uri, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{net::IpAddr, sync::Arc};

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
        .route("/_cat/indices", get(inventory))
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
    let cat = uri.path() == "/_cat/indices";
    if !options.is_empty()
        && !(cat && options.len() == 1 && options[0].0 == "format" && options[0].1 == "json")
    {
        return Err(invalid("unsupported inventory parameter"));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let entries = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let streams = catalog.streams.all()?;
        let mut rows = Vec::new();
        let mut total = 0;
        for (name, entry) in entries
            .iter()
            .chain(streams.iter().flat_map(|s| s.targets()))
        {
            let count = entry.read()?.index.num_docs();
            total += count;
            if cat {
                rows.push((name, count));
            }
        }
        let count = entries.len() + streams.iter().map(|s| s.len()).sum::<usize>();
        if cat {
            rows.sort_unstable_by_key(|row| row.0);
            return Ok(Json(Value::Array(
                rows.into_iter()
                    .map(|(name, n)| {
                        json!({
                            "index":name,"docs.count":n.to_string(),"status":"open","health":"green"
                        })
                    })
                    .collect(),
            )));
        }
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
