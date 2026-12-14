//! An explicit nested path uses one indexed field per child and object slot.
//! Siblings within a slot belong to one object. Keep these slots private so
//! ordinary filters, sorting and aggregations cannot silently flatten objects.
use super::{Clause, Error, FieldType, Index, Result, Value, mapping::MAX_KEYWORD_BYTES, search};
use std::collections::BTreeMap;
use tantivy::{
    TantivyDocument,
    query::{BooleanQuery, ConstScoreQuery, Query},
    schema::{FAST, Field, INDEXED, STRING, Schema, SchemaBuilder},
};

const SLOTS: usize = 32;
pub(super) const PREFIX: &str = "_rs_n_";
pub(super) type Fields = BTreeMap<String, Vec<Field>>;
type Mapping = BTreeMap<String, FieldType>;

pub(super) fn child(types: &Mapping, name: &str) -> bool {
    name.split_once('.')
        .is_some_and(|(path, _)| types.get(path) == Some(&FieldType::Nested))
}

fn slot_name(name: &str, slot: usize) -> String {
    format!("{PREFIX}{slot}_{name}")
}

pub(super) fn add_slots(builder: &mut SchemaBuilder, types: &Mapping) -> Result<()> {
    for (name, kind) in types {
        if !child(types, name) {
            continue;
        }
        for slot in 0..SLOTS {
            let key = slot_name(name, slot);
            match kind {
                FieldType::Keyword => builder.add_text_field(&key, STRING),
                FieldType::Long => builder.add_i64_field(&key, INDEXED | FAST),
                FieldType::Boolean => builder.add_bool_field(&key, INDEXED),
                _ => return Err(Error::Corrupt),
            };
        }
    }
    Ok(())
}

pub(super) fn slots(schema: &Schema, types: &Mapping, metadata_fields: usize) -> Result<Fields> {
    let mut fields = Fields::new();
    for name in types.keys().filter(|name| child(types, name)) {
        let mut slots = Vec::with_capacity(SLOTS);
        let kind = schema
            .get_field_entry(schema.get_field(name)?)
            .field_type()
            .value_type();
        for slot in 0..SLOTS {
            let field = schema.get_field(&slot_name(name, slot))?;
            let entry = schema.get_field_entry(field);
            if !entry.is_indexed() || entry.field_type().value_type() != kind {
                return Err(Error::Corrupt);
            }
            slots.push(field);
        }
        fields.insert(name.clone(), slots);
    }
    if schema.num_fields() != metadata_fields + types.len() + fields.len() * SLOTS {
        return Err(Error::Corrupt);
    }
    Ok(fields)
}

pub(super) fn values(value: &Value) -> &[Value] {
    match value {
        Value::Array(values) => values.as_slice(),
        value => std::slice::from_ref(value),
    }
}

impl Index {
    pub(super) fn index_nested(&self, doc: &mut TantivyDocument, source: &Value) -> Result<()> {
        if self.nested.is_empty() {
            return Ok(());
        }
        let object = source
            .as_object()
            .ok_or_else(|| Error::Invalid("expected a JSON object".into()))?;
        for (path, source) in object {
            if child(&self.types, path) {
                return Err(Error::Invalid("nested fields require an object".into()));
            }
            if self.types.get(path) != Some(&FieldType::Nested) {
                continue;
            }
            for (slot, value) in values(source)
                .iter()
                .filter(|value| !value.is_null())
                .enumerate()
            {
                if slot >= SLOTS {
                    return Err(Error::Invalid("maximum 32 objects per nested path".into()));
                }
                let children = value
                    .as_object()
                    .ok_or_else(|| Error::Invalid("expected a nested object".into()))?;
                for (key, value) in children {
                    if key.len() > 128 {
                        return Err(Error::Invalid("oversized nested key".into()));
                    }
                    let name = format!("{path}.{key}");
                    let slots = self
                        .nested
                        .get(&name)
                        .ok_or_else(|| Error::Invalid("unknown nested field".into()))?;
                    let kind = self.types[&name];
                    if value.is_array() && (kind != FieldType::Keyword || values(value).len() > 64)
                    {
                        return Err(Error::Invalid(
                            "nested arrays require a keyword and at most 64 items".into(),
                        ));
                    }
                    for item in values(value).iter().filter(|v| !v.is_null()) {
                        Self::add_value(doc, slots[slot], kind, &name, item)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn nested_query(&self, path: &str, filter: &[Clause]) -> Result<Box<dyn Query>> {
        if self.types.get(path) != Some(&FieldType::Nested) || !(1..=8).contains(&filter.len()) {
            return Err(Error::Invalid(
                "expected a nested path and 1 to 8 filters".into(),
            ));
        }
        let mut conditions = Vec::with_capacity(filter.len());
        for clause in filter {
            let Clause::Condition(name, value) = clause else {
                return Err(Error::Invalid("expected nested term or range".into()));
            };
            let fields = self
                .nested
                .get(name)
                .ok_or_else(|| Error::Invalid("unknown nested child".into()))?;
            if !name
                .split_once('.')
                .is_some_and(|(parent, _)| parent == path)
                || value.is_array()
                || value.as_str().is_some_and(|s| s.len() > MAX_KEYWORD_BYTES)
            {
                return Err(Error::Invalid("invalid nested condition".into()));
            }
            conditions.push((fields, self.types[name], value));
        }
        let mut alternatives = Vec::with_capacity(SLOTS);
        for slot in 0..SLOTS {
            let mut required = Vec::with_capacity(conditions.len());
            for (fields, kind, value) in &conditions {
                required.push(search::filter(fields[slot], *kind, value)?);
            }
            alternatives.push(Box::new(BooleanQuery::intersection(required)) as Box<dyn Query>);
        }
        Ok(Box::new(ConstScoreQuery::new(
            Box::new(BooleanQuery::union(alternatives)),
            0.0,
        )))
    }
}
