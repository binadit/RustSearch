//! Requests that take longer: list the running ones, stop a search, a copy or
//! a change by query, and let such work continue without a waiting client.
//! Everything here lives in memory and is gone after a restart.
use super::{ApiError, Catalog, Result, ScopedGrant, cat, invalid, stats};
use axum::{
    Extension, Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Notify;

/// Results that wait for someone to read them.
const KEPT: usize = 128;
/// Work without a waiting client, running or in line for a worker.
const DETACHED: usize = 16;
const RESULT: usize = 1024 * 1024;

struct Kind {
    action: &'static str,
    /// Its worker stops when the request goes away.
    cancellable: bool,
    /// `wait_for_completion=false` turns it into a task of its own.
    detachable: bool,
}

/// Which requests count as a task. Names follow OpenSearch.
fn kind(method: &Method, path: &str) -> Option<Kind> {
    let read = matches!(*method, Method::GET | Method::POST);
    let change = matches!(*method, Method::POST | Method::PUT);
    let parts: Vec<&str> = path.strip_prefix('/')?.split('/').collect();
    let (action, cancellable, detachable) = match parts.as_slice() {
        ["_search" | "_count"] | [_, "_search" | "_count"] if read => {
            ("indices:data/read/search", true, false)
        }
        ["_msearch"] | [_, "_msearch"] if read => ("indices:data/read/msearch", true, false),
        ["_bulk"] | [_, "_bulk"] if change => ("indices:data/write/bulk", false, false),
        ["_reindex"] if change => ("indices:data/write/reindex", true, true),
        [_, "_update_by_query"] if change => ("indices:data/write/update/byquery", true, true),
        [_, "_delete_by_query"] if change => ("indices:data/write/delete/byquery", true, true),
        ["_forcemerge"] | [_, "_forcemerge"] if change => {
            ("indices:admin/forcemerge", false, false)
        }
        [_, "_clone", _] if change => ("indices:admin/resize", true, false),
        ["_snapshot", _, _] if change => ("cluster:admin/snapshot/create", false, false),
        ["_snapshot", _, _, "_restore"] if change => {
            ("cluster:admin/snapshot/restore", false, false)
        }
        _ => return None,
    };
    Some(Kind {
        action,
        cancellable,
        detachable,
    })
}

pub(super) struct Task {
    id: u64,
    action: &'static str,
    cancellable: bool,
    detached: bool,
    /// Method and path. Never the body, which can hold private terms.
    description: String,
    /// Milliseconds since 1970.
    started: u64,
    clock: Instant,
    cancelled: AtomicBool,
    stop: Notify,
}

tokio::task_local! {
    /// The task that a request is part of.
    static CURRENT: Arc<Task>;
}

/// For work that ends when it is stopped and not when a client leaves.
pub(super) fn current() -> Option<Arc<Task>> {
    CURRENT.try_with(Arc::clone).ok()
}

fn stopped() -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        "task_cancelled_exception",
        "stopped on request, a change by query can be partly applied".into(),
    )
}

impl Task {
    pub(super) fn check(&self) -> Result<()> {
        if self.cancelled.load(Relaxed) {
            return Err(stopped());
        }
        Ok(())
    }

    fn describe(&self, elapsed: Duration, detailed: bool) -> Value {
        let mut out = json!({
            "node": "local", "id": self.id, "type": "transport", "action": self.action,
            "start_time_in_millis": self.started,
            "running_time_in_nanos": elapsed.as_nanos() as u64,
            "cancellable": self.cancellable, "cancelled": self.cancelled.load(Relaxed),
            "headers": {},
        });
        if detailed {
            out["description"] = Value::from(self.description.as_str());
        }
        out
    }
}

/// What a detached task left behind.
struct Finished {
    task: Arc<Task>,
    elapsed: Duration,
    outcome: (&'static str, Value),
    /// Counts results in the order in which they came.
    order: u64,
}

struct Tasks {
    next: u64,
    running: BTreeMap<u64, Arc<Task>>,
    finished: BTreeMap<u64, Finished>,
}

pub(super) struct Registry(Mutex<Tasks>);

impl Default for Registry {
    fn default() -> Self {
        // Numbers of an earlier run must not point at a new task.
        let next = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |age| age.as_micros() as u64);
        Self(Mutex::new(Tasks {
            next,
            running: BTreeMap::new(),
            finished: BTreeMap::new(),
        }))
    }
}

/// Takes a task off the list, also when its request is dropped.
struct Running<'a>(&'a Registry, Arc<Task>);
impl Drop for Running<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.0.lock() {
            state.running.remove(&self.1.id);
        }
    }
}

