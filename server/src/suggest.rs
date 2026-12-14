//! Standalone suggestions carry no document hits.
use super::{Index, Result, invalid, query};
use serde_json::{Value, json};
use std::time::Instant;

pub(super) fn run(
    index: &Index,
    body: &Value,
    start: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<Value> {
    let opts = query::object(body, &["size", "suggest"])?;
    if opts.get("size").is_some_and(|s| s.as_u64() != Some(0)) {
        return Err(invalid("suggest requires size zero or omitted"));
    }
    let (name, spec) = query::single(&body["suggest"])?;
    if !(1..=64).contains(&name.len())
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(invalid("invalid suggestion name"));
    }
    query::object(spec, &["text", "term"])?;
    let term = query::object(
        &spec["term"],
        &[
            "field",
            "size",
            "max_edits",
            "prefix_length",
            "suggest_mode",
        ],
    )?;
    if term
        .get("suggest_mode")
        .is_some_and(|mode| mode != "missing")
    {
        return Err(invalid("only missing term suggestions are supported"));
    }
    let number = |key: &str, default: u8| -> Result<u8> {
        term.get(key)
            .map(|v| {
                v.as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(|| invalid("invalid suggestion limit"))
            })
            .unwrap_or(Ok(default))
    };
    let result = index.suggest_term(
        query::string(&spec["term"]["field"])?,
        query::string(&spec["text"])?,
        usize::from(number("size", 5)?),
        number("max_edits", 2)?,
        usize::from(number("prefix_length", 1)?),
        cancelled,
    )?;
    Ok(json!({
        "took":start.elapsed().as_millis(),"timed_out":false,"_shards":super::shards(),
        "_rustsearch":{"approximate":true},
        "hits":{"total":{"value":0,"relation":"eq"},"max_score":null,"hits":[]},
        "suggest":{(name):[result]}
    }))
}
