use super::{
    Result, invalid,
    query::{object, single},
};
use rustsearch_core::Knn;
use serde_json::Value;

pub(super) fn parse(body: &Value) -> Result<Knn<'_>> {
    let request = object(body, &["size", "query"])?;
    object(&body["query"], &["knn"])?;
    let (field, spec) = single(&body["query"]["knn"])?;
    let params = object(spec, &["vector", "k", "filter"])?;
    let number = |v: &Value| {
        v.as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| invalid("expected nonnegative integer"))
    };
    let k = number(&spec["k"])?;
    let size = request
        .get("size")
        .map(number)
        .transpose()?
        .unwrap_or(k.min(10));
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
