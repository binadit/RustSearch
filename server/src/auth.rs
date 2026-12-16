//! CLI trust boundary. Grant exact paths and methods, never a URL prefix.
#[path = "auth/physical.rs"]
mod physical;
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use std::{net::SocketAddr, path::Path, sync::Arc};
use subtle::ConstantTimeEq;

struct Key {
    token: [u8; 64],
    role: Role,
}
const ADMISSION: &str = "/_rustsearch/admission";

enum Role {
    Source(rustsearch_server::SourceGrant),
    Admin,
    Monitor,
    Scoped {
        read: Vec<String>,
        write: Vec<String>,
    },
}

pub struct Access(Option<Vec<Key>>);

impl Access {
    pub fn load(path: Option<&Path>) -> Result<Self, &'static str> {
        let Some(path) = path else {
            return Ok(Self(None));
        };
        let text = read_private_file(path)?;
        let mut keys: Vec<Key> = Vec::new();
        const INVALID: &str = "invalid auth file, expected unique 64-character lowercase hex tokens followed by admin, monitor or source:INDEX:ID:FIELDS or read:INDEX / write:INDEX grants";
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let mut fields = line.split_ascii_whitespace();
            let token: [u8; 64] = fields
                .next()
                .ok_or(INVALID)?
                .as_bytes()
                .try_into()
                .map_err(|_| INVALID)?;
            if !token
                .iter()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
                || keys.len() >= 128
                || keys.iter().any(|k| k.token == token)
            {
                return Err(INVALID);
            }
            let first = fields.next().ok_or(INVALID)?;
            let role = match first {
                value if value.starts_with("source:") => {
                    if fields.next().is_some() {
                        return Err(INVALID);
                    }
                    Role::Source(rustsearch_server::SourceGrant::parse(&value[7..]).ok_or(INVALID)?)
                }
                "admin" | "monitor" => {
                    if fields.next().is_some() {
                        return Err(INVALID);
                    }
                    if first == "admin" {
                        Role::Admin
                    } else {
                        Role::Monitor
                    }
                }
                _ => {
                    let (mut read, mut write) = (vec![], vec![]);
                    for grant in std::iter::once(first).chain(fields) {
                        let (scope, index) = grant.split_once(':').ok_or(INVALID)?;
                        if !valid_index(index) {
                            return Err(INVALID);
                        }
                        match scope {
                            "read" => read.push(index.into()),
                            "write" => write.push(index.into()),
                            _ => return Err(INVALID),
                        }
                    }
                    Role::Scoped { read, write }
                }
            };
            keys.push(Key { token, role });
        }
        if keys.is_empty() {
            return Err(INVALID);
        }
        Ok(Self(Some(keys)))
    }

    pub fn protect(self, router: Router, address: SocketAddr) -> Router {
        router.layer(middleware::from_fn_with_state(
            Arc::new((self, address)),
            authorize,
        ))
    }
}

#[cfg(unix)]
fn read_private_file(path: &Path) -> Result<String, &'static str> {
    use std::{fs, io::Read, os::unix::fs::MetadataExt};
    const ERROR: &str = "auth file must be a readable regular file with mode 0600, at most 64 KiB";
    let before = fs::symlink_metadata(path).map_err(|_| ERROR)?;
    if !before.is_file() || before.mode() & 0o7777 != 0o600 {
        return Err(ERROR);
    }
    let file = fs::File::open(path).map_err(|_| ERROR)?;
    let opened = file.metadata().map_err(|_| ERROR)?;
    if opened.dev() != before.dev()
        || opened.ino() != before.ino()
        || opened.mode() & 0o7777 != 0o600
    {
        return Err(ERROR);
    }
    let mut text = String::new();
    if file
        .take(65537)
        .read_to_string(&mut text)
        .map_err(|_| ERROR)?
        > 65536
    {
        return Err(ERROR);
    }
    Ok(text)
}

#[cfg(not(unix))]
fn read_private_file(_: &Path) -> Result<String, &'static str> {
    Err("auth file permissions require Unix")
}

fn valid_index(index: &str) -> bool {
    index != "healthz"
        && index.len() <= 128
        && index.starts_with(|c: char| c.is_ascii_alphanumeric())
        && index
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-.".contains(&c))
}

impl Role {
    fn permits(&self, method: &Method, path: &str, public: bool) -> bool {
        let (read, write) = match self {
            Self::Admin => return true,
            Self::Source(grant) => return method == Method::GET && grant.matches(path),
            Self::Monitor => {
                return path == ADMISSION && matches!(*method, Method::GET | Method::HEAD);
            }
            Self::Scoped { .. } if public => return true,
            Self::Scoped { read, write } => (read, write),
        };
        // Axum percent-decodes path captures. Require a canonical ASCII index
        // before any comparison so the authorized name is unambiguous.
        let mut segments = path.split('/');
        let (Some(""), Some(index)) = (segments.next(), segments.next()) else {
            return false;
        };
        if !valid_index(index) {
            return false;
        }
        let route = (segments.next(), segments.next(), segments.next());
        if segments.next().is_some() {
            return false;
        }
        let grants = match (method, route) {
            (&Method::GET, (Some("_mapping"), Some("field"), Some(_))) => read,
            (&Method::GET | &Method::HEAD, (None | Some("_mapping" | "_mappings"), None, None))
            | (&Method::GET | &Method::HEAD, (Some("_stats"), Some("docs"), None))
            | (&Method::GET | &Method::HEAD | &Method::POST, (Some("_explain"), Some(_), None))
            | (&Method::GET | &Method::HEAD, (Some("_doc" | "_source"), Some(_), None))
            | (
                &Method::GET | &Method::HEAD | &Method::POST,
                (Some("_search" | "_count" | "_mget" | "_msearch" | "_analyze"), None, None),
            ) => read,
            (&Method::GET | &Method::POST, (Some("_refresh"), None, None))
            | (&Method::POST, (Some("_doc"), None, None))
            | (&Method::POST | &Method::PUT, (Some("_create"), Some(_), None))
            | (&Method::PUT | &Method::DELETE, (Some("_doc"), Some(_), None))
            | (&Method::POST, (Some("_update"), Some(_), None))
            | (&Method::PUT | &Method::POST, (Some("_bulk"), None, None)) => write,
            _ => return false,
        };
        grants.iter().any(|name| name == index)
    }
}

