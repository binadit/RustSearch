use super::{BTreeMap, Error, FieldType, Index, Result, Value};

pub(crate) const MAX_KEYWORD_BYTES: usize = 8192;

/// Validate one explicit field path using the same rules as schema creation.
pub fn validate_name(name: &str) -> Result<()> {
    if name.len() > 128
        || name.split('.').count() > 16
        || name.split('.').any(|part| {
            part.is_empty()
                || part.starts_with('_')
                || !part
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '@'))
        })
    {
        return Err(Error::Invalid("invalid field name or path".into()));
    }
    Ok(())
}

pub fn validate_mapping(types: &BTreeMap<String, FieldType>) -> Result<()> {
    if types.is_empty() || types.len() > 256 {
        return Err(Error::Invalid("expected 1–256 fields".into()));
    }
    super::vectors::validate(types)?;
    let mut children = 0;
    for (name, kind) in types {
        validate_name(name)?;
        if *kind == FieldType::Nested {
            let prefix = format!("{name}.");
            if name.contains('.')
                || !types
                    .range(prefix.clone()..)
                    .next()
                    .is_some_and(|(k, _)| k.starts_with(&prefix))
            {
                return Err(Error::Invalid(
                    "nested requires a top-level path with children".into(),
                ));
            }
        }
        if super::nested::child(types, name) {
            children += 1;
            if children > 16
                || name.matches('.').count() != 1
                || !matches!(
                    kind,
                    FieldType::Keyword | FieldType::Long | FieldType::Boolean
                )
            {
                return Err(Error::Invalid(
                    "expected up to 16 direct keyword, long or boolean nested fields".into(),
                ));
            }
            continue;
        }
        for (i, _) in name.match_indices('.') {
            if let Some(parent) = types.get(&name[..i])
                && !(parent.is_text() && &name[i..] == ".keyword" && *kind == FieldType::Keyword)
            {
                return Err(Error::Invalid(
                    "a scalar field cannot also be an object".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Visit non-null JSON leaves in source order. Arrays of objects use flattened
/// object semantics: separate leaves are not correlated by their array position.
pub fn visit_values(value: &Value, mut f: impl FnMut(&str, &Value) -> Result<()>) -> Result<()> {
    walk(value, &mut |path, value, _| f(path, value))
}

fn walk<'a>(
    value: &'a Value,
    f: &mut impl FnMut(&str, &'a Value, bool) -> Result<()>,
) -> Result<()> {
    if !value.is_object() {
        return Err(Error::Invalid("expected a JSON object".into()));
    }
    descend(value, &mut String::new(), 0, false, f)
}

fn descend<'a>(
    value: &'a Value,
    path: &mut String,
    depth: usize,
    multi: bool,
    f: &mut impl FnMut(&str, &'a Value, bool) -> Result<()>,
) -> Result<()> {
    if depth > 32 {
        return Err(Error::Invalid("maximum JSON nesting depth exceeded".into()));
    }
    match value {
        Value::Object(object) => {
            let prefix = path.len();
            for (key, child) in object {
                if key.len() > 128
                    || key
                        .match_indices('.')
                        .any(|(i, _)| object.contains_key(&key[..i]))
                {
                    return Err(Error::Invalid("oversized or ambiguous field name".into()));
                }
                if prefix != 0 {
                    path.push('.');
                }
                path.push_str(key);
                validate_name(path)?;
                descend(child, path, depth + 1, multi, f)?;
                path.truncate(prefix);
            }
        }
        Value::Array(items) => {
            for item in items {
                descend(item, path, depth + 1, true, f)?;
            }
        }
        Value::Null => (),
        _ => f(path, value, multi)?,
    }
    Ok(())
}

impl Index {
    /// Apply identical multi-field and length rules at write and aggregation time.
    pub(crate) fn mapped_values<'a, 'b>(
        &'a self,
        source: &'b Value,
        mut f: impl FnMut(&'a str, &'b Value, bool) -> Result<()>,
    ) -> Result<()> {
        walk(source, &mut |path, value, multi| {
            if self.nested.contains_key(path) {
                return Ok(());
            }
            let (name, kind) = self
                .types
                .get_key_value(path)
                .ok_or_else(|| Error::Invalid(format!("unknown field {path}")))?;
            if matches!(kind, FieldType::Vector(_)) {
                return Ok(());
            }
            if name
                .strip_suffix(".keyword")
                .is_some_and(|parent| self.types.get(parent).is_some_and(|kind| kind.is_text()))
            {
                return Err(Error::Invalid("cannot assign a virtual keyword".into()));
            }
            f(name, value, multi)?;
            if kind.is_text()
                && value.as_str().is_some_and(|s| s.len() <= MAX_KEYWORD_BYTES)
                && let Some((keyword, _)) = self.types.get_key_value(&format!("{path}.keyword"))
            {
                f(keyword, value, multi)?;
            }
            Ok(())
        })
    }
}
