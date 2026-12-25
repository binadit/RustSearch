//! Bounded, process-local match-all snapshots for physical indexes.
pub(super) mod scroll;
use super::{
    ApiError, Catalog, Result, admission, generate_id, invalid, parse_json, query, shards,
    valid_name, worker,
};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use rustsearch_core::pit::Snapshot;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Position in the immutable CLI key list. Never retain the bearer credential.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PitOwner(pub usize);

struct Lease {
    name: String,
    owner: Option<PitOwner>,
    until: Instant,
    revoked: AtomicBool,
    /// Milliseconds since 1970 at the opening, and the granted lifetime.
    opened: OnceLock<(u64, Duration)>,
    snapshot: OnceLock<Snapshot>,
    scroll: OnceLock<scroll::Scroll>,
}
impl Lease {
    fn live(&self) -> bool {
        !self.revoked.load(Ordering::Acquire)
            && Instant::now() < self.until
            && self.scroll.get().is_none_or(scroll::Scroll::live)
    }
    fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }
}

enum Kind {
    Pit,
    Scroll,
}

type Sessions = HashMap<String, Arc<Lease>>;
#[derive(Default)]
pub(super) struct Registry {
    sessions: Arc<Mutex<Sessions>>,
    started: OnceLock<()>,
}

fn busy() -> ApiError {
    ApiError(
        StatusCode::TOO_MANY_REQUESTS,
        "busy",
        "PIT capacity or index busy".into(),
    )
}
fn missing() -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "resource_not_found_exception",
        "PIT unavailable".into(),
    )
}

fn prune(map: &mut Sessions) {
    // Revoked snapshots still count until their last in-flight user exits.
    map.retain(|_, lease| lease.live() || Arc::strong_count(lease) > 1);
}

impl Registry {
    fn start(&self) {
        self.started.get_or_init(|| {
            let weak = Arc::downgrade(&self.sessions);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let Some(sessions) = weak.upgrade() else {
                        break;
                    };
                    if let Ok(mut map) = sessions.try_lock() {
                        prune(&mut map);
                    }
                }
            });
        });
    }

    pub(super) fn invalidate(&self, name: &str) {
        // Called with catalog write lock after a successful index rename.
        let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        for lease in map.values().filter(|l| l.name == name) {
            lease.revoke();
        }
    }

    fn reserve(
        &self,
        id: &str,
        name: &str,
        owner: Option<PitOwner>,
        until: Instant,
    ) -> Result<Arc<Lease>> {
        let mut map = self.sessions.try_lock().map_err(|_| busy())?;
        prune(&mut map);
        if map.len() >= 8
            || map.values().filter(|l| l.name == name).count() >= 2
            || map.contains_key(id)
        {
            return Err(busy());
        }
        let lease = Arc::new(Lease {
            name: name.into(),
            owner,
            until,
            revoked: AtomicBool::new(false),
            opened: OnceLock::new(),
            snapshot: OnceLock::new(),
            scroll: OnceLock::new(),
        });
        map.insert(id.into(), lease.clone());
        Ok(lease)
    }

    fn lookup(
        &self,
        id: &str,
        owner: Option<PitOwner>,
        kind: Kind,
        close: bool,
    ) -> Result<Arc<Lease>> {
        let map = self.sessions.lock().map_err(|_| ApiError::internal())?;
        let lease = map
            .get(id)
            .filter(|l| {
                l.owner == owner
                    && l.scroll.get().is_some() == matches!(kind, Kind::Scroll)
                    && l.live()
                    && l.snapshot.get().is_some()
            })
            .ok_or_else(missing)?;
        if close {
            lease.revoke();
        }
        Ok(lease.clone())
    }
}

impl Registry {
    /// The finished points in time of one caller, oldest first. Scrolls and
    /// sessions of other callers stay out.
    fn own(&self, owner: Option<PitOwner>, close: bool) -> Result<Vec<(String, u64, Duration)>> {
        let map = self.sessions.lock().map_err(|_| ApiError::internal())?;
        let mut found = Vec::new();
        for (id, lease) in map.iter() {
            if lease.owner != owner
                || lease.scroll.get().is_some()
                || !lease.live()
                || lease.snapshot.get().is_none()
            {
                continue;
            }
            let (created, lifetime) = *lease.opened.get().ok_or_else(ApiError::internal)?;
            if close {
                lease.revoke();
            }
            found.push((id.clone(), created, lifetime));
        }
        found.sort_unstable_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
        Ok(found)
    }
}

