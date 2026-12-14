//! Deliberately strict: decimal strings and exact signed integers only.
use crate::{Result, invalid, query};
use serde_json::Value;

// Shared across steps so repeatedly copying one field cannot multiply the
// size of every preview document by the maximum number of processors.
#[derive(Default)]
pub(super) struct Budget {
    values: usize,
    text_bytes: usize,
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Integer,
    Long,
    Boolean,
    String,
}
impl Kind {
    pub(super) fn parse(value: &Value) -> Result<Self> {
        match query::string(value)?.to_ascii_lowercase().as_str() {
            "integer" => Ok(Self::Integer),
            "long" => Ok(Self::Long),
            "boolean" => Ok(Self::Boolean),
            "string" => Ok(Self::String),
            _ => Err(invalid("expected integer, long, boolean or string")),
        }
    }

    pub(super) fn apply(self, input: &Value, budget: &mut Budget) -> Result<Value> {
        budget.values += input.as_array().map_or(1, Vec::len);
        if budget.values > 1024 {
            return Err(invalid("convert supports at most 1024 values per document"));
        }
        match input {
            Value::Array(values) => values
                .iter()
                .map(|value| self.scalar(value, budget))
                .collect::<Result<Vec<_>>>()
                .map(Value::Array),
            value => self.scalar(value, budget),
        }
    }

    fn scalar(self, value: &Value, budget: &mut Budget) -> Result<Value> {
        if let Some(s) = value.as_str() {
            budget.text_bytes += s.len();
            if budget.text_bytes > 65536 {
                return Err(invalid(
                    "convert accepts at most 64 KiB of input text per document",
                ));
            }
        }
        match self {
            Self::Integer | Self::Long => {
                let n = value
                    .as_i64()
                    .or_else(|| value.as_str()?.parse::<i64>().ok())
                    .ok_or_else(|| invalid("expected a signed 64-bit decimal integer"))?;
                if matches!(self, Self::Integer) && i32::try_from(n).is_err() {
                    return Err(invalid("integer exceeds signed 32-bit range"));
                }
                Ok(n.into())
            }
            Self::Boolean => match value {
                Value::Bool(v) => Ok((*v).into()),
                Value::String(s) if s.eq_ignore_ascii_case("true") => Ok(true.into()),
                Value::String(s) if s.eq_ignore_ascii_case("false") => Ok(false.into()),
                _ => Err(invalid("expected true or false")),
            },
            Self::String => match value {
                Value::String(_) => Ok(value.clone()),
                Value::Bool(_) => Ok(value.to_string().into()),
                _ => value
                    .as_i64()
                    .map(|n| Value::String(n.to_string()))
                    .ok_or_else(|| invalid("expected string, boolean or signed integer")),
            },
        }
    }
}
