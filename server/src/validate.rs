//! Tell whether a query would run, without returning any document or count.
use super::{ApiError, Entry, Result, invalid, parse_json, query};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

/// Take the only option of this route. Others are refused by the caller.
pub(super) fn explain(options: &mut Vec<(String, String)>) -> Result<bool> {
    let Some(at) = options.iter().position(|(key, _)| key == "explain") else {
        return Ok(false);
    };
    match options.remove(at).1.as_str() {
        "true" | "" => Ok(true),
        "false" => Ok(false),
        _ => Err(invalid("expected boolean explain")),
    }
}

/// Only a refused query is an answer. A failed read stays an error.
fn refusal<T>(result: Result<T>) -> Result<std::result::Result<T, String>> {
    match result {
        Ok(value) => Ok(Ok(value)),
        Err(ApiError(StatusCode::BAD_REQUEST, _, reason)) => Ok(Err(reason)),
        Err(error) => Err(error),
    }
}

pub(super) fn query<'a>(
    targets: impl Iterator<Item = (&'a String, &'a Entry)>,
    bytes: &[u8],
    explain: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Response> {
    let parsed = if bytes.is_empty() {
        Ok(json!({}))
    } else {
        let body = parse_json(bytes);
        // No body stands for every document, but an object without a query
        // is a mistake in the request itself.
        if matches!(&body, Ok(Value::Object(fields)) if fields.is_empty()) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "action_request_validation_exception",
                "Validation Failed: 1: query cannot be null;".into(),
            ));
        }
        body
    }
    .and_then(|body| Ok(query::parse(&body, true)?.0));
    let request = match refusal(parsed)? {
        Ok(request) => request,
        Err(reason) => {
            let mut out = json!({"valid": false});
            if explain {
                out["error"] = json!(reason);
            }
            return Ok(Json(out).into_response());
        }
    };
    let mut targets: Vec<_> = targets.collect();
    targets.sort_unstable_by_key(|(name, _)| *name);
    let mut valid = true;
    let mut explanations: Vec<Value> = Vec::new();
    for (name, entry) in &targets {
        let checked = entry.read()?.index.check_query(&request, cancelled);
        let row = match refusal(checked.map_err(ApiError::from))? {
            Ok(()) => json!({"index": name, "valid": true}),
            Err(reason) => {
                valid = false;
                json!({"index": name, "valid": false, "error": reason})
            }
        };
        if explain {
            explanations.push(row);
        }
    }
    let mut out = json!({
        "_shards": {"total": targets.len(), "successful": targets.len(), "failed": 0},
        "valid": valid
    });
    if explain {
        out["explanations"] = json!(explanations);
    }
    Ok(Json(out).into_response())
}