impl Registry {
    fn state(&self) -> Result<MutexGuard<'_, Tasks>> {
        self.0.lock().map_err(|_| ApiError::internal())
    }

    fn start(&self, kind: &Kind, description: String, detached: bool) -> Result<Arc<Task>> {
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ApiError::internal())?
            .as_millis() as u64;
        let mut state = self.state()?;
        if detached && state.running.values().filter(|task| task.detached).count() >= DETACHED {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "too many tasks without a waiting client".into(),
            ));
        }
        state.next += 1;
        let task = Arc::new(Task {
            id: state.next,
            action: kind.action,
            cancellable: kind.cancellable,
            detached,
            description,
            started,
            clock: Instant::now(),
            cancelled: AtomicBool::new(false),
            stop: Notify::new(),
        });
        state.running.insert(task.id, task.clone());
        Ok(task)
    }

    /// In one step from running to finished, so a reader never misses it.
    fn finish(&self, task: Arc<Task>, outcome: (&'static str, Value)) {
        if let Ok(mut state) = self.0.lock() {
            state.running.remove(&task.id);
            // A long task has a low number, so the number says little.
            while state.finished.len() >= KEPT
                && let Some(id) = state
                    .finished
                    .iter()
                    .min_by_key(|(_, result)| result.order)
                    .map(|(id, _)| *id)
            {
                state.finished.remove(&id);
            }
            let order = state
                .finished
                .values()
                .map(|result| result.order + 1)
                .max()
                .unwrap_or(0);
            let elapsed = task.clock.elapsed();
            state.finished.insert(
                task.id,
                Finished {
                    task,
                    elapsed,
                    outcome,
                    order,
                },
            );
        }
    }
}

/// Dropping the request tells its worker to stop at the next check.
async fn stoppable(task: &Arc<Task>, work: impl Future<Output = Response>) -> Response {
    let work = CURRENT.scope(task.clone(), work);
    tokio::select! {
        biased;
        () = task.stop.notified() => stopped().into_response(),
        response = work => response,
    }
}

pub(super) fn wrap(router: Router, catalog: Arc<Catalog>) -> Router {
    router.layer(from_fn_with_state(catalog, track))
}

async fn track(
    State(catalog): State<Arc<Catalog>>,
    mut request: Request,
    next: Next,
) -> Result<Response> {
    let Some(kind) = kind(request.method(), request.uri().path()) else {
        return Ok(next.run(request).await);
    };
    let description = format!("{} {}", request.method(), request.uri().path());
    let detach = kind.detachable && detach(&mut request)?;
    if !detach {
        let task = catalog.tasks.start(&kind, description, false)?;
        let _running = Running(&catalog.tasks, task.clone());
        return Ok(stoppable(&task, next.run(request)).await);
    }
    if request.headers().contains_key("origin") {
        return Err(invalid("browser requests are disabled"));
    }
    // Reading the result takes admin, so starting it does too.
    if request.extensions().get::<ScopedGrant>().is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "wait_for_completion=false requires admin".into(),
        ));
    }
    // The client may leave after the reply, so take the whole body first.
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 64 * 1024)
        .await
        .map_err(|_| invalid("expected a body of at most 64 KiB"))?;
    let request = Request::from_parts(parts, Body::from(body));
    let task = catalog.tasks.start(&kind, description, true)?;
    let id = task.id;
    tokio::spawn(async move {
        let response = stoppable(&task, next.run(request)).await;
        let good = response.status().is_success();
        let body = to_bytes(response.into_body(), RESULT).await;
        let body = body
            .ok()
            .and_then(|body| serde_json::from_slice::<Value>(&body).ok());
        let outcome = match body {
            Some(body) if good => ("response", body),
            Some(mut body) if body["error"].is_object() => ("error", body["error"].take()),
            _ => (
                "error",
                json!({"type":"internal_error","reason":"the task left no readable result"}),
            ),
        };
        catalog.tasks.finish(task, outcome);
    });
    Ok(Json(json!({"task": format!("local:{id}")})).into_response())
}

/// Take `wait_for_completion=false` out of the options. Every other form
/// stays for the route itself.
fn detach(request: &mut Request) -> Result<bool> {
    let query = request.uri().query().unwrap_or_default();
    let rest: Vec<&str> = query
        .split('&')
        .filter(|pair| *pair != "wait_for_completion=false")
        .collect();
    let taken = query.split('&').count() - rest.len();
    if taken == 0 {
        return Ok(false);
    }
    if taken > 1 || rest.iter().any(|p| p.starts_with("wait_for_completion")) {
        return Err(invalid("repeated query parameter"));
    }
    let path = request.uri().path();
    let next = match rest.join("&") {
        rest if rest.is_empty() => path.to_owned(),
        rest => format!("{path}?{rest}"),
    };
    *request.uri_mut() = next
        .parse::<Uri>()
        .map_err(|_| invalid("invalid query parameters"))?;
    Ok(true)
}

