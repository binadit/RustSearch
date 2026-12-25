//! Report the capabilities of mapped fields of one physical index, in the
//! shape of the OpenSearch field capabilities API.
use super::{ApiError, Catalog, Result, admission, invalid, valid_name, worker};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use rustsearch_core::FieldType;
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, sync::Arc};

const MAX_PATTERNS: usize = 64;

pub(super) async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Path(name): Path<String>,
    Query(options): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if headers.contains_key("origin") || headers.contains_key("x-rustsearch-physical-read") {
        return Err(invalid("unsupported field capabilities request"));
    }
    if !bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(invalid(
            "field capabilities take the fields option and no body",
        ));
    }
    let fields = match options.as_slice() {
        [(key, value)] if key == "fields" && !value.is_empty() => value.clone(),
        [] => return Err(invalid("specified fields can't be null or empty")),
        _ => return Err(invalid("field capabilities take only the fields option")),
    };
    if !valid_name(&name) {
        return Err(invalid("expected one physical index"));
    }
    let patterns = parse(&fields)?;
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    worker(slot, move |_cancelled| {
        let schema = {
            let indices = catalog.indices.read().map_err(|_| ApiError::internal())?;
            let entry = indices.get(&name).ok_or_else(|| {
                ApiError(
                    StatusCode::NOT_FOUND,
                    "index_not_found_exception",
                    "unknown physical index".into(),
                )
            })?;
            entry.read()?.index.schema().clone()
        };
        let fields = capabilities(&schema, &patterns);
        Ok(Json(json!({"indices": [name], "fields": fields})).into_response())
    })
    .await
}

fn parse(fields: &str) -> Result<Vec<String>> {
    let mut patterns = Vec::new();
    for pattern in fields.split(',') {
        let pattern = pattern.trim_ascii();
        if pattern.is_empty()
            || pattern.len() > 128
            || !pattern
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '@' | '.' | '*'))
        {
            return Err(invalid("expected field names or patterns with *"));
        }
        if patterns.len() == MAX_PATTERNS {
            return Err(invalid("expected at most 64 field patterns"));
        }
        patterns.push(pattern.to_owned());
    }
    Ok(patterns)
}

/// Match a pattern in which `*` stands for any run of characters.
pub(super) fn glob(pattern: &str, text: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < t.len() {
        if i < p.len() && p[i] == b'*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && p[i] == t[j] {
            i += 1;
            j += 1;
        } else if let Some((at, from)) = star {
            i = at + 1;
            j = from + 1;
            star = Some((at, from + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&b| b == b'*')
}

fn entry(kind: &str, searchable: bool, aggregatable: bool) -> Value {
    json!({(kind): {"type": kind, "searchable": searchable, "aggregatable": aggregatable}})
}

/// Patterns select leaf fields. Every object or nested field above a
/// selected leaf is listed with it, but a text field above its subfield is
/// not.
fn capabilities(schema: &BTreeMap<String, FieldType>, patterns: &[String]) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, kind) in schema {
        if *kind == FieldType::Nested || !patterns.iter().any(|p| glob(p, name)) {
            continue;
        }
        let leaf = match kind {
            FieldType::Keyword => entry("keyword", true, true),
            FieldType::Long => entry("long", true, true),
            FieldType::Double => entry("double", true, true),
            FieldType::Boolean => entry("boolean", true, true),
            FieldType::Date => entry("date", true, true),
            FieldType::Vector(_) => entry("knn_vector", true, false),
            _ => entry("text", true, false),
        };
        out.insert(name.clone(), leaf);
        let mut end = 0;
        while let Some(dot) = name[end..].find('.') {
            end += dot;
            let parent = &name[..end];
            end += 1;
            match schema.get(parent) {
                Some(FieldType::Nested) => {
                    out.insert(parent.to_owned(), entry("nested", false, false));
                }
                Some(_) => {}
                None => {
                    out.insert(parent.to_owned(), entry("object", false, false));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::glob;

    #[test]
    fn globs_match_like_simple_wildcards() {
        for (pattern, text, expected) in [
            ("*", "a.b", true),
            ("a.*", "a.b", true),
            ("a.*", "a", false),
            ("*c", "a.b.c", true),
            ("t*", "t.keyword", true),
            ("a*b*c", "axxbyyc", true),
            ("a*b*c", "axxbyy", false),
            ("k", "k", true),
            ("k", "kk", false),
            ("**", "", true),
        ] {
            assert_eq!(glob(pattern, text), expected, "{pattern} {text}");
        }
    }
}
