//! The indexed terms of one stored or supplied document.
use super::{ApiError, Catalog, Result, admission, invalid, parse_json, query, valid_name};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use rustsearch_core::{TermVectorOptions, validate_id};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Instant};

const FLAGS: [&str; 5] = [
    "positions",
    "offsets",
    "payloads",
    "field_statistics",
    "term_statistics",
];

/// Options come from the URL or the body, each at most once.
fn options(
    url: &[(String, String)],
    body: &mut serde_json::Map<String, Value>,
) -> Result<(Vec<String>, TermVectorOptions)> {
    let mut given: BTreeMap<&str, Value> = BTreeMap::new();
    for (key, text) in url {
        let value = match text.as_str() {
            _ if key == "fields" => json!(text.split(',').collect::<Vec<_>>()),
            "" | "true" => json!(true),
            "false" => json!(false),
            _ => return Err(invalid("expected true or false")),
        };
        if given.insert(key, value).is_some() {
            return Err(invalid("an option is given twice"));
        }
    }
    for key in FLAGS.into_iter().chain(["fields"]) {
        if let Some(value) = body.remove(key)
            && given.insert(key, value).is_some()
        {
            return Err(invalid("an option is given twice"));
        }
    }
    let fields = given
        .remove("fields")
        .as_ref()
        .and_then(Value::as_array)
        .filter(|fields| (1..=16).contains(&fields.len()))
        .ok_or_else(|| invalid("expected 1 to 16 names in fields"))?
        .iter()
        .map(|field| {
            let name = query::string(field)?;
            if name.is_empty() || name.contains('*') {
                return Err(invalid("expected full field names"));
            }
            Ok(name.to_owned())
        })
        .collect::<Result<Vec<_>>>()?;
    if let Some(unknown) = given.keys().find(|key| !FLAGS.contains(*key)) {
        return Err(invalid(&format!("unsupported option {unknown}")));
    }
    let flag = |name: &str, default: bool| match given.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| invalid("expected true or false")),
    };
    // No payloads are indexed, so there is nothing to leave out either.
    flag("payloads", true)?;
    Ok((
        fields,
        TermVectorOptions {
            positions: flag("positions", true)?,
            offsets: flag("offsets", true)?,
            field_statistics: flag("field_statistics", true)?,
            term_statistics: flag("term_statistics", false)?,
        },
    ))
}

pub(super) async fn stored(
    State(catalog): State<Arc<Catalog>>,
    Path((name, id)): Path<(String, String)>,
    Query(url): Query<Vec<(String, String)>>,
    bytes: Bytes,
) -> Result<Response> {
    run(catalog, name, Some(id), url, bytes).await
}

pub(super) async fn supplied(
    State(catalog): State<Arc<Catalog>>,
    Path(name): Path<String>,
    Query(url): Query<Vec<(String, String)>>,
    bytes: Bytes,
) -> Result<Response> {
    run(catalog, name, None, url, bytes).await
}

async fn run(
    catalog: Arc<Catalog>,
    name: String,
    id: Option<String>,
    url: Vec<(String, String)>,
    bytes: Bytes,
) -> Result<Response> {
    if !valid_name(&name) {
        return Err(invalid("expected one exact index"));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    super::worker(slot, move |cancelled| {
        let start = Instant::now();
        let mut body = if bytes.is_empty() {
            serde_json::Map::new()
        } else {
            match parse_json(&bytes)? {
                Value::Object(body) => body,
                _ => return Err(invalid("expected an object")),
            }
        };
        let (fields, options) = options(&url, &mut body)?;
        let supplied = body.remove("doc");
        if !body.is_empty() {
            return Err(invalid("expected only doc, fields and the five switches"));
        }
        if id.is_some() == supplied.is_some() {
            return Err(invalid("expected either an ID in the path or a doc"));
        }
        if let Some(id) = &id {
            validate_id(id)?;
        }
        let indexes = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let target = catalog.aliases.read()?.single(&name)?.cloned();
        let physical = target.as_deref().unwrap_or(&name);
        let entry = indexes.get(physical).ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                "index_not_found_exception",
                "unknown index".into(),
            )
        })?;
        let active = entry.read()?;
        let mut out = json!({"_index": physical});
        let (source, version) = match (id, supplied) {
            (Some(id), _) => {
                out["_id"] = json!(id);
                match active.index.get_revision(&id)? {
                    Some((source, _, version)) => (Some(source), version),
                    None => (None, 0),
                }
            }
            (None, doc) => (doc.filter(Value::is_object), 0),
        };
        out["_version"] = json!(version);
        match source {
            Some(source) => {
                let vectors = active
                    .index
                    .term_vectors(&source, &fields, options, cancelled)?;
                out["found"] = json!(true);
                out["term_vectors"] =
                    serde_json::to_value(vectors).map_err(|_| ApiError::internal())?;
            }
            None if out.get("_id").is_none() => return Err(invalid("doc must be an object")),
            None => out["found"] = json!(false),
        }
        out["took"] = json!(start.elapsed().as_millis());
        Ok(Json(out).into_response())
    })
    .await
}