pub(super) fn routes() -> Router<Arc<Catalog>> {
    Router::new()
        .merge(scroll::routes())
        .route(
            "/{index}/_search/point_in_time",
            post(open).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_search/point_in_time",
            delete(close).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_search/point_in_time/_all",
            get(every).delete(every).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/_search",
            get(search)
                .post(search)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
}

async fn open(
    State(c): State<Arc<Catalog>>,
    Path(name): Path<String>,
    owner: Option<Extension<PitOwner>>,
    Query(options): Query<Vec<(String, String)>>,
    bytes: Bytes,
) -> Result<Response> {
    c.mirror.require_sessions()?;
    let bad = || invalid("expected keep_alive=1s through 60s and no body");
    let [(key, ttl)] = options.as_slice() else {
        return Err(bad());
    };
    if key != "keep_alive" || !bytes.is_empty() || !valid_name(&name) {
        return Err(bad());
    }
    let lifetime = parse_ttl(ttl)?;
    let slot = admission(&c.slots, &c.waiting, false).await?;
    c.pits.start();
    worker(slot, move |disconnected| {
        let id = generate_id()?;
        let lease = capture(
            &c,
            &id,
            &name,
            owner.map(|x| x.0),
            lifetime,
            None,
            disconnected,
        )?;
        let (created, _) = lease.opened.get().ok_or_else(ApiError::internal)?;
        Ok(Json(json!({"pit_id":id,"creation_time":created,"_shards":shards()})).into_response())
    })
    .await
}

fn parse_ttl(ttl: &str) -> Result<Duration> {
    ttl.strip_suffix('s')
        .filter(|s| s.len() <= 2 && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| (1..=60).contains(n))
        .map(Duration::from_secs)
        .ok_or_else(|| invalid("expected 1s through 60s"))
}
fn capture(
    c: &Catalog,
    id: &str,
    name: &str,
    owner: Option<PitOwner>,
    lifetime: Duration,
    scroll: Option<scroll::Scroll>,
    disconnected: &dyn Fn() -> bool,
) -> Result<Arc<Lease>> {
    let start = Instant::now();
    let (lease, capture) = {
        let indices = c.indices.try_read().map_err(|_| busy())?;
        if c.is_stream(name)? {
            return Err(invalid("PIT requires a physical index"));
        }
        let entry = indices
            .get(name)
            .ok_or_else(|| c.absent(name, "expected physical index"))?;
        let generation = entry.generation.try_read().map_err(|_| busy())?;
        let lease = c.pits.reserve(id, name, owner, start + lifetime)?;
        let created = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let created = u64::try_from(created).map_err(|_| ApiError::internal())?;
        lease
            .opened
            .set((created, lifetime))
            .map_err(|_| ApiError::internal())?;
        (lease, generation.index.pit_capture())
    };
    if let Some(scroll) = scroll {
        lease.scroll.set(scroll).map_err(|_| ApiError::internal())?;
    }
    // No catalog or generation locks during storage reads or page scans.
    let cancelled = || disconnected() || !lease.live() || start.elapsed() >= Duration::from_secs(5);
    let result = capture.freeze(&cancelled);
    if cancelled() {
        lease.revoke();
        return Err(busy());
    }
    let snapshot = result.inspect_err(|_| lease.revoke())?;
    lease
        .snapshot
        .set(snapshot)
        .map_err(|_| ApiError::internal())?;
    Ok(lease)
}

async fn close(
    State(c): State<Arc<Catalog>>,
    owner: Option<Extension<PitOwner>>,
    uri: Uri,
    bytes: Bytes,
) -> Result<Response> {
    c.mirror.require_sessions()?;
    if uri.query().is_some() {
        return Err(invalid("unexpected PIT options"));
    }
    let body = parse_json(&bytes)?;
    query::object(&body, &["pit_id"])?;
    let ids = body["pit_id"]
        .as_array()
        .filter(|a| a.len() == 1)
        .ok_or_else(|| invalid("expected one pit_id in an array"))?;
    let id = query::string(&ids[0])?;
    c.pits.lookup(id, owner.map(|x| x.0), Kind::Pit, true)?;
    Ok(Json(json!({"pits":[{"successful":true,"pit_id":id}]})).into_response())
}

/// List or close every point in time that the caller opened.
async fn every(
    State(c): State<Arc<Catalog>>,
    owner: Option<Extension<PitOwner>>,
    method: Method,
    uri: Uri,
    bytes: Bytes,
) -> Result<Response> {
    c.mirror.require_sessions()?;
    if uri.query().is_some() || !bytes.is_empty() {
        return Err(invalid("unexpected PIT options or body"));
    }
    let close = method == Method::DELETE;
    let pits: Vec<Value> = c
        .pits
        .own(owner.map(|x| x.0), close)?
        .into_iter()
        .map(|(id, created, lifetime)| {
            if close {
                json!({"successful":true,"pit_id":id})
            } else {
                json!({"pit_id":id,"creation_time":created,"keep_alive":lifetime.as_millis() as u64})
            }
        })
        .collect();
    Ok(Json(json!({ "pits": pits })).into_response())
}

async fn search(
    State(c): State<Arc<Catalog>>,
    owner: Option<Extension<PitOwner>>,
    uri: Uri,
    bytes: Bytes,
) -> Result<Response> {
    c.mirror.require_sessions()?;
    if uri.query().is_some() {
        return Err(invalid("unexpected PIT options"));
    }
    let slot = admission(&c.slots, &c.waiting, true).await?;
    worker(slot, move |disconnected| {
        let start = Instant::now();
        let mut body = parse_json(&bytes)?;
        query::object(
            &body,
            &["pit", "query", "sort", "search_after", "size", "from"],
        )?;
        let pit = body["pit"].take();
        query::object(&pit, &["id"])?;
        let id = query::string(&pit["id"])?;
        let lease = c.pits.lookup(id, owner.map(|x| x.0), Kind::Pit, false)?;
        let fields = body.as_object_mut().ok_or_else(ApiError::internal)?;
        fields.remove("pit");
        if let Some(q) = fields.remove("query")
            && q != json!({"match_all":{}})
        {
            return Err(invalid("PIT requires match_all"));
        }
        let (request, terms) = query::parse(&body, false)?;
        let (Some(sort), Some(cursor), 0) = (&request.sort, &request.cursor, request.from) else {
            return Err(invalid(
                "PIT requires a long sort then ascending _id and from=0",
            ));
        };
        let snapshot = lease.snapshot.get().ok_or_else(missing)?;
        let cancelled = || disconnected() || !lease.live();
        let result = snapshot.page(sort, cursor, request.size, &cancelled);
        if cancelled() {
            return Err(missing());
        }
        let mut out = query::output(
            &request,
            &lease.name,
            result?,
            terms,
            start.elapsed().as_millis(),
        )?;
        out["pit_id"] = Value::from(id);
        let response = Json(out).into_response();
        if cancelled() {
            return Err(missing());
        }
        Ok(response)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn in_flight_snapshots_stay_charged_after_revocation() {
        let registry = Registry::default();
        let until = Instant::now() + Duration::from_secs(30);
        let first = registry.reserve("a", "first", None, until).ok().unwrap();
        for n in 1..8 {
            assert!(
                registry
                    .reserve(&n.to_string(), &n.to_string(), None, until)
                    .is_ok()
            );
        }
        registry.invalidate("first");
        assert!(!first.live());
        assert!(registry.reserve("b", "next", None, until).is_err());
        drop(first);
        assert!(registry.reserve("b", "next", None, until).is_ok());
    }
    #[tokio::test]
    async fn timer_reclaims_unreferenced_sessions_without_more_requests() {
        let registry = Registry::default();
        registry.start();
        assert!(registry.reserve("a", "first", None, Instant::now()).is_ok());
        tokio::time::timeout(Duration::from_secs(5), async {
            while !registry.sessions.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
    }
}
