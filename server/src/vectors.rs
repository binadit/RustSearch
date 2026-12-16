use super::{
    Result, invalid,
    query::{object, single},
};
use rustsearch_core::Knn;
use serde_json::Value;

pub(super) fn parse(body: &Value) -> Result<Knn<'_>> {
    let request = object(body, &["size", "query"])?;
    object(&body["query"], &["knn"])?;
    parse_knn(request.get("size"), &body["query"]["knn"])
}

pub(super) fn rrf(body: &Value) -> Result<(Knn<'_>, (&str, &str))> {
    let request = object(body, &["size", "query"])?;
    object(&body["query"], &["rustsearch_rrf"])?;
    let spec = &body["query"]["rustsearch_rrf"];
    object(spec, &["text", "knn"])?;
    let (field, text) = single(&spec["text"])?;
    let text = super::query::string(text)?;
    Ok((parse_knn(request.get("size"), &spec["knn"])?, (field, text)))
}

fn parse_knn<'a>(size: Option<&Value>, knn: &'a Value) -> Result<Knn<'a>> {
    let (field, spec) = single(knn)?;
    let params = object(spec, &["vector", "k", "filter"])?;
    let number = |v: &Value| {
        v.as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| invalid("expected nonnegative integer"))
    };
    let k = number(&spec["k"])?;
    let size = size.map(number).transpose()?.unwrap_or(k.min(10));
    let filter = if let Some(value) = params.get("filter") {
        object(value, &["term"])?;
        Some(single(&value["term"])?)
    } else {
        None
    };
    Ok(Knn {
        field,
        vector: &spec["vector"],
        k,
        size,
        filter,
    })
}
