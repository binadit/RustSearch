//! Optional response gzip for bounded, already-materialized JSON bodies.
use super::{ApiError, Result, valid_name};
use axum::{
    Router,
    body::{Body, HttpBody, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
};
use flate2::{Compression, read::GzEncoder};
use std::{io::Read, sync::Arc};
use tokio::sync::Semaphore;

const MIN: u64 = 1024;
const MAX: usize = 16 * 1024 * 1024;

pub(super) fn wrap(router: Router) -> Router {
    router.layer(from_fn_with_state(Arc::new(Semaphore::new(4)), encode))
}

// RFC 9110 qvalue, in thousandths. Invalid weights cannot enable a coding.
fn quality(parameter: &str) -> Option<u16> {
    let (key, value) = parameter.split_once('=')?;
    if !key.trim().eq_ignore_ascii_case("q") {
        return None;
    }
    let value = value.trim();
    let (whole, digits) = value.split_once('.').unwrap_or((value, ""));
    if digits.len() > 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let fraction = digits
        .bytes()
        .zip([100, 10, 1])
        .map(|(b, m)| u16::from(b - b'0') * m)
        .sum::<u16>();
    match whole {
        "0" => Some(fraction),
        "1" if fraction == 0 => Some(1000),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Plain,
    Optional,
    Required,
    Reject,
}

fn choice(headers: &HeaderMap) -> Choice {
    let (mut gzip, mut identity, mut wildcard) = (None, None, None);
    for line in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(line) = line.to_str() else {
            return Choice::Plain;
        };
        for part in line.split(',') {
            let (coding, q) = part.split_once(';').map_or((part, 1000), |(name, param)| {
                (name, quality(param).unwrap_or(0))
            });
            let coding = coding.trim();
            let slot = if coding.eq_ignore_ascii_case("gzip") {
                &mut gzip
            } else if coding.eq_ignore_ascii_case("identity") {
                &mut identity
            } else if coding == "*" {
                &mut wildcard
            } else {
                continue;
            };
            // A repeated coding must not undo an explicit refusal.
            *slot = Some(q.min(slot.unwrap_or(1000)));
        }
    }
    let gzip = gzip.or(wildcard).unwrap_or(0);
    if identity.or(wildcard) == Some(0) {
        if gzip == 0 {
            Choice::Reject
        } else {
            Choice::Required
        }
    } else if gzip == 0 || identity.is_some_and(|q| q > gzip) {
        Choice::Plain
    } else {
        Choice::Optional
    }
}

fn read_only(method: &Method, path: &str) -> bool {
    if *method != Method::POST {
        return *method == Method::GET;
    }
    if path.ends_with("/_search/point_in_time") {
        return false;
    }
    if matches!(
        path,
        "/_index_template/_simulate"
            | "/_mget"
            | "/_msearch"
            | "/_msearch/template"
            | "/_analyze"
            | "/_search"
            | "/_count"
    ) || path
        .strip_prefix("/_index_template/_simulate_index/")
        .or_else(|| path.strip_prefix("/_index_template/_simulate/"))
        .is_some_and(valid_name)
    {
        return true;
    }
    let mut parts = path.split('/').skip(1);
    parts.next().is_some_and(valid_name)
        && matches!(
            parts.next(),
            Some("_search" | "_msearch" | "_count" | "_mget" | "_analyze" | "_explain")
        )
}

fn vary(headers: &mut HeaderMap) {
    if !headers
        .get_all(header::VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .any(|s| s.trim() == "*" || s.trim().eq_ignore_ascii_case("accept-encoding"))
    {
        headers.append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
}

fn rejected() -> Response {
    let mut response = ApiError(
        StatusCode::NOT_ACCEPTABLE,
        "not_acceptable",
        "no acceptable response encoding".into(),
    )
    .into_response();
    vary(response.headers_mut());
    response
}

fn compress(input: &[u8]) -> Option<Vec<u8>> {
    let mut encoder = GzEncoder::new(input, Compression::fast());
    let mut output = Vec::new();
    encoder
        .by_ref()
        .take(MAX as u64)
        .read_to_end(&mut output)
        .ok()?;
    if output.len() == MAX && encoder.read(&mut [0]).ok()? != 0 {
        return None;
    }
    Some(output)
}

async fn encode(State(slots): State<Arc<Semaphore>>, req: Request, next: Next) -> Result<Response> {
    let path = req.uri().path();
    if req.method() == Method::HEAD
        || path.starts_with("/_dashboard")
        || path.starts_with("/_snapshot")
        || path.starts_with("/_rustsearch/")
    {
        return Ok(next.run(req).await);
    }
    let selected = choice(req.headers());
    let required = selected == Choice::Required;
    // Never discover after committing a mutation that we cannot send its result.
    if selected == Choice::Reject
        || (required
            && (!read_only(req.method(), path)
                || path.starts_with("/_search/scroll")
                || (path.ends_with("/_search")
                    && req.uri().query().is_some()
                    && axum::extract::Query::<Vec<(String, String)>>::try_from_uri(req.uri())
                        .is_ok_and(|pairs| pairs.iter().any(|(key, _)| key == "scroll")))))
    {
        return Ok(rejected());
    }
    let mut response = next.run(req).await;
    if !response.status().is_success()
        || response.headers().contains_key(header::CONTENT_ENCODING)
        || !response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
    {
        return Ok(response);
    }
    vary(response.headers_mut());
    if selected == Choice::Plain {
        return Ok(response);
    }
    let Some(size) = response
        .body()
        .size_hint()
        .exact()
        .filter(|n| *n <= MAX as u64)
    else {
        return Ok(if required { rejected() } else { response });
    };
    if !required && size < MIN {
        return Ok(response);
    }
    let Ok(permit) = slots.try_acquire_owned() else {
        if required {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "all gzip encoders busy".into(),
            ));
        }
        return Ok(response);
    };
    let (mut parts, body) = response.into_parts();
    let bytes = to_bytes(body, MAX)
        .await
        .map_err(|_| ApiError::internal())?;
    let input = bytes.clone();
    let encoded = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        compress(&input)
    })
    .await
    .ok()
    .flatten();
    let Some(data) = encoded.filter(|data| required || data.len() < bytes.len()) else {
        return Ok(if required {
            rejected()
        } else {
            Response::from_parts(parts, Body::from(bytes))
        });
    };
    parts.headers.remove(header::TRANSFER_ENCODING);
    parts
        .headers
        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    parts
        .headers
        .insert(header::CONTENT_LENGTH, data.len().into());
    Ok(Response::from_parts(parts, Body::from(data)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use tower::ServiceExt;

    #[tokio::test]
    async fn capacity_and_size_fall_back_only_if_identity_is_acceptable() {
        let slots = Arc::new(Semaphore::new(4));
        let router = Router::new()
            .route(
                "/",
                get(|| async {
                    (
                        [
                            (header::CONTENT_TYPE, "application/json"),
                            (header::VARY, "Origin"),
                        ],
                        " ".repeat(2048),
                    )
                }),
            )
            .route(
                "/oversize",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/json")],
                        " ".repeat(MAX + 1),
                    )
                }),
            )
            .layer(from_fn_with_state(slots.clone(), encode));
        let send = |uri: &str, accept: &str| {
            let req = Request::builder()
                .uri(uri)
                .header(header::ACCEPT_ENCODING, accept)
                .body(Body::empty())
                .unwrap();
            router.clone().oneshot(req)
        };
        let held = slots.clone().try_acquire_many_owned(4).unwrap();
        let response = send("/", "gzip").await.unwrap();
        assert_eq!(response.status(), 200);
        assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
        assert_eq!(
            response
                .headers()
                .get_all(header::VARY)
                .iter()
                .collect::<Vec<_>>(),
            ["Origin", "Accept-Encoding"]
        );
        assert_eq!(send("/", "gzip, identity;q=0").await.unwrap().status(), 429);
        drop(held);
        assert_eq!(
            send("/", "gzip").await.unwrap().headers()[header::CONTENT_ENCODING],
            "gzip"
        );
        assert_eq!(slots.available_permits(), 4);
        let large = send("/oversize", "gzip").await.unwrap();
        assert_eq!(large.status(), 200);
        assert!(large.headers().get(header::CONTENT_ENCODING).is_none());
        drop(large);
        assert_eq!(
            send("/oversize", "gzip,identity;q=0")
                .await
                .unwrap()
                .status(),
            406
        );
    }
}
