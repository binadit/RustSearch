//! Optional narrowing for local clients which must never follow an alias.
//! The normal grant check still applies. Confirm only a successful response.
use super::Role;
use axum::{extract::Request, http::Method};

pub(super) const HEADER: &str = "x-rustsearch-physical-read";

pub(super) fn allowed(req: &Request, role: &Role) -> bool {
    let Role::Scoped { read, write } = role else {
        return false;
    };
    let [index] = read.as_slice() else {
        return false;
    };
    let mut values = req.headers().get_all(HEADER).iter();
    write.is_empty()
        && req.method() == Method::POST
        && req.uri().query().is_none()
        && req
            .uri()
            .path()
            .strip_prefix('/')
            .and_then(|path| path.split_once('/'))
            .is_some_and(|(target, action)| {
                target == index && matches!(action, "_search" | "_count")
            })
        && values.next().is_some_and(|v| v == "v1")
        && values.next().is_none()
}
