//! The indexed terms of stored or supplied documents.
use super::{
    ApiError, Catalog, Entry, Result, admission, invalid, mget, parse_json, query, valid_name,
};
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

/// Statistics can read a whole dictionary for every item.
const DOCUMENTS: usize = 64;

const FLAGS: [&str; 5] = [
    "positions",
    "offsets",
    "payloads",
    "field_statistics",
    "term_statistics",
];

type Body = serde_json::Map<String, Value>;
type Given = BTreeMap<String, Value>;

/// Options come from the URL or the body, each at most once.
fn given(url: &[(String, String)], body: &mut Body) -> Result<Given> {
    let mut given = Given::new();
    for (key, text) in url {
        let value = match text.as_str() {
            _ if key == "fields" => json!(text.split(',').collect::<Vec<_>>()),
            "" | "true" => json!(true),
            "false" => json!(false),
            _ => return Err(invalid("expected true or false")),
        };
        if given.insert(key.clone(), value).is_some() {
            return Err(invalid("an option is given twice"));
        }
    }
    for key in FLAGS.into_iter().chain(["fields"]) {
        if let Some(value) = body.remove(key)
            && given.insert(key.to_owned(), value).is_some()
        {
            return Err(invalid("an option is given twice"));
        }
    }
    Ok(given)
}

fn options(mut given: Given) -> Result<(Vec<String>, TermVectorOptions)> {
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
    if let Some(unknown) = given.keys().find(|key| !FLAGS.contains(&key.as_str())) {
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
            Body::new()
        } else {
            object(parse_json(&bytes)?)?
        };
        let chosen = options(given(&url, &mut body)?)?;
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
        let out = describe(entry, physical, id, supplied, chosen, start, cancelled)?;
        Ok(Json(out).into_response())
    })
    .await
}

fn object(value: Value) -> Result<Body> {
    match value {
        Value::Object(body) => Ok(body),
        _ => Err(invalid("expected an object")),
    }
}

fn describe(
    entry: &Entry,
    physical: &str,
    id: Option<String>,
    supplied: Option<Value>,
    (fields, options): (Vec<String>, TermVectorOptions),
    start: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<Value> {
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
    Ok(out)
}

pub(super) async fn many(
    State(catalog): State<Arc<Catalog>>,
    Path(name): Path<String>,
    Query(url): Query<Vec<(String, String)>>,
    bytes: Bytes,
) -> Result<Response> {
    if !valid_name(&name) {
        return Err(invalid("expected one exact index"));
    }
    several(catalog, Some(name), url, bytes).await
}

/// Admin only when authentication is enabled, because each item names an index.
pub(super) async fn everywhere(
    State(catalog): State<Arc<Catalog>>,
    Query(url): Query<Vec<(String, String)>>,
    bytes: Bytes,
) -> Result<Response> {
    several(catalog, None, url, bytes).await
}

struct Item {
    index: String,
    id: Option<String>,
    supplied: Option<Value>,
    options: (Vec<String>, TermVectorOptions),
}

/// Every item is checked before the first document is read.
fn items(name: Option<&str>, url: &[(String, String)], mut body: Body) -> Result<Vec<Item>> {
    let mut parameters = body.remove("parameters").map_or(Ok(Body::new()), object)?;
    let defaults = given(url, &mut parameters)?;
    if !parameters.is_empty() {
        return Err(invalid(
            "expected only fields and the five switches in parameters",
        ));
    }
    let docs = match (body.remove("docs"), body.remove("ids")) {
        (Some(Value::Array(docs)), None) => docs,
        (None, Some(Value::Array(ids))) => ids.into_iter().map(|id| json!({"_id": id})).collect(),
        _ => return Err(invalid("expected either a docs or an ids array")),
    };
    if !body.is_empty() || !(1..=DOCUMENTS).contains(&docs.len()) {
        return Err(invalid(
            "expected 1 to 64 docs or ids with optional parameters",
        ));
    }
    docs.into_iter()
        .map(|doc| {
            let mut doc = object(doc)?;
            let mut all = defaults.clone();
            all.extend(given(&[], &mut doc)?);
            let text = |value: Option<Value>| match value {
                None => Ok(None),
                Some(Value::String(text)) => Ok(Some(text)),
                Some(_) => Err(invalid("expected _index and _id as strings")),
            };
            let index = match (name, text(doc.remove("_index"))?) {
                // The path decides, and with it the grant that was checked.
                (Some(name), Some(other)) if name != other => {
                    return Err(invalid("an item names another index than the path"));
                }
                (Some(name), _) => name.to_owned(),
                (None, Some(index)) if valid_name(&index) => index,
                (None, _) => return Err(invalid("expected one exact _index in every item")),
            };
            let (id, supplied) = (text(doc.remove("_id"))?, doc.remove("doc"));
            if !doc.is_empty() || id.is_some() == supplied.is_some() {
                return Err(invalid(
                    "expected either _id or doc in every item, with the options",
                ));
            }
            if supplied.as_ref().is_some_and(|doc| !doc.is_object()) {
                return Err(invalid("doc must be an object"));
            }
            if let Some(id) = &id {
                validate_id(id)?;
            }
            Ok(Item {
                index,
                id,
                supplied,
                options: options(all)?,
            })
        })
        .collect()
}

async fn several(
    catalog: Arc<Catalog>,
    name: Option<String>,
    url: Vec<(String, String)>,
    bytes: Bytes,
) -> Result<Response> {
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    super::worker(slot, move |cancelled| {
        let items = items(name.as_deref(), &url, object(parse_json(&bytes)?)?)?;
        let indexes = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let aliases = catalog.aliases.read()?;
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            let physical = aliases.single(&item.index)?.cloned();
            rows.push((physical.unwrap_or_else(|| item.index.clone()), item));
        }
        drop(aliases);
        if name.is_some() && rows.iter().any(|(index, _)| !indexes.contains_key(index)) {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "index_not_found_exception",
                "unknown index".into(),
            ));
        }
        mget::collect(rows.into_iter().map(|(index, item)| {
            if cancelled() {
                return Err(ApiError::internal());
            }
            match indexes.get(&index) {
                Some(entry) => describe(
                    entry,
                    &index,
                    item.id,
                    item.supplied,
                    item.options,
                    Instant::now(),
                    &cancelled,
                ),
                None => Ok(mget::missing(&index, item.id.as_deref())),
            }
        }))
    })
    .await
}
