//! Infer once, from every non-null leaf in the first write.
use super::{Result, invalid, query::Schema};
use rustsearch_core::{Error, FieldType, visit_values};
use serde_json::Value;

pub fn schema<'a>(documents: impl Iterator<Item = &'a Value>) -> Result<Schema> {
    use FieldType::*;
    let mut fields = Schema::new();
    for doc in documents {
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
            let full = fields.len() >= 256;
            match fields.get_mut(path) {
                Some(prev) if kind == *prev => {}
                Some(prev) if matches!((*prev, kind), (Long, Double) | (Double, Long)) => {
                    *prev = Double
                }
                Some(_) => {
                    return Err(Error::Invalid(
                        "conflicting field types in first write".into(),
                    ));
                }
                None if full => {
                    return Err(Error::Invalid("at most 256 fields".into()));
                }
                None => {
                    fields.insert(path.to_owned(), kind);
                }
            }
            Ok(())
        })?;
    }
    if fields.is_empty() {
        return Err(invalid(
            "first write needs at least one non-null scalar field",
        ));
    }
    let mut keywords = Vec::new();
    for (name, kind) in &fields {
        if name
            .match_indices('.')
            .any(|(i, _)| fields.contains_key(&name[..i]))
        {
            return Err(invalid("a field cannot be both an object and a scalar"));
        }
        if *kind == Text {
            keywords.push((format!("{name}.keyword"), Keyword));
        }
    }
    fields.extend(keywords);
    Ok(fields)
}
