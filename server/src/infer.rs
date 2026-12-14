//! Infer fields from non-null JSON leaves. Existing field types never change.
use super::{Changes, Result, invalid, query::Schema};
use rustsearch_core::{Error, FieldType, validate_id, validate_mapping, visit_values};
use serde_json::Value;

pub fn schema<'a>(documents: impl Iterator<Item = &'a Value>) -> Result<Schema> {
    let mut fields = Schema::new();
    let fixed = Schema::new();
    for doc in documents {
        include(&fixed, &mut fields, doc)?;
    }
    if fields.is_empty() {
        return Err(invalid(
            "first write needs at least one non-null scalar field",
        ));
    }
    Ok(fields)
}

// Only accepted rows can introduce fields. Invalid rows are still passed to
// the core writer, which returns their normal per-item validation errors.
pub fn extension(current: &Schema, changes: &Changes) -> Option<Schema> {
    let mut fields = current.clone();
    for (id, value, _) in changes {
        if let Some(doc) = value
            && validate_id(id).is_ok()
        {
            let _ = include(current, &mut fields, doc);
        }
    }
    (fields.len() > current.len()).then_some(fields)
}

fn include(fixed: &Schema, fields: &mut Schema, doc: &Value) -> std::result::Result<(), Error> {
    use FieldType::*;
    // Copy only when a new field appears. A failed document cannot add half
    // of its fields or change the inferred type of another document.
    let mut candidate = None;
    visit_values(doc, |path, value| {
        let kind = match value {
            Value::String(_) => Text,
            Value::Bool(_) => Boolean,
            Value::Number(n) if n.is_i64() => Long,
            Value::Number(n) if n.is_f64() => Double,
            Value::Number(_) => {
                return Err(Error::Invalid("integer outside signed 64-bit range".into()));
            }
            _ => return Err(Error::Invalid("expected a scalar field".into())),
        };
        match candidate.as_ref().unwrap_or(fields).get(path) {
            Some(prev) if kind == *prev || (*prev == Double && kind == Long) => return Ok(()),
            Some(Long) if kind == Double && !fixed.contains_key(path) => (),
            Some(_) => return Err(Error::Invalid("conflicting field types".into())),
            None => (),
        }
        let next = candidate.get_or_insert_with(|| fields.clone());
        next.insert(path.to_owned(), kind);
        if kind == Text {
            let keyword = format!("{path}.keyword");
            if next.insert(keyword, Keyword).is_some() {
                return Err(Error::Invalid("conflicting keyword field".into()));
            }
        }
        if next.len() > 256 {
            return Err(Error::Invalid("at most 256 fields".into()));
        }
        Ok(())
    })?;
    if let Some(next) = candidate {
        validate_mapping(&next)?;
        *fields = next;
    }
    Ok(())
}
