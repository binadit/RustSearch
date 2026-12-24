//! Per-catalog worker limits, indexing body budget and admission statistics.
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
// Eight maximum-size decoded bodies. Smaller writes can still use all 15 writer slots.
const INDEXING_BODY_LIMIT: u64 = 64 * 1024 * 1024;

/// Permission for this report only. The CLI grants it to admins and monitors.
/// The embedded router requires an explicit grant, even for a PIT owner.
#[derive(Clone)]
pub struct AdminAdmission;

#[derive(Default)]
struct BodyUsage {
    current: AtomicU64,
    peak: AtomicU64,
}

// Move the charge into the blocking job. A dropped client future must not
// release the charge while its write is still being processed.
pub(super) struct Charge(Arc<BodyUsage>, u64);

impl Drop for Charge {
    fn drop(&mut self) {
        self.0.current.fetch_sub(self.1, Relaxed);
    }
}

pub(super) struct Waiting {
    bodies: Arc<BodyUsage>,
    permits: Semaphore,
    nonqueueable: AtomicU64,
    queue_full: AtomicU64,
    timeout: AtomicU64,
}

impl Waiting {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            bodies: Arc::default(),
            permits: Semaphore::new(capacity),
            nonqueueable: AtomicU64::new(0),
            queue_full: AtomicU64::new(0),
            timeout: AtomicU64::new(0),
        }
    }

    pub(super) fn charge(&self, bytes: usize) -> Result<Charge> {
        let bytes = bytes as u64;
        // Reserve in one operation. An overshoot and rollback would reject
        // concurrent smaller requests that still fit and distort the peak.
        let previous = self
            .bodies
            .current
            .fetch_update(Relaxed, Relaxed, |used| {
                used.checked_add(bytes)
                    .filter(|&n| n <= INDEXING_BODY_LIMIT)
            })
            .map_err(|_| {
                self.nonqueueable.fetch_add(1, Relaxed);
                ApiError(
                    StatusCode::TOO_MANY_REQUESTS,
                    "busy",
                    "indexing body budget exhausted".into(),
                )
            })?;
        self.bodies.peak.fetch_max(previous + bytes, Relaxed);
        Ok(Charge(self.bodies.clone(), bytes))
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
    let active = queue.bodies.current.load(Relaxed);
    let peak = queue.bodies.peak.load(Relaxed).max(active);
    Ok(Json(json!({
        "indexing_body_bytes":active,
        "indexing_body_peak_bytes":peak,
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

    // A blocking worker returns its slot only after its reply was sent, so
    // a sample taken right after a response may still count it. Wait up
    // to two seconds for the expected value, then compare the last sample.
    async fn assert_snapshot(app: &Router, busy: usize, waiting: usize, rejected: [u64; 3]) {
        let expected = json!({
            "indexing_body_bytes":null,"indexing_body_peak_bytes":null,
            "worker_limit":16,"workers_in_use":busy,
            "queue_limit":160,"waiting":waiting,"wait_timeout_ms":250,
            "rejected":{"nonqueueable":rejected[0],"queue_full":rejected[1],"timeout":rejected[2]}
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let request = Request::builder()
                .uri("/_rustsearch/admission")
                .extension(AdminAdmission)
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), 200);
            let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
            let mut sample = serde_json::from_slice::<Value>(&bytes).unwrap();
            assert_eq!(sample["indexing_body_bytes"].take(), 0);
            assert!(sample["indexing_body_peak_bytes"].take().is_u64());
            if sample == expected || std::time::Instant::now() > deadline {
                assert_eq!(sample, expected);
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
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
        let c = load_catalog(dir.path(), None, None, None, false, None).unwrap();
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
        let c = load_catalog(dir.path(), None, None, None, false, None).unwrap();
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
        // The write above returns its slot after its reply.
        assert_snapshot(&app, 14, 0, [0, 0, 0]).await;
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
        assert_snapshot(&app, 15, 0, [7, 0, 0]).await;
        assert_eq!(
            send("GET", "/probe/_doc/b", "").await.unwrap().status(),
            404
        );
        assert_snapshot(&app, 15, 0, [7, 0, 0]).await;
        drop(last_writer);
        assert_eq!(
            send("PUT", "/probe/_doc/b", "{}").await.unwrap().status(),
            201
        );
        drop(held);
        assert_snapshot(&app, 0, 0, [7, 0, 0]).await;
    }

    #[tokio::test]
    async fn body_budget_refuses_before_dispatch_and_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let c = load_catalog(dir.path(), None, None, None, false, None).unwrap();
        let app = router(c.clone());
        let send = |method: &str, uri: &str, body: &'static str| {
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::from(body))
                .unwrap();
            app.clone().oneshot(req)
        };
        // Model eight maximum decoded bodies with no large allocations.
        let limit = 64 * 1024 * 1024;
        let mut held: Vec<_> = (0..8)
            .map(|_| {
                (
                    indexing(&c).unwrap_or_else(|_| panic!("missing capacity")),
                    c.waiting.charge(8 * 1024 * 1024).ok().unwrap(),
                )
            })
            .collect();
        assert_eq!(usage(&app).await, (limit, limit));
        for (method, path, data) in [
            ("PUT", "/probe/_doc/a", "x"),
            ("PUT", "/probe/_doc/a", r#"{"title":"one"}"#),
            ("POST", "/probe/_create/b", "{}"),
            ("POST", "/probe/_update/a", r#"{"doc":{"title":"two"}}"#),
            ("POST", "/probe/_bulk", "invalid"),
            ("POST", "/_bulk", "invalid"),
        ] {
            let response = send(method, path, data).await.unwrap();
            assert_eq!(response.status(), 429, "{method} {path}");
            assert_eq!(usage(&app).await, (limit, limit));
            assert_eq!(c.slots.available_permits(), WORKERS - 8);
        }
        assert_eq!(
            send("GET", "/probe/_doc/a", "").await.unwrap().status(),
            404
        );
        drop(held.pop());
        assert_eq!(
            send("PUT", "/probe/_doc/a", r#"{"title":"one"}"#)
                .await
                .unwrap()
                .status(),
            201
        );
        assert_eq!(search_status(&app).await, 200);
        drop(held);
        assert_eq!(usage(&app).await, (0, limit));
        assert_snapshot(&app, 0, 0, [6, 0, 0]).await;
    }

    #[tokio::test]
    async fn decoded_bytes_set_the_admission_boundary() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let c = load_catalog(dir.path(), None, None, None, false, None).unwrap();
        let app = router(c.clone());
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        let mut decoded = br#"{"title":"one"}"#.to_vec();
        decoded.resize(1024, b' ');
        encoder.write_all(&decoded).unwrap();
        let wire = encoder.finish().unwrap();
        assert!(wire.len() < 1023);
        for (remaining, status) in [(1023, 429), (1024, 201)] {
            let _held = c
                .waiting
                .charge(INDEXING_BODY_LIMIT as usize - remaining)
                .ok()
                .unwrap();
            let request = Request::put("/probe/_doc/a")
                .header("content-encoding", "gzip")
                .body(Body::from(wire.clone()))
                .unwrap();
            let result = app.clone().oneshot(request).await.unwrap();
            assert_eq!(result.status(), status);
            if status == 429 {
                let body = to_bytes(result.into_body(), 1024).await.unwrap();
                let reply: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(reply["error"]["reason"], "indexing body budget exhausted");
            }
        }
        assert_eq!(usage(&app).await, (0, INDEXING_BODY_LIMIT));
        assert_snapshot(&app, 0, 0, [1, 0, 0]).await;
    }

    #[test]
    fn only_one_concurrent_writer_reserves_the_last_byte() {
        let queue = Waiting::new(1);
        let held = queue.charge(INDEXING_BODY_LIMIT as usize - 1).ok().unwrap();
        let start = std::sync::Barrier::new(2);
        let contend = || {
            start.wait();
            queue.charge(1).ok()
        };
        std::thread::scope(|scope| {
            let other = scope.spawn(contend);
            let one = contend();
            let two = other.join().unwrap();
            assert_ne!(one.is_some(), two.is_some());
            assert_eq!(queue.bodies.current.load(Relaxed), INDEXING_BODY_LIMIT);
            assert_eq!(queue.nonqueueable.load(Relaxed), 1);
            assert!(queue.charge(0).is_ok());
        });
        drop(held);
        assert_eq!(queue.bodies.current.load(Relaxed), 0);
        assert_eq!(queue.bodies.peak.load(Relaxed), INDEXING_BODY_LIMIT);
    }

    #[tokio::test]
    async fn charges_survive_disconnect_until_the_worker_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let c = load_catalog(dir.path(), None, None, None, false, None).unwrap();
        let app = router(c.clone());
        let slot = indexing(&c).unwrap_or_else(|_| panic!("missing capacity"));
        let first = c.waiting.charge(111).ok().unwrap();
        let other = c.waiting.charge(222).ok().unwrap();
        let (ready, started) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let job = tokio::spawn(crate::worker(slot, move |_| {
            let _charge = first;
            ready.send(()).unwrap();
            gate.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            Ok(axum::response::Response::new(Body::empty()))
        }));
        started.await.unwrap();
        job.abort();
        assert!(job.await.is_err());
        assert_eq!(usage(&app).await, (333, 333));
        drop(other);
        assert_eq!(usage(&app).await, (111, 333));
        // The aborted caller no longer owns the worker's 111-byte charge.
        let spare = c
            .waiting
            .charge(INDEXING_BODY_LIMIT as usize - 111)
            .ok()
            .unwrap();
        assert!(c.waiting.charge(1).is_err());
        assert_eq!(
            usage(&app).await,
            (INDEXING_BODY_LIMIT, INDEXING_BODY_LIMIT)
        );
        drop(spare);
        release.send(()).unwrap();
        let _all = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            c.slots.acquire_many(WORKERS as u32),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(usage(&app).await, (0, INDEXING_BODY_LIMIT));
        assert!(c.waiting.charge(INDEXING_BODY_LIMIT as usize).is_ok());
    }

    async fn usage(app: &Router) -> (u64, u64) {
        let request = Request::builder()
            .uri("/_rustsearch/admission")
            .extension(AdminAdmission)
            .body(Body::empty())
            .unwrap();
        let reply = app.clone().oneshot(request).await.unwrap();
        let body = to_bytes(reply.into_body(), 1024).await.unwrap();
        let data: Value = serde_json::from_slice(&body).unwrap();
        (
            data["indexing_body_bytes"].as_u64().unwrap(),
            data["indexing_body_peak_bytes"].as_u64().unwrap(),
        )
    }

    #[tokio::test]
    async fn indexing_bytes_cover_both_bulk_routes_and_failed_parsing() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::app(dir.path()).unwrap();
        assert_eq!(usage(&app).await, (0, 0));
        for (method, path, data, status) in [
            ("PUT", "/probe/_doc/a", r#"{"title":"café"}"#, 201),
            (
                "POST",
                "/probe/_bulk",
                "{\"index\":{\"_id\":\"b\"}}\n{\"title\":\"blue\"}\n",
                200,
            ),
            (
                "POST",
                "/_bulk",
                "{\"index\":{\"_index\":\"probe\",\"_id\":\"c\"}}\n{\"title\":\"green\"}\n",
                200,
            ),
            (
                "POST",
                "/probe/_bulk",
                "invalid invalid invalid invalid invalid invalid invalid invalid invalid",
                400,
            ),
        ] {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .body(Body::from(data))
                .unwrap();
            assert_eq!(app.clone().oneshot(request).await.unwrap().status(), status);
            assert_eq!(usage(&app).await, (0, data.len() as u64));
        }
        drop(app);
        assert_eq!(usage(&crate::app(dir.path()).unwrap()).await, (0, 0));
    }
}
