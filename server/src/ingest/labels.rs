//! Literal subset of Java split and join, with a shared work budget per document.
use super::{Result, invalid, query};
use serde_json::Value;

pub(super) enum Labels {
    Split(char),
    Join(String),
}

#[derive(Default)]
pub(super) struct Budget {
    bytes: usize,
    items: usize,
}
impl Budget {
    fn charge(&mut self, bytes: usize, items: usize) -> Result<()> {
        self.bytes += bytes;
        self.items += items;
        if self.bytes > 65536 || self.items > 1024 {
            return Err(invalid("split and join exceed 64 KiB or 1024 elements"));
        }
        Ok(())
    }
}
impl Labels {
    pub(super) fn parse(op: &str, separator: &Value) -> Result<Self> {
        let s = query::string(separator)?;
        match op {
            "split" if matches!(s, "," | ";" | ":" | "/" | "-" | " " | "\t") => Ok(Self::Split(
                s.chars()
                    .next()
                    .ok_or_else(|| invalid("missing separator"))?,
            )),
            "join" if !s.is_empty() && s.len() <= 32 => Ok(Self::Join(s.to_owned())),
            _ => Err(invalid("expected a supported literal separator")),
        }
    }

    pub(super) fn apply(&self, input: &Value, budget: &mut Budget) -> Result<Value> {
        match self {
            Self::Split(sep) => {
                let text = input
                    .as_str()
                    .ok_or_else(|| invalid("split requires a string"))?;
                budget.charge(text.len(), 0)?;
                let mut values = Vec::new();
                for part in text.split(*sep) {
                    budget.charge(0, 1)?;
                    values.push(Value::String(part.to_owned()));
                }
                if !text.is_empty() {
                    while values.last().and_then(Value::as_str) == Some("") {
                        values.pop();
                    }
                }
                Ok(Value::Array(values))
            }
            Self::Join(sep) => {
                let parts = input
                    .as_array()
                    .ok_or_else(|| invalid("join requires a string array"))?;
                budget.charge(0, parts.len())?;
                let mut text = String::new();
                for (i, part) in parts.iter().enumerate() {
                    let s = part
                        .as_str()
                        .ok_or_else(|| invalid("join requires string elements"))?;
                    if i > 0 {
                        budget.charge(sep.len(), 0)?;
                        text.push_str(sep);
                    }
                    budget.charge(s.len(), 0)?;
                    text.push_str(s);
                }
                Ok(Value::String(text))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn reject_patterns_and_bound_total_expansion() {
        for sep in ["", "|", ".", "\\s+", ",,"] {
            assert!(Labels::parse("split", &json!(sep)).is_err());
        }
        let split = Labels::Split(',');
        let mut budget = Budget::default();
        assert_eq!(
            split.apply(&json!(",".repeat(1023)), &mut budget).ok(),
            Some(json!([]))
        );
        assert!(split.apply(&json!(""), &mut budget).is_err());
        let join = Labels::Join(" / ".into());
        for v in [
            json!([1]),
            json!(["a", null]),
            json!(false),
            json!(["x".repeat(65534), ""]),
        ] {
            assert!(join.apply(&v, &mut Budget::default()).is_err());
        }
        let mut budget = Budget::default();
        assert!(join.apply(&json!(["x".repeat(65536)]), &mut budget).is_ok());
        assert!(split.apply(&json!("x"), &mut budget).is_err());
    }
}
