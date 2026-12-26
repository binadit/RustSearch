//! Single-use cursors on the shared PIT snapshot pool.
use super::*;
use axum::http::Method;
use rustsearch_core::{Cursor, Sort};

pub(super) struct Scroll {
    deadline: Mutex<Instant>,
    sort: Sort,
    size: usize,
    cursor: Mutex<Cursor>,
}
impl Scroll {
    pub(super) fn live(&self) -> bool {
        self.deadline
            .lock()
            .is_ok_and(|deadline| Instant::now() < *deadline)
    }
}

pub(super) fn routes() -> Router<Arc<Catalog>> {
    let methods = || {
        get(handle)
            .post(handle)
            .delete(handle)
            .layer(DefaultBodyLimit::max(1024))
    };
    Router::new()
        .route("/_search/scroll", methods())
        .route("/_search/scroll/{scroll_id}", methods())
}

pub(crate) async fn open(
    c: Arc<Catalog>,
    name: String,
    owner: Option<PitOwner>,
    ttl: &str,
    bytes: Bytes,
) -> Result<Response> {
    c.mirror.require_writer()?;
    if bytes.len() > 16 * 1024 {
        return Err(invalid("scroll request exceeds 16 KiB"));
    }
    let ttl = parse_ttl(ttl)?;
    let slot = admission(&c.slots, &c.waiting, false).await?;
    c.pits.start();
    worker(slot, move |disconnected| {
        let start = Instant::now();
        let body = parse_json(&bytes)?;
        let fields = query::object(&body, &["sort", "query", "size", "from"])?;
        if fields
            .get("query")
            .is_some_and(|q| q != &json!({"match_all":{}}))
        {
            return Err(invalid("scroll requires match_all"));
        }
        let (request, _) = query::parse(&body, false)?;
        let (Some(sort), Some(_), 0, 1..=1000) =
            (request.sort, request.cursor, request.from, request.size)
        else {
            return Err(invalid(
                "scroll requires a long sort then ascending _id, from=0 and size 1 to 1000",
            ));
        };
        let scroll = Scroll {
            deadline: Mutex::new(start + ttl),
            sort,
            size: request.size,
            cursor: Mutex::new(Cursor::default()),
        };
        let id = generate_id()?;
        let lease = capture(
            &c,
            &id,
            &name,
            owner,
            Duration::from_secs(60),
            Some(scroll),
            disconnected,
        )?;
        page(&c, &lease, &id, None, start, disconnected).inspect_err(|_| lease.revoke())
    })
    .await
}

async fn handle(
    State(c): State<Arc<Catalog>>,
    owner: Option<Extension<PitOwner>>,
    scoped: Option<Extension<crate::ScopedGrant>>,
    path: Option<Path<String>>,
    method: Method,
    uri: Uri,
    bytes: Bytes,
) -> Result<Response> {
    if scoped.is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "admin required".into(),
        ));
    }
    c.mirror.require_writer()?;
    if uri.query().is_some() || method == Method::HEAD {
        return Err(invalid("use a JSON scroll body without URL parameters"));
    }
    // The older form names the cursor in the path, and a body only its time.
    let mut body = if path.is_some() && bytes.is_empty() {
        json!({})
    } else {
        parse_json(&bytes)?
    };
    if let Some(Path(id)) = path {
        if body.get("scroll_id").is_some() {
            return Err(invalid("scroll_id given twice"));
        }
        let fields = body
            .as_object_mut()
            .ok_or_else(|| invalid("expected a JSON object"))?;
        let id = if method == Method::DELETE {
            json!([id])
        } else {
            Value::from(id)
        };
        fields.insert("scroll_id".into(), id);
    }
    let owner = owner.map(|x| x.0);
    if method == Method::DELETE {
        query::object(&body, &["scroll_id"])?;
        let Some([id]) = body["scroll_id"].as_array().map(Vec::as_slice) else {
            return Err(invalid("expected one scroll_id in an array"));
        };
        c.pits
            .lookup(query::string(id)?, owner, Kind::Scroll, true)?;
        return Ok(Json(json!({"succeeded":true,"num_freed":1})).into_response());
    }
    let fields = query::object(&body, &["scroll_id", "scroll"])?;
    let ttl = fields
        .get("scroll")
        .map(|v| parse_ttl(query::string(v)?))
        .transpose()?;
    let id = query::string(&body["scroll_id"])?.to_owned();
    let slot = admission(&c.slots, &c.waiting, true).await?;
    worker(slot, move |disconnected| {
        let lease = c.pits.lookup(&id, owner, Kind::Scroll, false)?;
        page(&c, &lease, &id, ttl, Instant::now(), disconnected)
    })
    .await
}

fn page(
    c: &Catalog,
    lease: &Arc<Lease>,
    id: &str,
    ttl: Option<Duration>,
    start: Instant,
    disconnected: &dyn Fn() -> bool,
) -> Result<Response> {
    let state = lease.scroll.get().ok_or_else(missing)?;
    let mut cursor = state.cursor.try_lock().map_err(|_| busy())?;
    let snapshot = lease.snapshot.get().ok_or_else(missing)?;
    let cancelled = || disconnected() || !lease.live();
    let result = snapshot.page(&state.sort, &cursor, state.size, &cancelled);
    if cancelled() {
        return Err(missing());
    }
    let result = result?;
    let after = result.hits.last().and_then(|hit| hit.sort.clone());
    let mut out = query::output(
        &Default::default(),
        &lease.name,
        result,
        vec![],
        start.elapsed().as_millis(),
    )?;
    let next = generate_id()?;
    out["_scroll_id"] = Value::from(next.as_str());
    let response = ([(axum::http::header::CACHE_CONTROL, "no-store")], Json(out)).into_response();
    // Commit cursor and ID together after rendering. Never lock a cursor
    // under the registry lock. Close and index deletion revoke under it.
    let mut sessions = c.pits.sessions.lock().map_err(|_| ApiError::internal())?;
    if cancelled()
        || !sessions
            .get(id)
            .is_some_and(|item| Arc::ptr_eq(item, lease))
    {
        return Err(missing());
    }
    if sessions.contains_key(&next) {
        return Err(busy());
    }
    if let Some(ttl) = ttl {
        *state.deadline.lock().map_err(|_| ApiError::internal())? = Instant::now() + ttl;
    }
    if after.is_some() {
        cursor.after = after;
    }
    sessions.remove(id);
    sessions.insert(next, lease.clone());
    Ok(response)
}
