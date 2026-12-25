//! Multi-get reads. The global route requires admin access when CLI auth is enabled.
use super::{
    ApiError, Catalog, Result, admission, invalid, parse_json, query, valid_name, with_revision,
};
use axum::{
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use rustsearch_core::{Index, validate_id};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    sync::Arc,
};

pub(super) async fn handle(
    State(catalog): State<Arc<Catalog>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if headers.contains_key("origin") || options.is_some_and(|s| !s.is_empty()) {
        return Err(invalid("expected a local multi-get without parameters"));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    super::worker(slot, move |cancelled| global(&catalog, &bytes, cancelled)).await
}

fn global(catalog: &Catalog, bytes: &[u8], cancelled: impl Fn() -> bool) -> Result<Response> {
    let body = parse_json(bytes)?;
    let docs = items(&body, "docs")?;
    let mut keys = Vec::with_capacity(docs.len());
    for doc in docs {
        query::object(doc, &["_index", "_id"])?;
        let name = query::string(&doc["_index"])?;
        if !valid_name(name) {
            return Err(invalid("invalid index name"));
        }
        let id = query::string(&doc["_id"])?;
        validate_id(id)?;
        keys.push((name, id));
    }

    // Lock indices before aliases and release the alias map before document I/O.
    let indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
    let aliases = catalog.aliases.read()?;
    for (name, _) in &mut keys {
        if let Some(target) = aliases.single(name)? {
            *name = indices
                .get_key_value(target)
                .ok_or_else(ApiError::internal)?
                .0;
        }
    }
    drop(aliases);
    collect(keys.into_iter().map(|(name, id)| {
        if cancelled() {
            return Err(ApiError::internal());
        }
        match indices.get(name) {
            Some(entry) => document(&entry.read()?.index, name, id),
            None => missing(catalog, name, Some(id)),
        }
    }))
}

/// The row for a document whose index does not exist or is closed.
pub(super) fn missing(catalog: &Catalog, name: &str, id: Option<&str>) -> Result<Value> {
    let closed = catalog.closed.contains(name)?;
    let (kind, reason) = if closed {
        ("index_closed_exception", "closed".to_owned())
    } else {
        (
            "index_not_found_exception",
            format!("no such index [{name}]"),
        )
    };
    let mut row = json!({
        "_index": name,
        "error": {
            "type": kind,
            "reason": reason,
            "index": name
        }
    });
    if let Some(id) = id {
        row["_id"] = json!(id);
    }
    Ok(row)
}

pub(super) fn multi_get(index: &Index, name: &str, bytes: &[u8]) -> Result<Response> {
    rows(bytes, |id| document(index, name, id))
}

/// One row per requested ID, in the order of the request.
pub(super) fn rows(bytes: &[u8], read: impl Fn(&str) -> Result<Value>) -> Result<Response> {
    let body = parse_json(bytes)?;
    collect(
        items(&body, "ids")?
            .iter()
            .map(|id| read(query::string(id)?)),
    )
}

fn items<'a>(body: &'a Value, key: &str) -> Result<&'a [Value]> {
    query::object(body, &[key])?;
    body[key]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= 256)
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(&format!("expected 1 to 256 {key}")))
}

fn document(index: &Index, name: &str, id: &str) -> Result<Value> {
    Ok(match index.get_revision(id)? {
        Some((source, revision, version)) => {
            let mut row = json!({"_index":name,"_id":id,"_version":version,"found":true});
            row["_source"] = source;
            with_revision(row, revision)
        }
        None => json!({"_index":name,"_id":id,"found":false}),
    })
}

// Limit serialization itself, including escape sequences and the final ]}.
struct Buffer(Vec<u8>);
impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0.len() + bytes.len() + 2 > 16 * 1024 * 1024 {
            return Err(io::Error::other("response too large"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn collect(rows: impl Iterator<Item = Result<Value>>) -> Result<Response> {
    let mut buffer = Buffer(br#"{"docs":["#.to_vec());
    for (i, row) in rows.enumerate() {
        if i != 0 {
            buffer.0.push(b',');
        }
        serde_json::to_writer(&mut buffer, &row?)
            .map_err(|_| invalid("response exceeds 16 MiB, use fewer IDs"))?;
    }
    buffer.0.extend_from_slice(b"]}");
    Ok(([(header::CONTENT_TYPE, "application/json")], buffer.0).into_response())
}