fn bearer(headers: &HeaderMap) -> Option<&[u8]> {
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = auth.next()?.to_str().ok()?.split_once(' ')?;
    (auth.next().is_none() && scheme.eq_ignore_ascii_case("Bearer") && token.len() == 64)
        .then_some(token.as_bytes())
}

fn local_request(req: &Request, address: SocketAddr) -> bool {
    let mut hosts = req.headers().get_all(header::HOST).iter();
    let Some(host) = hosts.next().and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if hosts.next().is_some() || req.uri().authority().is_some_and(|a| a.as_str() != host) {
        return false;
    }
    let port = address.port();
    let local = host.parse::<SocketAddr>().is_ok_and(|a| a == address)
        || host
            .strip_prefix("localhost:")
            .and_then(|p| p.parse::<u16>().ok())
            == Some(port)
        || (port == 80 && (host == "localhost" || host == "127.0.0.1" || host == "[::1]"));
    if !local {
        return false;
    }
    let mut origins = req.headers().get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    origins.next().is_none()
        && origin.to_str().ok().and_then(|s| s.strip_prefix("http://")) == Some(host)
        && (*req.method() == Method::GET
            || *req.method() == Method::HEAD
            || (*req.method() == Method::POST
                && req
                    .uri()
                    .path()
                    .strip_prefix('/')
                    .and_then(|p| p.strip_suffix("/_search"))
                    .is_some_and(valid_index)))
}

async fn authorize(
    State(state): State<Arc<(Access, SocketAddr)>>,
    req: Request,
    next: Next,
) -> Response {
    let (access, address) = &*state;
    let mut response = authorize_request(access, *address, req, next).await;
    if access.0.is_some() {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    }
    response
}

async fn authorize_request(
    access: &Access,
    address: SocketAddr,
    mut req: Request,
    next: Next,
) -> Response {
    if !local_request(&req, address) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let path = req.uri().path();
    let public = matches!(*req.method(), Method::GET | Method::HEAD)
        && matches!(
            path,
            "/_dashboard" | "/_dashboard/app.css" | "/_dashboard/app.js"
        );
    let mut projected = false;
    let physical = req.headers().contains_key(physical::HEADER);
    if physical && (access.0.is_none() || public) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Static assets remain anonymous when no credential is presented.
    // An explicit monitor token must pass the same narrow allowlist everywhere.
    if let Some(keys) = &access.0
        && (!public || req.headers().contains_key(header::AUTHORIZATION))
    {
        let key = bearer(req.headers()).and_then(|token| {
            keys.iter()
                .enumerate()
                .find(|(_, k)| bool::from(k.token.as_slice().ct_eq(token)))
        });
        let Some((ordinal, key)) = key else {
            return (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
            )
                .into_response();
        };
        if !key.role.permits(req.method(), path, public)
            || (physical && !physical::allowed(&req, &key.role))
            || (!public
                && !matches!(key.role, Role::Admin)
                && req.uri().query().is_some()
                && axum::extract::Query::<Vec<(String, String)>>::try_from_uri(req.uri())
                    .is_ok_and(|pairs| {
                        pairs.iter().any(|(key, _)| {
                            matches!(key.as_str(), "pipeline" | "search_pipeline" | "scroll")
                        })
                    }))
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        if let Role::Source(grant) = &key.role {
            if req.uri().query().is_some() {
                return StatusCode::FORBIDDEN.into_response();
            }
            req.extensions_mut().insert(grant.clone());
            projected = true;
        } else if path == ADMISSION {
            // Only admin and monitor can pass permits() on this exact path.
            req.extensions_mut()
                .insert(rustsearch_server::AdminAdmission);
        } else if !public {
            req.extensions_mut()
                .insert(rustsearch_server::PitOwner(ordinal));
            if matches!(key.role, Role::Scoped { .. }) {
                req.extensions_mut().insert(rustsearch_server::ScopedGrant);
            }
        }
    }
    req.headers_mut().remove(header::AUTHORIZATION);
    req.headers_mut().remove(header::ORIGIN);
    let mut response = next.run(req).await;
    if projected
        && response
            .extensions()
            .get::<rustsearch_server::ProjectedSource>()
            .is_none()
    {
        let status = match response.status() {
            StatusCode::TOO_MANY_REQUESTS => StatusCode::TOO_MANY_REQUESTS,
            status if status.is_server_error() => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::FORBIDDEN,
        };
        return status.into_response();
    }
    if physical && response.status() == StatusCode::OK {
        response
            .headers_mut()
            .insert(physical::HEADER, header::HeaderValue::from_static("v1"));
    }
    response
}
