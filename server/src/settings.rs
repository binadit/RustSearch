//! Index settings. Every physical index has one shard and no replicas, so
//! creation accepts only those values and refuses anything it cannot honor.
use super::{
    ApiError, Catalog, Entry, Result, ScopedGrant, admission, field_caps, invalid, multi_read,
    worker,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, sync::Arc};

/// Remove `settings` from an index creation body and check it.
pub fn take(input: &mut Value) -> Result<()> {
    let Some(settings) = input.as_object_mut().and_then(|v| v.remove("settings")) else {
        return Ok(());
    };
    let settings = settings
        .as_object()
        .ok_or_else(|| invalid("settings must be an object"))?;
    let mut seen = Map::new();
    for (key, value) in settings {
        if key == "index" {
            let nested = value
                .as_object()
                .ok_or_else(|| invalid("settings.index must be an object"))?;
            for (key, value) in nested {
                record(&mut seen, key, value)?;
            }
        } else {
            record(&mut seen, key.strip_prefix("index.").unwrap_or(key), value)?;
        }
    }
    Ok(())
}

fn record(seen: &mut Map<String, Value>, key: &str, value: &Value) -> Result<()> {
    let expected = match key {
        "number_of_shards" => 1,
        "number_of_replicas" => 0,
        _ => return Err(invalid("unsupported index setting")),
    };
    let given = match value {
        Value::Number(n) => n.as_u64(),
        Value::String(s) if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) => {
            s.parse().ok()
        }
        _ => None,
    };
    if given != Some(expected) {
        return Err(invalid(if expected == 1 {
            "number_of_shards must be 1, use the shard router to spread an index"
        } else {
            "number_of_replicas must be 0, use a write group for copies"
        }));
    }
    if seen.insert(key.to_owned(), value.clone()).is_some() {
        return Err(invalid("index setting given twice"));
    }
    Ok(())
}

/// The settings of one physical index, in the OpenSearch shape.
pub fn report(name: &str, entry: &Entry) -> Value {
    let mut index = json!({
        "number_of_shards":"1","number_of_replicas":"0","provided_name":name
    });
    if entry.block.active() {
        index["blocks"] = json!({"write":"true"});
    }
    json!({ "settings": { "index": index } })
}

/// Patterns for full setting names such as `index.number_of_shards`, with `*`
/// for any run of characters. `_all` selects everything.
fn parse(names: &str) -> Result<Vec<String>> {
    if names == "_all" {
        return Ok(vec!["*".into()]);
    }
    let patterns: Vec<_> = names.split(',').map(str::to_owned).collect();
    let valid = |pattern: &String| {
        (1..=128).contains(&pattern.len())
            && pattern
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'*'))
    };
    if patterns.len() > 64 || !patterns.iter().all(valid) {
        return Err(invalid("expected at most 64 setting names or patterns"));
    }
    Ok(patterns)
}

/// `GET /_settings`, `/_settings/{name}` and `/{index}/_settings/{name}`. An
/// index without a selected setting is left out, as OpenSearch does.
pub(super) async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Path(params): Path<BTreeMap<String, String>>,
    RawQuery(options): RawQuery,
    scoped: Option<Extension<ScopedGrant>>,
    method: Method,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    let target = params.get("index").cloned();
    if target.is_none() && scoped.is_some() || headers.contains_key("x-rustsearch-physical-read") {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "global reads require admin".into(),
        ));
    }
    if method == Method::HEAD
        || headers.contains_key("origin")
        || options.is_some()
        || !bytes.is_empty()
    {
        return Err(invalid("settings reads take no options and no body"));
    }
    let patterns = parse(params.get("name").map_or("_all", String::as_str))?;
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    worker(slot, move |_cancelled| {
        multi_read::with_readers(&catalog, target.as_deref(), |readers| {
            let mut out = Map::new();
            for (name, entry) in readers {
                let mut row = report(name, entry);
                if let Some(settings) = row["settings"]["index"].as_object_mut() {
                    settings.retain(|key, _| {
                        // The only setting with a level of its own.
                        let key = if key == "blocks" { "blocks.write" } else { key };
                        let full = format!("index.{key}");
                        patterns.iter().any(|p| field_caps::glob(p, &full))
                    });
                    if !settings.is_empty() {
                        out.insert(name.clone(), row);
                    }
                }
            }
            Ok(Json(Value::Object(out)).into_response())
        })
    })
    .await
}
