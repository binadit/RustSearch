//! Project completed hits only. Other response fields, including highlights,
//! are independent of _source. This is not field-level authorization.
use super::{ApiError, Result, invalid, query::object};
use serde_json::Value;
use std::collections::BTreeSet;

pub(crate) enum Filter {
    All,
    Omit,
    Fields {
        include: BTreeSet<String>,
        exclude: BTreeSet<String>,
    },
}

fn fields(value: &Value) -> Result<BTreeSet<String>> {
    let list = match value {
        Value::Array(values) if (1..=64).contains(&values.len()) => values.as_slice(),
        Value::String(_) => std::slice::from_ref(value),
        _ => return Err(invalid("expected 1 to 64 source field names")),
    };
    list.iter()
        .map(|name| {
            name.as_str()
                .filter(|s| {
                    (1..=128).contains(&s.len())
                        && s.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'@'))
                })
                .map(str::to_owned)
                .ok_or_else(|| invalid("expected literal top-level source field"))
        })
        .collect()
}

impl Filter {
    pub(crate) fn take(body: &mut Value) -> Result<Self> {
        match body.as_object_mut().and_then(|b| b.remove("_source")) {
            None | Some(Value::Bool(true)) => Ok(Self::All),
            Some(Value::Bool(false)) => Ok(Self::Omit),
            Some(value) if value.is_object() => {
                let opts = object(&value, &["includes", "excludes"])?;
                if opts.is_empty() {
                    return Err(invalid("empty source filter"));
                }
                let names = |key| {
                    opts.get(key)
                        .map(fields)
                        .transpose()
                        .map(Option::unwrap_or_default)
                };
                let include = names("includes")?;
                let exclude = names("excludes")?;
                if !include.is_disjoint(&exclude) {
                    return Err(invalid("a source field cannot be included and excluded"));
                }
                Ok(Self::Fields { include, exclude })
            }
            Some(value) => Ok(Self::Fields {
                include: fields(&value)?,
                exclude: BTreeSet::new(),
            }),
        }
    }

    pub(crate) fn apply(&self, out: &mut Value) -> Result<()> {
        if matches!(self, Self::All) {
            return Ok(());
        }
        for hit in out["hits"]["hits"]
            .as_array_mut()
            .ok_or_else(ApiError::internal)?
        {
            let row = hit.as_object_mut().ok_or_else(ApiError::internal)?;
            if let Self::Fields { include, exclude } = self {
                row.get_mut("_source")
                    .and_then(Value::as_object_mut)
                    .ok_or_else(ApiError::internal)?
                    .retain(|k, _| {
                        (include.is_empty() || include.contains(k)) && !exclude.contains(k)
                    });
            } else {
                row.remove("_source");
            }
        }
        Ok(())
    }
}
