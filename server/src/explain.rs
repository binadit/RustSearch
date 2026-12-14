//! Single-document relevance using the same query parser and reader as search.
use super::{ApiError, Result, parse_json, query};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use rustsearch_core::Index;
use serde_json::{Value, json};

pub(super) fn document(index: &Index, name: &str, id: &str, bytes: &[u8]) -> Result<Response> {
    let body = parse_json(bytes)?;
    if body.get("query").is_none() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "action_request_validation_exception",
            "query is missing".into(),
        ));
    }
    // Count's grammar accepts exactly one query and rejects search-only options.
    let (query, _) = query::parse(&body, true)?;
    let Some(result) = index.explain(id, &query)? else {
        return Ok((
            StatusCode::NOT_FOUND,
            Json(json!({"_index":name,"_id":id,"matched":false})),
        )
            .into_response());
    };
    let mut response = serde_json::to_value(result).map_err(|_| ApiError::internal())?;
    response["_index"] = json!(name);
    response["_id"] = json!(id);
    if query.uses_candidates() {
        response["_rustsearch"] = json!({"approximate":true});
    }
    include_leaf_details(&mut response["explanation"])?;
    Ok(Json(response).into_response())
}

// OpenSearch clients expect an array even on leaf nodes. Preserve Tantivy's
// original score, description and any additional context.
fn include_leaf_details(node: &mut Value) -> Result<()> {
    let details = node
        .as_object_mut()
        .ok_or_else(ApiError::internal)?
        .entry("details")
        .or_insert_with(|| Value::Array(Vec::new()));
    for child in details.as_array_mut().ok_or_else(ApiError::internal)? {
        include_leaf_details(child)?;
    }
    Ok(())
}