pub(super) fn routes() -> Router<Arc<Catalog>> {
    Router::new()
        .route("/_tasks", get(list))
        .route("/_cat/tasks", get(table))
        .route("/_tasks/_cancel", post(cancel))
        .route("/_tasks/{task_id}", get(read))
        .route("/_tasks/{task_id}/_cancel", post(cancel))
        .layer(DefaultBodyLimit::max(1024))
}

fn admin(scoped: &Option<Extension<ScopedGrant>>, headers: &HeaderMap, body: &Bytes) -> Result<()> {
    if scoped.is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "security_exception",
            "tasks require admin".into(),
        ));
    }
    if headers.contains_key("origin") || !body.is_empty() {
        return Err(invalid("expected no body"));
    }
    Ok(())
}

fn flag(value: &str) -> Result<bool> {
    value.parse().map_err(|_| invalid("expected true or false"))
}

/// Actions by exact name or with `*` at any place, separated by commas.
struct Actions(Option<Vec<String>>);
impl Actions {
    fn parse(list: &str) -> Result<Self> {
        let names: Vec<String> = list.split(',').map(str::to_owned).collect();
        if list.len() > 512 || names.len() > 16 || names.iter().any(String::is_empty) {
            return Err(invalid("expected 1 to 16 actions"));
        }
        Ok(Self(Some(names)))
    }
    fn accept(&self, action: &str) -> bool {
        self.0
            .as_ref()
            .is_none_or(|names| names.iter().any(|name| fits(name, action)))
    }
}

fn fits(pattern: &str, text: &str) -> bool {
    let Some((first, mut rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(mut text) = text.strip_prefix(first) else {
        return false;
    };
    while let Some((part, next)) = rest.split_once('*') {
        let Some(at) = text.find(part) else {
            return false;
        };
        (text, rest) = (&text[at + part.len()..], next);
    }
    text.ends_with(rest)
}

/// The number in `local:NUMBER`.
fn number(text: &str) -> Result<Option<u64>> {
    let (node, id) = text
        .split_once(':')
        .ok_or_else(|| invalid("malformed task id"))?;
    let id = id.parse().map_err(|_| invalid("malformed task id"))?;
    Ok((node == "local").then_some(id))
}

fn unknown(text: &str) -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "resource_not_found_exception",
        format!("task [{text}] isn't running and hasn't stored its results"),
    )
}

/// Tasks grouped under this one server, the default form of OpenSearch.
fn grouped(tasks: Map<String, Value>) -> Value {
    if tasks.is_empty() {
        return json!({"nodes":{}});
    }
    json!({"nodes":{"local":{"name":"RustSearch","roles":["data"],"tasks":tasks}}})
}

async fn list(
    State(catalog): State<Arc<Catalog>>,
    Query(options): Query<BTreeMap<String, String>>,
    scoped: Option<Extension<ScopedGrant>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    admin(&scoped, &headers, &body)?;
    let (mut actions, mut detailed, mut flat) = (Actions(None), false, false);
    for (name, value) in &options {
        match (name.as_str(), value.as_str()) {
            ("actions", list) => actions = Actions::parse(list)?,
            ("detailed", value) => detailed = flag(value)?,
            ("group_by", "nodes") => {}
            ("group_by", "none") => flat = true,
            _ => {
                return Err(invalid(
                    "only actions, detailed and group_by nodes or none are supported",
                ));
            }
        }
    }
    let state = catalog.tasks.state()?;
    let rows: Vec<_> = state
        .running
        .values()
        .filter(|task| actions.accept(task.action))
        .map(|task| (task.id, task.describe(task.clock.elapsed(), detailed)))
        .collect();
    drop(state);
    Ok(Json(if flat {
        json!({"tasks": rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>()})
    } else {
        grouped(
            rows.into_iter()
                .map(|(id, row)| (format!("local:{id}"), row))
                .collect(),
        )
    }))
}

