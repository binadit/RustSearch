//! Per-catalog admission statistics. The uncontended path only takes a permit.
use super::{ApiError, Catalog, Result, invalid};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::StatusCode,
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(super) const WORKERS: usize = 16;
pub(super) const QUEUE: usize = 160;
const TIMEOUT_MS: u64 = 250;

/// Permission for this report only. The CLI grants it to admins and monitors.
/// The embedded router requires an explicit grant, even for a PIT owner.
#[derive(Clone)]
pub struct AdminAdmission;

pub(super) struct Waiting {
    permits: Semaphore,
    nonqueueable: AtomicU64,
    queue_full: AtomicU64,
    timeout: AtomicU64,
}

impl Waiting {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            permits: Semaphore::new(capacity),
            nonqueueable: AtomicU64::new(0),
            queue_full: AtomicU64::new(0),
            timeout: AtomicU64::new(0),
        }
    }

    pub(super) fn available_permits(&self) -> usize {
        self.permits.available_permits()
    }
}

fn rejected(counter: &AtomicU64) -> ApiError {
    counter.fetch_add(1, Relaxed);
    ApiError(
        StatusCode::TOO_MANY_REQUESTS,
        "busy",
        "all workers busy".into(),
    )
}

// Acquire both atomically so concurrent writers cannot all observe the same
// spare slot. Return one immediately and keep one through worker completion.
pub(super) fn indexing(c: &Catalog) -> Result<OwnedSemaphorePermit> {
    let mut pair = c.slots.clone().try_acquire_many_owned(2).map_err(|_| {
        c.waiting.nonqueueable.fetch_add(1, Relaxed);
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "busy",
            "insufficient indexing capacity".into(),
        )
    })?;
    pair.split(1).ok_or_else(ApiError::internal)
}

// Never queue bulk writes behind searches or retain large bodies while waiting.
pub(super) async fn admission(
    slots: &Arc<Semaphore>,
    waiting: &Waiting,
    queueable: bool,
) -> Result<OwnedSemaphorePermit> {
    if let Ok(slot) = slots.clone().try_acquire_owned() {
        return Ok(slot);
    }
    if !queueable {
        return Err(rejected(&waiting.nonqueueable));
    }
    let _waiting = waiting
        .permits
        .try_acquire()
        .map_err(|_| rejected(&waiting.queue_full))?;
    tokio::time::timeout(
        std::time::Duration::from_millis(TIMEOUT_MS),
        slots.clone().acquire_owned(),
    )
    .await
    .map_err(|_| rejected(&waiting.timeout))?
    .map_err(|_| ApiError::internal())
}

