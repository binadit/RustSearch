//! Resolve optional-clause thresholds after tokenization or bool parsing.
use super::{Error, Result, Value};

fn invalid() -> Error {
    Error::Invalid("invalid minimum_should_match".into())
}

fn unsigned(s: &str) -> Result<usize> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    s.parse::<i32>().map(|n| n as usize).map_err(|_| invalid())
}

fn requirement(token: &str, count: usize) -> Result<usize> {
    let magnitude = token.strip_prefix('-').unwrap_or(token);
    let amount = unsigned(magnitude.strip_suffix('%').unwrap_or(magnitude))?;
    let required = if magnitude.ends_with('%') {
        if amount > 100 {
            return Err(invalid());
        }
        // Floor the number *allowed to miss* for negative percentages.
        count * amount / 100
    } else {
        amount
    };
    Ok(if token.starts_with('-') && amount != 0 {
        count.saturating_sub(required)
    } else {
        required
    })
}

/// Resolve a signed count, signed percentage or increasing threshold list.
/// The caller applies the one-hit floor for a pure disjunction. A bool query
/// with a mandatory filter can legitimately require zero optional clauses.
pub fn minimum_should_match(value: &Value, count: usize) -> Result<usize> {
    if count > 64 {
        return Err(invalid());
    }
    let number;
    let rule = if let Some(n) = value.as_i64() {
        number = n.to_string();
        number.as_str()
    } else {
        value
            .as_str()
            .filter(|s| s.len() <= 128)
            .ok_or_else(invalid)?
            .trim()
    };
    let mut minimum = count;
    if rule.contains('<') {
        let mut previous = None;
        for item in rule.split_ascii_whitespace() {
            let (threshold, token) = item.split_once('<').ok_or_else(invalid)?;
            let threshold = unsigned(threshold)?;
            if previous.is_some_and(|lower| threshold <= lower) {
                return Err(invalid());
            }
            previous = Some(threshold);
            // Validate even branches that do not apply to this clause count.
            let amount = requirement(token, count)?;
            if count > threshold {
                minimum = amount;
            }
        }
    } else {
        minimum = requirement(rule, count)?;
    }
    Ok(minimum)
}

#[test]
fn negative_percentages_floor_the_allowed_misses() {
    use serde_json::json;
    for count in 0..=64 {
        for percent in 1..=100 {
            let rule = json!(format!("-{percent}%"));
            assert_eq!(
                minimum_should_match(&rule, count).unwrap(),
                count - count * percent / 100
            );
        }
    }
    assert!(minimum_should_match(&json!("2147483648"), 4).is_err());
    assert!(minimum_should_match(&json!("1<10% 2<20% 5<101%"), 1).is_err());
}
