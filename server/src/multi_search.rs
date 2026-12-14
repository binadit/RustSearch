//! Sorted pages across physical indexes or a stream, without score merging.
use super::{ApiError, Entry, Result, invalid, query};
use rustsearch_core::{Clause, Index, Search};
use serde_json::{Value, json};
use std::time::Instant;

pub(super) fn parse(mut body: Value) -> Result<(Search, usize)> {
    let fields = query::object(&body, &["sort", "from", "size", "query"])?;
    if let Some(clause) = fields.get("query") {
        let (kind, options) = query::single(clause)?;
        match kind {
            "match_all" => {
                query::object(options, &[])?;
            }
            "term" => {
                let (name, value) = query::single(options)?;
                if name.len() > 128 || value.as_str().is_none_or(|v| v.len() > 8192) {
                    return Err(invalid(
                        "expected one keyword string of up to 8192 UTF-8 bytes",
                    ));
                }
            }
            _ => {
                return Err(invalid(
                    "sorted multi-index search requires match_all or one keyword term",
                ));
            }
        }
    }
    let keys = body["sort"].as_array().map_or(1, Vec::len);
    if keys == 3 {
        let tie = body["sort"]
            .as_array_mut()
            .and_then(Vec::pop)
            .ok_or_else(ApiError::internal)?;
        let (name, direction) = query::single(&tie)?;
        if name != "_index" || !(direction == "asc" || *direction == json!({"order":"asc"})) {
            return Err(invalid("expected ascending _index as third sort field"));
        }
    }
    let (request, _) = query::parse(&body, false)?;
    if request.sort.is_none() {
        return Err(invalid("multi-index search requires an explicit sort"));
    }
    Ok((request, keys))
}

pub(super) fn page(
    mut entries: Vec<(&str, &Entry)>,
    request: Search,
    keys: usize,
    start: Instant,
    stream: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Value> {
    let sort = request.sort.as_ref().ok_or_else(ApiError::internal)?;
    // Acquire generation guards in a fixed order even when the caller
    // reverses the targets. Keep the corresponding readers alive through fetch.
    entries.sort_unstable_by_key(|(name, _)| *name);
    let active = entries
        .iter()
        .map(|(name, entry)| Ok((*name, entry.read()?)))
        .collect::<Result<Vec<_>>>()?;
    let readers = active
        .iter()
        .map(|(name, generation)| (*name, &generation.index))
        .collect::<Vec<_>>();
    let timestamp = stream && sort.field == "@timestamp";
    let filter = match request.boolean.as_ref().map(|b| b.must.as_slice()) {
        None | Some([Clause::All]) => None,
        Some([Clause::Condition(name, Value::String(value))]) => {
            Some((name.as_str(), value.as_str()))
        }
        _ => return Err(invalid("unsupported multi-index filter")),
    };
    let (total, hits) = if let Some(term) = filter {
        Index::multi_keyword_page(
            &readers,
            sort,
            request.from,
            request.size,
            term,
            timestamp,
            cancelled,
        )?
    } else if timestamp {
        Index::stream_time_page(&readers, sort, request.from, request.size, cancelled)?
    } else {
        Index::multi_match_all(&readers, sort, request.from, request.size, cancelled)?
    };
    let shards = readers.len();
    let mut rows = Vec::with_capacity(hits.len());
    for (name, hit) in hits {
        let (key, id) = hit.sort.ok_or_else(ApiError::internal)?;
        let mut row = json!({"_index":name,"_id":id,"_score":null});
        row["sort"] = match keys {
            1 => json!([key]),
            2 => json!([key, id]),
            _ => json!([key, id, name]),
        };
        row["_source"] = hit.source;
        rows.push(row);
    }
    let mut out = json!({"took":start.elapsed().as_millis(),"timed_out":false,"_shards":{"total":shards,"successful":shards,"failed":0},"hits":{"total":{"value":total,"relation":"eq"},"max_score":null}});
    out["hits"]["hits"] = Value::Array(rows);
    Ok(out)
}