// Avoid consuming or waiting for the capacity being inspected.
pub(super) async fn report(
    State(c): State<Arc<Catalog>>,
    permission: Option<Extension<AdminAdmission>>,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Result<Json<Value>> {
    if permission.is_none() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden",
            "authenticated admin or monitor required".into(),
        ));
    }
    if query.is_some_and(|s| !s.is_empty()) || !body.is_empty() {
        return Err(invalid("admission statistics accept no parameters or body"));
    }
    let queue = &c.waiting;
    Ok(Json(json!({
        "worker_limit":WORKERS,
        "workers_in_use":WORKERS-c.slots.available_permits(),
        "queue_limit":QUEUE,
        "waiting":QUEUE-queue.available_permits(),
        "wait_timeout_ms":TIMEOUT_MS,
        "rejected":{
            "nonqueueable":queue.nonqueueable.load(Relaxed),
            "queue_full":queue.queue_full.load(Relaxed),
            "timeout":queue.timeout.load(Relaxed)
        }
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{load_catalog, router};
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    async fn assert_snapshot(app: &Router, busy: usize, waiting: usize, rejected: [u64; 3]) {
        let request = Request::builder()
            .uri("/_rustsearch/admission")
            .extension(AdminAdmission)
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 200);
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({
                "worker_limit":16,"workers_in_use":busy,
                "queue_limit":160,"waiting":waiting,"wait_timeout_ms":250,
                "rejected":{"nonqueueable":rejected[0],"queue_full":rejected[1],"timeout":rejected[2]}
            })
        );
    }

    async fn search_status(app: &Router) -> StatusCode {
        let request = Request::builder()
            .uri("/probe/_search")
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn readable_during_saturation_and_after_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let c = load_catalog(dir.path(), None, None, None).unwrap();
        let app = router(c.clone());
        let seed = Request::builder()
            .method("PUT")
            .uri("/probe/_doc/a")
            .body(Body::from(r#"{"text":"private fixture"}"#))
            .unwrap();
        assert_eq!(app.clone().oneshot(seed).await.unwrap().status(), 201);
        assert_snapshot(&app, 0, 0, [0, 0, 0]).await;
        let workers = c.slots.try_acquire_many(16).unwrap();
        let full = c.waiting.permits.try_acquire_many(160).unwrap();
        assert_eq!(search_status(&app).await, 429);
        let request = Request::builder()
            .uri("/probe/_mapping")
            .body(Body::empty())
            .unwrap();
        assert_eq!(app.clone().oneshot(request).await.unwrap().status(), 429);
        assert_snapshot(&app, 16, 160, [1, 1, 0]).await;
        drop(full);
        {
            // Poll once, then simulate a disconnected caller. No rejection.
            let mut pending = std::pin::pin!(search_status(&app));
            tokio::select! {
                biased;
                _=&mut pending=>panic!("expected a queued request"),
                _=std::future::ready(())=>{}
            }
            assert_snapshot(&app, 16, 1, [1, 1, 0]).await;
        }
        assert_snapshot(&app, 16, 0, [1, 1, 0]).await;
        assert_eq!(search_status(&app).await, 429);
        assert_snapshot(&app, 16, 0, [1, 1, 1]).await;
        drop(workers);
        assert_eq!(search_status(&app).await, 200);
        assert_snapshot(&app, 0, 0, [1, 1, 1]).await;
        drop(app);
        drop(c);
        assert_snapshot(&crate::app(dir.path()).unwrap(), 0, 0, [0, 0, 0]).await;
    }

    #[tokio::test]
    async fn last_slot_stays_available_to_search_during_indexing() {
        let dir = tempfile::tempdir().unwrap();
        let c = load_catalog(dir.path(), None, None, None).unwrap();
        let app = router(c.clone());
        let send = |method: &str, uri: &str, body: &'static str| {
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::from(body))
                .unwrap();
            app.clone().oneshot(req)
        };
        let held: Vec<_> = (0..14)
            .map(|_| indexing(&c).unwrap_or_else(|_| panic!("expected indexing capacity")))
            .collect();
        assert_eq!(
            send("PUT", "/probe/_doc/a", r#"{"title":"one"}"#)
                .await
                .unwrap()
                .status(),
            201
        );
        let last_writer = indexing(&c).unwrap_or_else(|_| panic!("expected indexing capacity"));
        for (i, (method, path, data)) in [
            ("PUT", "/probe/_doc/b", "{}"),
            ("POST", "/probe/_create/b", "{}"),
            ("DELETE", "/probe/_doc/a", ""),
            ("POST", "/probe/_update/a", r#"{"doc":{"title":"two"}}"#),
            ("POST", "/probe/_bulk", "{\"index\":{\"_id\":\"b\"}}\n{}\n"),
            (
                "POST",
                "/_bulk",
                "{\"index\":{\"_index\":\"probe\",\"_id\":\"b\"}}\n{}\n",
            ),
            (
                "POST",
                "/_reindex",
                r#"{"source":{"index":"probe"},"dest":{"index":"copy"}}"#,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                send(method, path, data).await.unwrap().status(),
                429,
                "{method} {path}"
            );
            assert_eq!(search_status(&app).await, 200);
            assert_snapshot(&app, 15, 0, [(i + 1) as u64, 0, 0]).await;
        }
        assert_eq!(
            send("GET", "/probe/_doc/a", "").await.unwrap().status(),
            200
        );
        assert_eq!(
            send("GET", "/probe/_doc/b", "").await.unwrap().status(),
            404
        );
        drop(last_writer);
        assert_eq!(
            send("PUT", "/probe/_doc/b", "{}").await.unwrap().status(),
            201
        );
        drop(held);
        assert_snapshot(&app, 0, 0, [7, 0, 0]).await;
    }
}
