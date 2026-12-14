//! Strict field weights for multi_match. Single-field match names stay literal.
use super::{Error, Result};
use std::collections::BTreeSet;
use tantivy::{
    Term,
    query::{BoostQuery, Query, TermQuery},
    schema::IndexRecordOption,
};

fn factor(s: &str) -> Result<f32> {
    let bad = || {
        Error::Invalid(
            "expected a decimal field weight from 0.001 through 100, with up to 3 decimal places"
                .into(),
        )
    };
    let digits =
        |part: &str| (1..=3).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit());
    let (whole, fraction) = s.split_once('.').map_or((s, None), |(a, b)| (a, Some(b)));
    if !digits(whole) || fraction.is_some_and(|decimal| !digits(decimal)) {
        return Err(bad());
    }
    s.parse::<f32>()
        .ok()
        .filter(|n| (0.001..=100.0).contains(n))
        .ok_or_else(bad)
}

pub(super) fn fields(input: &[String]) -> Result<Option<Vec<(&str, f32)>>> {
    if input.len() > 256 {
        return Err(Error::Invalid("query too large".into()));
    }
    if !input.iter().any(|name| name.contains('^')) {
        return Ok(None);
    }
    let mut names = BTreeSet::new();
    let mut output = Vec::with_capacity(input.len());
    for name in input {
        let (field, weight) = match name.split_once('^') {
            Some((field, value)) => (field, factor(value)?),
            None => (name.as_str(), 1.0),
        };
        if field.is_empty() || field.len() > 128 || !names.insert(field) {
            return Err(Error::Invalid(
                "expected distinct field names in weighted multi_match".into(),
            ));
        }
        output.push((field, weight));
    }
    Ok(Some(output))
}

pub(super) fn term(term: Term, record: IndexRecordOption, weight: f32) -> Box<dyn Query> {
    let inner = Box::new(TermQuery::new(term, record));
    if weight == 1.0 {
        inner
    } else {
        Box::new(BoostQuery::new(inner, weight))
    }
}
