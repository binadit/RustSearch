//! Reads by ID for a grant that only shows documents with one field value,
//! and changes by a grant that may only touch listed fields.
use super::{ApiError, Result, invalid, mget, query};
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

/// Set by the access check, which already refused a change that names any
/// other field.
#[derive(Clone)]
pub struct EditableFields {
    pub fields: Vec<String>,
    /// With a condition, any other document counts as missing.
    pub condition: Option<DocumentCondition>,
}

impl EditableFields {
    /// Whether the grant covers the stored document. The caller holds the
    /// write lock, so the document cannot change between this and the write.
    pub(super) fn covers(&self, index: &Index, id: &str) -> Result<bool> {
        self.condition.as_ref().map_or(Ok(true), |condition| {
            Ok(condition.source(index, id, &|| false)?.is_some())
        })
    }

    /// Merging an object into a list or a plain value replaces it, together
    /// with fields that the caller cannot see. Refuse that. The caller holds
    /// the write lock, so the stored document stays what is checked here.
    pub(super) fn check(&self, stored: &Value, change: &Value) -> Result<()> {
        if self.keeps(stored, change, "") {
            return Ok(());
        }
        Err(invalid(
            "the document holds another kind of value above a changed field",
        ))
    }

    fn keeps(&self, stored: &Value, change: &Value, prefix: &str) -> bool {
        let (Some(stored), Some(change)) = (stored.as_object(), change.as_object()) else {
            return false;
        };
        change.iter().all(|(key, change)| {
            let path = format!("{prefix}{key}");
            self.fields.contains(&path)
                || match stored.get(key) {
                    None | Some(Value::Null) => true,
                    Some(below) => self.keeps(below, change, &format!("{path}.")),
                }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_never_replaces_what_the_caller_cannot_see() {
        let fields = EditableFields {
            fields: vec!["n".into(), "owner.name".into(), "a.b.c".into()],
            condition: None,
        };
        let change = json!({"n": 2, "owner": {"name": "new"}});
        for stored in [
            json!({}),
            json!({"n": [1, 2], "owner": null}),
            json!({"owner": {"name": "old", "phone": "hidden"}}),
        ] {
            assert!(fields.check(&stored, &change).is_ok(), "{stored}");
        }
        for stored in [
            json!({"owner": [{"name": "old", "phone": "hidden"}]}),
            json!({"owner": "hidden"}),
            json!({"owner": 7}),
        ] {
            assert!(fields.check(&stored, &change).is_err(), "{stored}");
        }
        let deep = json!({"a": {"b": {"c": 1}}});
        assert!(fields.check(&json!({"a": {"b": {"d": 1}}}), &deep).is_ok());
        assert!(fields.check(&json!({"a": {"b": [1]}}), &deep).is_err());
    }
}
