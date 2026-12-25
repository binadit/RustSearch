//! Reads by ID for a grant that only shows documents with one field value.
use super::{ApiError, Result, mget, query};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use rustsearch_core::Index;
use serde_json::{Value, json};
use std::collections::HashMap;

/// Set by the access check: the field and the exact value it must hold.
#[derive(Clone)]
pub struct DocumentCondition {
    pub field: String,
    pub value: String,
}

/// Marks a reply that was made under the condition. The access check passes
/// on no document without it.
#[derive(Clone, Copy)]
pub struct Conditioned;

impl DocumentCondition {
    /// One search for the ID and the condition together. The source comes
    /// from that same search, so no write can slip in between.
    fn source(
        &self,
        index: &Index,
        id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Value>> {
        let (search, _) = query::parse(
            &json!({"size": 1, "query": {"bool": {"filter": [
                {"term": {"_id": id}}, {"term": {(self.field.as_str()): self.value}}
            ]}}}),
            false,
        )?;
        let found = index.search_with_long_keys(&search, cancelled)?;
        Ok(found.hits.into_iter().next().map(|hit| hit.source))
    }

    /// Versions and revisions are left out: a search does not return them.
    /// A hidden document gets the same reply as a missing one.
    pub(super) fn read(
        &self,
        index: &Index,
        name: &str,
        action: &str,
        path: &HashMap<String, String>,
        bytes: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Response> {
        let row = |id: &str| -> Result<Value> {
            Ok(match self.source(index, id, cancelled)? {
                Some(source) => json!({"_index":name,"_id":id,"found":true,"_source":source}),
                None => json!({"_index":name,"_id":id,"found":false}),
            })
        };
        let mut response = match (action, path.get("id")) {
            ("_mget", None) => mget::rows(bytes, row)?,
            ("_doc", Some(id)) => {
                let row = row(id)?;
                let status = if row["found"] == true {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                };
                (status, Json(row)).into_response()
            }
            ("_source", Some(id)) => Json(self.source(index, id, cancelled)?.ok_or_else(|| {
                ApiError(
                    StatusCode::NOT_FOUND,
                    "document_missing_exception",
                    "missing document".into(),
                )
            })?)
            .into_response(),
            _ => return Ok(StatusCode::FORBIDDEN.into_response()),
        };
        response.extensions_mut().insert(Conditioned);
        Ok(response)
    }
}
