//! Scoped and administrative multi-search. Validate every header and query before execution.
//! Hold one admission slot per batch and at most one materialized result at once.
use super::{ApiError, Catalog, Result, admission, invalid, parse_json, query, valid_name};
use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, Write},
    sync::Arc,
    time::Instant,
};

pub(super) async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Path(name): Path<String>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    dispatch(catalog, Some(name), options, headers, bytes).await
}

/// Administrative route. Each NDJSON pair must carry its own explicit target.
pub(super) async fn global(
    State(catalog): State<Arc<Catalog>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    dispatch(catalog, None, options, headers, bytes).await
}

pub(super) async fn dispatch(
    catalog: Arc<Catalog>,
    scope: Option<String>,
    options: Option<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    if headers.contains_key("origin")
        || scope.as_ref().is_some_and(|name| !valid_name(name))
        || options.is_some_and(|s| !s.is_empty())
    {
        return Err(invalid("expected a local multi-search without parameters"));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, bytes.len() <= 65536).await?;
    super::worker(slot, move |cancelled| {
        run(&catalog, scope.as_deref(), &bytes, cancelled)
    })
    .await
}

fn run(
    catalog: &Catalog,
    scope: Option<&str>,
    bytes: &[u8],
    cancelled: impl Fn() -> bool,
) -> Result<Response> {
    let start = Instant::now();
    if !bytes.ends_with(b"\n") {
        return Err(invalid("expected NDJSON with a final newline"));
    }
    let mut lines = std::str::from_utf8(bytes)
        .map_err(|_| invalid("expected UTF-8 NDJSON"))?
        .lines();
    let mut searches = Vec::new();
    let mut targets = BTreeMap::new();
    while let Some(header) = lines.next() {
        if cancelled() {
            return Err(ApiError::internal());
        }
        if searches.len() >= 32 {
            return Err(invalid("at most 32 searches per request"));
        }
        let metadata = parse_json(header.as_bytes())?;
        let fields = query::object(&metadata, &["index"])?;
        let specified = fields.get("index").map(query::string).transpose()?;
        let name = match (scope, specified) {
            (Some(name), Some(target)) if target != name => {
                return Err(ApiError(
                    StatusCode::FORBIDDEN,
                    "security_exception",
                    "multi-search cannot change the target index".into(),
                ));
            }
            (Some(name), _) => name,
            (None, Some(target)) if valid_name(target) => target,
            _ => return Err(invalid("expected one exact index per multi-search header")),
        };
        // JSON object decoding collapses duplicate keys. Neither the only
        // permitted key nor a valid exact index name can contain a comma.
        if header.contains(',') {
            return Err(invalid("duplicate multi-search target"));
        }
        let line = lines.next().ok_or_else(|| invalid("missing search body"))?;
        let mut body = parse_json(line.as_bytes())?;
        let source = super::source_filter::Filter::take(&mut body)?;
        let revision = super::hit_revision::Wanted::take(&mut body)?;
        let query = query::parse(&body, false)?;
        targets.entry(name.to_owned()).or_insert(None);
        searches.push((name.to_owned(), query, (source, revision)));
    }
    // Resolve only after validating every header. Pin each logical target
    // once, even if an alias switches while the batch is executing.
    let indexes = catalog.indices.read().map_err(|_| ApiError::internal())?;
    let aliases = catalog.aliases.read()?;
    for (name, target) in &mut targets {
        *target = aliases.single(name)?.cloned();
    }
    drop(aliases);
    collect(
        searches,
        start,
        &cancelled,
        |(logical, (query, aggs), (source, revision))| {
            let name = targets
                .get(&logical)
                .and_then(Option::as_deref)
                .unwrap_or(&logical);
            let now = Instant::now();
            let result = {
                let entry = indexes
                    .get(name)
                    .ok_or_else(|| catalog.absent(name, "unknown index"))?;
                entry
                    .read()?
                    .index
                    .search_with_long_keys(&query, &cancelled)?
            };
            let revision = revision.note(&result);
            let mut out = query::output(&query, name, result, aggs, now.elapsed().as_millis())?;
            revision.apply(&mut out)?;
            source.apply(&mut out)?;
            Ok(out)
        },
    )
}

const MAX_BYTES: usize = 16 * 1024 * 1024;
struct Output(Vec<u8>);
impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_BYTES - self.0.len() {
            return Err(io::Error::other("multi-search response limit exceeded"));
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn collect<T>(
    searches: Vec<T>,
    start: Instant,
    cancelled: impl Fn() -> bool,
    mut execute: impl FnMut(T) -> Result<Value>,
) -> Result<Response> {
    let too_large = || {
        ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "content_too_long_exception",
            "multi-search response exceeds 16 MiB, request fewer hits".into(),
        )
    };
    let mut out = Output(br#"{"responses":["#.to_vec());
    for (i, search) in searches.into_iter().enumerate() {
        if cancelled() {
            return Err(ApiError::internal());
        }
        let result = execute(search);
        if cancelled() {
            return Err(ApiError::internal());
        }
        let row = match result {
            Ok(mut value) => {
                value
                    .as_object_mut()
                    .ok_or_else(ApiError::internal)?
                    .insert("status".into(), json!(200));
                value
            }
            Err(ApiError(code, kind, reason)) => {
                json!({"status":code.as_u16(),"error":{"type":kind,"reason":reason}})
            }
        };
        if i != 0 {
            out.write_all(b",").map_err(|_| too_large())?;
        }
        serde_json::to_writer(&mut out, &row).map_err(|_| too_large())?;
    }
    write!(&mut out, "],\"took\":{}}}", start.elapsed().as_millis()).map_err(|_| too_large())?;
    Ok(([(header::CONTENT_TYPE, "application/json")], out.0).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    #[test]
    fn cancellation_stops_after_the_current_search() {
        let calls = Cell::new(0);
        let result = collect(
            vec![(); 3],
            Instant::now(),
            || calls.get() > 0,
            |()| {
                calls.set(calls.get() + 1);
                Ok(json!({}))
            },
        );
        assert!(result.is_err());
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn response_cap_includes_envelope_and_stops_later_searches() {
        let mut calls = 0;
        let result = collect(
            vec![(); 3],
            Instant::now(),
            || false,
            |()| {
                calls += 1;
                Ok(json!({"value":"x".repeat(MAX_BYTES/2)}))
            },
        );
        assert_eq!(result.unwrap_err().0, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(calls, 2);
    }
}
