//! Optional, best-effort CLI response events. No request-derived strings cross
//! the channel. The worker never owns an HTTP request, response or credential.
use axum::{
    Router,
    extract::{Request, State},
    http::Method,
    middleware::{self, Next},
    response::Response,
};
use std::{
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, SystemTime},
};

struct Event {
    unix_ms: u128,
    method: &'static str,
    status: u16,
}

fn label(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::POST => "POST",
        Method::HEAD => "HEAD",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::PATCH => "PATCH",
        Method::OPTIONS => "OPTIONS",
        _ => "OTHER",
    }
}

#[derive(Clone)]
struct Sink {
    tx: SyncSender<Event>,
    dropped: Arc<AtomicU64>,
}

impl Sink {
    fn record(&self, event: Event) {
        if self.tx.try_send(event).is_err() {
            self.dropped.fetch_add(1, Relaxed);
        }
    }
}

async fn observe(State(sink): State<Sink>, request: Request, next: Next) -> Response {
    let method = label(request.method());
    let response = next.run(request).await;
    sink.record(Event {
        unix_ms: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        method,
        status: response.status().as_u16(),
    });
    response
}

pub struct Drain(Receiver<()>);

impl Drain {
    pub fn finish(self) {
        // Only at process shutdown. A blocked stderr consumer cannot hold the CLI open.
        let _ = self.0.recv_timeout(Duration::from_secs(1));
    }
}

pub fn attach(app: Router) -> io::Result<(Router, Drain)> {
    let (tx, rx) = mpsc::sync_channel::<Event>(256);
    let (finished, done) = mpsc::channel();
    let dropped = Arc::new(AtomicU64::new(0));
    let sink = Sink {
        tx,
        dropped: dropped.clone(),
    };
    std::thread::Builder::new()
        .name("access-events".into())
        .spawn(move || {
            let mut output = io::stderr();
            for event in rx {
                let line = serde_json::json!({
                    "event": "access_response", "unix_ms": event.unix_ms,
                    "method": event.method, "status": event.status,
                    "dropped": dropped.load(Relaxed)
                });
                if output.write_all(format!("{line}\n").as_bytes()).is_err() {
                    dropped.fetch_add(1, Relaxed);
                }
            }
            let _ = finished.send(());
        })?;
    Ok((
        app.layer(middleware::from_fn_with_state(sink, observe)),
        Drain(done),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_and_closed_channels_never_wait_for_a_reader() {
        let (tx, rx) = mpsc::sync_channel(1);
        let sink = Sink {
            tx,
            dropped: Arc::default(),
        };
        let custom = Method::from_bytes(b"PRIVATE").unwrap();
        let event = || Event {
            unix_ms: 0,
            method: label(&custom),
            status: 405,
        };
        sink.record(event());
        sink.record(event());
        assert_eq!(sink.dropped.load(Relaxed), 1);
        assert_eq!(rx.try_recv().unwrap().method, "OTHER");
        sink.record(event());
        assert_eq!(rx.try_recv().unwrap().status, 405);
        drop(rx);
        sink.record(event());
        assert_eq!(sink.dropped.load(Relaxed), 2);
    }
}
