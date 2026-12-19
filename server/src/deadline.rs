//! Optional local search deadline. Dropping worker() signals the blocking
//! thread through its existing disconnect channel, without freeing its slot.
use super::{ApiError, Result, invalid};
use axum::http::{HeaderMap, StatusCode};
use tokio::time::{Duration, Instant, timeout_at};

#[derive(Clone, Copy)]
pub(super) struct Deadline(Option<Instant>);

impl Deadline {
    pub(super) fn parse(headers: &HeaderMap, search: bool) -> Result<Self> {
        let mut values = headers.get_all("x-rustsearch-search-timeout-ms").iter();
        let Some(value) = values.next() else {
            return Ok(Self(None));
        };
        let bad = || {
            invalid("expected one search timeout in milliseconds (1-60000) on a non-scroll search")
        };
        let text = value.to_str().map_err(|_| bad())?;
        if !search
            || values.next().is_some()
            || text.starts_with('0')
            || text.len() > 5
            || !text.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(bad());
        }
        let ms = text.parse::<u64>().map_err(|_| bad())?;
        if !(1..=60000).contains(&ms) {
            return Err(bad());
        }
        Ok(Self(Some(Instant::now() + Duration::from_millis(ms))))
    }

    pub(super) async fn run<T>(self, job: impl Future<Output = Result<T>>) -> Result<T> {
        let Some(end) = self.0 else {
            return job.await;
        };
        let expired = || {
            ApiError(
                StatusCode::GATEWAY_TIMEOUT,
                "search_timeout",
                "search deadline exceeded".into(),
            )
        };
        if Instant::now() >= end {
            return Err(expired());
        }
        timeout_at(end, job).await.map_err(|_| expired())?
    }
}
#[cfg(test)]
mod tests {
    use crate::{
        load_catalog,
        pressure::{QUEUE, WORKERS},
        router,
    };
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    #[tokio::test]
    async fn search_deadline_limits_waiting_and_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let c = load_catalog(dir.path(), None, None, None, false, None).unwrap();
        let app = router(c.clone());
        let search = |values: &[&str], path: &str| {
            let mut req = Request::post(path);
            for &v in values {
                req = req.header("x-rustsearch-search-timeout-ms", v);
            }
            app.clone().oneshot(req.body(Body::from("{}")).unwrap())
        };
        let held = c
            .slots
            .clone()
            .try_acquire_many_owned(WORKERS as u32)
            .unwrap();
        let path = "/test/_search";
        assert_eq!(search(&["5"], path).await.unwrap().status(), 504);
        assert_eq!(c.waiting.available_permits(), QUEUE);
        drop(held);
        for values in [
            &["0"][..],
            &["60001"],
            &["1", "2"],
            &["-1"],
            &["1s"],
            &["01"],
        ] {
            assert_eq!(search(values, path).await.unwrap().status(), 400);
        }
        assert_eq!(
            search(&["5"], "/test/_search?scroll=5s")
                .await
                .unwrap()
                .status(),
            400
        );
        let create = Request::put("/test/_doc/a")
            .body(Body::from(r#"{"k":"one"}"#))
            .unwrap();
        assert_eq!(app.clone().oneshot(create).await.unwrap().status(), 201);
        for values in [&["60000"][..], &[]] {
            assert_eq!(search(values, path).await.unwrap().status(), 200);
        }
    }

    #[tokio::test]
    async fn deadline_signals_running_task_but_permit_tracks_real_completion() {
        use axum::http::HeaderMap;
        use std::sync::Arc;
        use tokio::{
            sync::Semaphore,
            time::{Duration, timeout},
        };
        let slots = Arc::new(Semaphore::new(1));
        let slot = slots.clone().try_acquire_owned().unwrap();
        let (ready, started) = tokio::sync::oneshot::channel();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (resume, gate) = std::sync::mpsc::channel();
        let limit = Duration::from_secs(5);
        let mut task = Box::pin(crate::worker(slot, move |cancelled| {
            let _ = ready.send(());
            let end = std::time::Instant::now() + limit;
            while !cancelled() {
                assert!(std::time::Instant::now() < end);
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = stop.send(());
            gate.recv_timeout(limit).unwrap();
            Err(crate::ApiError::internal())
        }));
        tokio::select! {
            result = timeout(limit, started) => result.unwrap().unwrap(),
            _ = &mut task => panic!("worker ended before timeout"),
        };
        let mut headers = HeaderMap::new();
        headers.insert("x-rustsearch-search-timeout-ms", "5".parse().unwrap());
        let deadline = super::Deadline::parse(&headers, true).ok().unwrap();
        assert_eq!(deadline.run(task).await.unwrap_err().0, 504);
        timeout(limit, stopped).await.unwrap().unwrap();
        assert_eq!(slots.available_permits(), 0);
        resume.send(()).unwrap();
        let _slot = timeout(limit, slots.acquire()).await.unwrap().unwrap();
    }
}