async fn table(
    State(catalog): State<Arc<Catalog>>,
    Query(options): Query<Vec<(String, String)>>,
    scoped: Option<Extension<ScopedGrant>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    admin(&scoped, &headers, &body)?;
    let columns = cat::Table::Tasks.columns(&options)?;
    let state = catalog.tasks.state()?;
    let mut rows = Vec::new();
    for task in state.running.values() {
        let mut row = Map::new();
        for &(label, kind) in &columns {
            let value = match kind {
                "action" => task.action.to_owned(),
                "task_id" => format!("local:{}", task.id),
                "parent_task_id" => "-".into(),
                "type" => "transport".into(),
                "start_time" => task.started.to_string(),
                "timestamp" => stats::time(task.started / 1000),
                "running_time" => human(task.clock.elapsed()),
                "node" => "RustSearch".into(),
                _ => return Err(ApiError::internal()),
            };
            row.insert(label.to_owned(), value.into());
        }
        rows.push(Value::Object(row));
    }
    Ok(Json(Value::Array(rows)))
}

/// One unit and at most one decimal, cut off instead of rounded.
pub(super) fn human(time: Duration) -> String {
    let nanos = time.as_nanos();
    if nanos == 0 {
        return "0s".into();
    }
    let (unit, scale) = [
        ("m", 60_000_000_000u128),
        ("s", 1_000_000_000),
        ("ms", 1_000_000),
        ("micros", 1000),
    ]
    .into_iter()
    .find(|(_, scale)| nanos >= *scale)
    .unwrap_or(("nanos", 1));
    match nanos * 10 / scale % 10 {
        0 => format!("{}{unit}", nanos / scale),
        tenth => format!("{}.{tenth}{unit}", nanos / scale),
    }
}

async fn read(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<BTreeMap<String, String>>,
    scoped: Option<Extension<ScopedGrant>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    admin(&scoped, &headers, &body)?;
    if !options.is_empty() {
        return Err(invalid("reading a task takes no options"));
    }
    let text = path.get("task_id").ok_or_else(ApiError::internal)?;
    let id = number(text)?.ok_or_else(|| unknown(text))?;
    let state = catalog.tasks.state()?;
    if let Some(done) = state.finished.get(&id) {
        let mut out = json!({"completed":true,"task":done.task.describe(done.elapsed, true)});
        out[done.outcome.0] = done.outcome.1.clone();
        return Ok(Json(out));
    }
    let task = state.running.get(&id).ok_or_else(|| unknown(text))?;
    let row = task.describe(task.clock.elapsed(), true);
    Ok(Json(json!({"completed":false,"task":row})))
}

async fn cancel(
    State(catalog): State<Arc<Catalog>>,
    Path(path): Path<HashMap<String, String>>,
    Query(options): Query<BTreeMap<String, String>>,
    scoped: Option<Extension<ScopedGrant>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    admin(&scoped, &headers, &body)?;
    let one = path.get("task_id");
    let mut actions = Actions(None);
    for (name, value) in &options {
        match name.as_str() {
            "actions" if one.is_none() => actions = Actions::parse(value)?,
            _ => return Err(invalid("only actions is supported, without a task id")),
        }
    }
    // Stopping all work on a server should be written out.
    if one.is_none() && actions.0.is_none() {
        return Err(invalid("name a task or actions, such as actions=*reindex"));
    }
    let id = match one {
        Some(text) => Some(number(text)?.ok_or_else(|| unknown(text))?),
        None => None,
    };
    let state = catalog.tasks.state()?;
    if let (Some(id), Some(text)) = (id, one) {
        let task = state.running.get(&id).ok_or_else(|| unknown(text))?;
        if !task.cancellable {
            return Err(invalid(&format!("task [{text}] cannot be cancelled")));
        }
    }
    let mut stopped = Map::new();
    for task in state.running.values().filter(|task| {
        task.cancellable && actions.accept(task.action) && id.is_none_or(|id| id == task.id)
    }) {
        task.cancelled.store(true, Relaxed);
        task.stop.notify_one();
        stopped.insert(
            format!("local:{}", task.id),
            task.describe(task.clock.elapsed(), true),
        );
    }
    Ok(Json(grouped(stopped)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_fit_whole_names() {
        for (pattern, text, expected) in [
            ("*reindex", "indices:data/write/reindex", true),
            ("*search", "indices:data/read/msearch", true),
            ("indices:data/read/*", "indices:data/write/bulk", false),
            ("*data*bulk", "indices:data/write/bulk", true),
            ("*bulk*bulk", "indices:data/write/bulk", false),
            ("indices", "indices:data/write/bulk", false),
            ("*", "x", true),
        ] {
            assert_eq!(fits(pattern, text), expected, "{pattern} {text}");
        }
    }

    #[test]
    fn times_get_one_unit() {
        for (nanos, text) in [
            (999, "999nanos"),
            (1_500, "1.5micros"),
            (2_000_000, "2ms"),
            (61_990_000_000, "1m"),
        ] {
            assert_eq!(human(Duration::from_nanos(nanos)), text);
        }
    }
}
