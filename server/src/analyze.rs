//! Single-string analysis with built-ins or the active index generation.
use super::{ApiError, Catalog, Result, admission, invalid, parse_json, query, valid_name};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
};
use rustsearch_core::analyze::{Analysis, Analyzer};
use std::sync::Arc;

pub(super) async fn handle(
    State(catalog): State<Arc<Catalog>>,
    Path(name): Path<String>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Analysis>> {
    run(catalog, Some(name), options, headers, bytes).await
}

pub(super) async fn global(
    State(catalog): State<Arc<Catalog>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Analysis>> {
    run(catalog, None, options, headers, bytes).await
}

async fn run(
    catalog: Arc<Catalog>,
    name: Option<String>,
    options: Option<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Analysis>> {
    if headers.contains_key("origin")
        || name.as_deref().is_some_and(|n| !valid_name(n))
        || options.is_some_and(|v| !v.is_empty())
    {
        return Err(invalid(
            "invalid analysis target, origin or query parameters",
        ));
    }
    let slot = admission(&catalog.slots, &catalog.waiting, false).await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let input = parse_json(&bytes)?;
        let body = query::object(&input, &["text", "field", "analyzer"])?;
        let text = input["text"]
            .as_str()
            .ok_or_else(|| invalid("expected one text string"))?;
        let analyzer = match (body.get("field"), body.get("analyzer")) {
            (Some(field), None) => Analyzer::Field(query::string(field)?),
            (None, None) => Analyzer::Standard,
            (None, Some(name)) => match query::string(name)? {
                "default" | "standard" => Analyzer::Standard,
                "keyword" => Analyzer::Keyword,
                rustsearch_core::analyze::FOLD_NAME => Analyzer::FoldV1,
                rustsearch_core::analyze::NL_NAME => Analyzer::DutchV1,
                rustsearch_core::analyze::EN_NAME => Analyzer::EnglishV1,
                _ => return Err(invalid("unsupported analyzer")),
            },
            _ => return Err(invalid("choose field or analyzer")),
        };
        let Some(name) = name else {
            return Ok(Json(rustsearch_core::analyze::global(analyzer, text)?));
        };
        let indexes = catalog.indices.read().map_err(|_| ApiError::internal())?;
        let resolved = catalog.aliases.resolve(&name)?;
        let entry = indexes
            .get(resolved.as_ref().unwrap_or(&name))
            .ok_or_else(|| {
                ApiError(
                    StatusCode::NOT_FOUND,
                    "index_not_found_exception",
                    "unknown index".into(),
                )
            })?;
        Ok(Json(entry.read()?.index.analyze(analyzer, text)?))
    })
    .await
    .map_err(|_| ApiError::internal())?
}
