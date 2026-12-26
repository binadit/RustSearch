//! Single-member request gzip. CLI authorization wraps this layer. Plain bodies
//! keep the existing Axum extraction path and do not consume decoder capacity.
use super::{ApiError, Result, invalid};
use axum::{
    Router,
    body::{Body, HttpBody, to_bytes},
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::Response,
};
use flate2::bufread::GzDecoder;
use std::{io::Read, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

pub(super) fn wrap(router: Router) -> Router {
    router.layer(from_fn_with_state(Arc::new(Semaphore::new(4)), decode))
}

fn too_large() -> ApiError {
    ApiError(
        StatusCode::PAYLOAD_TOO_LARGE,
        "content_too_long_exception",
        "compressed or expanded request exceeds route limit".into(),
    )
}

fn unsupported() -> ApiError {
    ApiError(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported_content_encoding",
        "expected a single gzip or identity encoding".into(),
    )
}

// Apply the route's limit to the wire body and during inflation, before the
// existing DefaultBodyLimit layers independently check the final body.
fn limit(path: &str) -> usize {
    match path {
        "/_search" => 16 * 1024,
        _ if path == "/_snapshot" || path.starts_with("/_snapshot/") => 16 * 1024,
        _ if path.starts_with("/_search/scroll") || path.starts_with("/_tasks") => 1024,
        "/_flush" | "/_forcemerge" | "/_segments" | "/_field_caps" => 1024,
        _ if path.ends_with("/_search/point_in_time") => 1024,
        "/_analyze" | "/_count" => 65536,
        _ if path == "/_cat/indices" || path.starts_with("/_cat/indices/") => 1024,
        "/_reindex" => 16 * 1024,
        _ if path.starts_with("/_search/pipeline") => 16 * 1024,
        "/_msearch" | "/_msearch/template" | "/_mtermvectors" => 1024 * 1024,
        _ if path.starts_with("/_render/template") || path.starts_with("/_scripts/") => 65536,
        _ if path.ends_with("/_search/template") => 65536,
        _ if path.starts_with("/_ingest/") => 1024 * 1024,
        _ if path.starts_with("/_rustsearch/streams/") => 1024,
        "/_mapping" | "/_mappings" | "/_refresh" | "/_data_stream" | "/_rustsearch/admission" => {
            1024
        }
        _ if path.starts_with("/_data_stream/") => 1024,
        "/_aliases" => 128 * 1024,
        "/_component_template" | "/_index_template" => 1024,
        _ if path.starts_with("/_index_template/_simulate_index/") => 1024,
        _ if path.starts_with("/_component_template/") || path.starts_with("/_index_template/") => {
            128 * 1024
        }
        "/_alias" => 1024,
        _ if path.starts_with("/_alias/") || path.starts_with("/_aliases/") => 1024,
        _ => match path.split('/').nth(2) {
            Some(
                "_alias" | "_aliases" | "_block" | "_clone" | "_close" | "_open" | "_flush"
                | "_forcemerge" | "_segments" | "_settings",
            ) => 1024,
            Some("_rollover") => 128 * 1024,
            Some("_analyze" | "_termvectors") => 65536,
            Some("_msearch" | "_rank_eval" | "_mtermvectors") => 1024 * 1024,
            _ => 8 * 1024 * 1024,
        },
    }
}

fn inflate(bytes: &[u8], max: usize) -> Result<Vec<u8>> {
    let bad_gzip = || invalid("invalid gzip body or trailing data");
    let mut decoder = GzDecoder::new(bytes);
    // Never allocate from the untrusted gzip trailer's declared size. Read
    // through EOF even at the exact limit to verify the checksum and length.
    let mut output = Vec::new();
    decoder
        .by_ref()
        .take(max as u64)
        .read_to_end(&mut output)
        .map_err(|_| bad_gzip())?;
    if decoder.read(&mut [0]).map_err(|_| bad_gzip())? != 0 {
        return Err(too_large());
    }
    if !decoder.into_inner().is_empty() {
        return Err(bad_gzip());
    }
    Ok(output)
}

// As with the reference JSON API, the media type selects the decoder.
// Parameters such as compatible-with do not select a different wire contract.
fn validate_media(request: &Request) -> Result<()> {
    if request.body().is_end_stream() {
        return Ok(());
    }
    let mut values = request.headers().get_all(header::CONTENT_TYPE).iter();
    let Some(value) = values.next() else {
        // Preserve existing headerless local callers.
        return Ok(());
    };
    let kind = value
        .to_str()
        .ok()
        .and_then(|s| s.split(';').next())
        .unwrap_or_default()
        .trim();
    if values.next().is_some()
        || ![
            "application/json",
            "application/x-ndjson",
            "application/vnd.opensearch+json",
            "application/vnd.opensearch+x-ndjson",
        ]
        .iter()
        .any(|allowed| kind.eq_ignore_ascii_case(allowed))
    {
        return Err(ApiError(
            StatusCode::NOT_ACCEPTABLE,
            "content_type_exception",
            "unsupported or repeated Content-Type".into(),
        ));
    }
    Ok(())
}

async fn decode(
    State(slots): State<Arc<Semaphore>>,
    request: Request,
    next: Next,
) -> Result<Response> {
    validate_media(&request)?;
    let mut headers = request.headers().get_all(header::CONTENT_ENCODING).iter();
    let Some(encoding) = headers.next() else {
        return Ok(next.run(request).await);
    };
    if headers.next().is_some() {
        return Err(unsupported());
    }
    if encoding.as_bytes().eq_ignore_ascii_case(b"identity") {
        return Ok(next.run(request).await);
    }
    if !encoding.as_bytes().eq_ignore_ascii_case(b"gzip")
        || request.uri().path().starts_with("/_dashboard")
    {
        return Err(unsupported());
    }

    // Isolate upload/decoder pressure from the normal query admission limit.
    let permit = slots.try_acquire_owned().map_err(|_| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "busy",
            "all gzip decoders busy".into(),
        )
    })?;
    let (mut parts, body) = request.into_parts();
    let max = limit(parts.uri.path());
    let bytes = tokio::time::timeout(Duration::from_secs(30), to_bytes(body, max))
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::REQUEST_TIMEOUT,
                "request_timeout",
                "gzip upload timeout".into(),
            )
        })?
        .map_err(|_| too_large())?;
    let output = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        inflate(&bytes, max)
    })
    .await
    .map_err(|_| ApiError::internal())??;
    parts.headers.remove(header::CONTENT_ENCODING);
    parts.headers.remove(header::TRANSFER_ENCODING);
    parts
        .headers
        .insert(header::CONTENT_LENGTH, output.len().into());
    Ok(next
        .run(Request::from_parts(parts, Body::from(output)))
        .await)
}
