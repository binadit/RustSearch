//! Recognize one arithmetic statement. No user-supplied code is evaluated.
use super::{Index, Result, Value, invalid};
use rustsearch_core::FieldType;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    script: Script,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Script {
    source: String,
    params: Params,
    #[serde(default, rename = "lang")]
    _language: Language,
}

#[derive(Default, Deserialize)]
enum Language {
    #[default]
    #[serde(rename = "painless")]
    Painless,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    delta: i64,
}

struct AddLong<'a> {
    field: &'a str,
    delta: i64,
}

impl<'a> AddLong<'a> {
    fn parse(source: &'a str, delta: i64) -> Result<Self> {
        let unsupported = || invalid("expected a single long increment statement");
        if source.len() > 256 {
            return Err(unsupported());
        }
        let trimmed = source.trim_ascii();
        let statement = trimmed.strip_suffix(';').unwrap_or(trimmed);
        let (target, operand) = statement.split_once("+=").ok_or_else(unsupported)?;
        let field = target
            .trim_ascii_end()
            .strip_prefix("ctx._source.")
            .ok_or_else(unsupported)?;
        if operand.trim_ascii() != "params.delta"
            || field.len() > 64
            || !field
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
            || !field
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(unsupported());
        }
        Ok(Self { field, delta })
    }

    fn apply(self, index: &Index, document: &mut Value) -> Result<()> {
        let bad = || invalid("increment requires an existing scalar long");
        if index.schema().get(self.field) != Some(&FieldType::Long) {
            return Err(bad());
        }
        let target = document.get_mut(self.field).ok_or_else(bad)?;
        let next = target
            .as_i64()
            .ok_or_else(bad)?
            .checked_add(self.delta)
            .ok_or_else(|| invalid("long increment overflow"))?;
        *target = Value::from(next);
        Ok(())
    }
}

/// The body of an update by query. Typed decoding refuses unknown and
/// repeated members, also inside the script.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ByQueryRequest {
    #[serde(default)]
    query: Option<Value>,
    #[serde(default)]
    max_docs: Option<Value>,
    #[serde(default)]
    script: Option<Script>,
}

pub(super) struct ByQuery {
    pub(super) query: Option<Value>,
    pub(super) max_docs: Option<Value>,
    script: Option<Script>,
}

impl ByQuery {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Self {
                query: None,
                max_docs: None,
                script: None,
            });
        }
        let body: Value = serde_json::from_slice(bytes).map_err(|_| invalid("malformed JSON"))?;
        let script = &body["script"];
        if !body.is_object()
            || (!script.is_null()
                && (!script.is_object()
                    || !script["params"].is_object()
                    || script.get("lang").is_some_and(|lang| !lang.is_string())))
        {
            return Err(invalid(
                "expected an object with query, max_docs and a script with params",
            ));
        }
        let request: ByQueryRequest = serde_json::from_slice(bytes).map_err(|_| {
            invalid("update by query accepts query, max_docs and one long increment script")
        })?;
        if let Some(script) = &request.script {
            AddLong::parse(&script.source, script.params.delta)?;
        }
        Ok(Self {
            query: request.query,
            max_docs: request.max_docs,
            script: request.script,
        })
    }

    /// Change one stored document. Without a script it stays as it is.
    pub(super) fn apply(&self, index: &Index, document: &mut Value) -> Result<()> {
        match &self.script {
            Some(script) => {
                AddLong::parse(&script.source, script.params.delta)?.apply(index, document)
            }
            None => Ok(()),
        }
    }
}

pub(super) fn apply(
    index: &Index,
    document: &mut Value,
    bytes: &[u8],
    script: &Value,
) -> Result<()> {
    // Serde structs also accept positional arrays. Require JSON objects,
    // then decode the bounded original bytes to catch duplicate object keys
    // that would have been overwritten in the generic update map.
    if bytes.len() > 4096
        || !script.is_object()
        || !script["params"].is_object()
        || script.get("lang").is_some_and(|lang| !lang.is_string())
    {
        return Err(invalid("expected script and params objects within 4 KiB"));
    }
    let Request { script } =
        serde_json::from_slice(bytes).map_err(|_| invalid("invalid increment request"))?;
    AddLong::parse(&script.source, script.params.delta)?.apply(index, document)
}
