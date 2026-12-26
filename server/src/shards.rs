//! A stateless router in front of several local write groups. Every group
//! holds one shard of each index. The router sends a document to the shard
//! its ID names and gathers searches from all of them. It keeps no data and
//! no credentials: the caller's Authorization header travels to the members,
//! which decide. Nothing a request carries is logged.
mod aggs;
mod pit;
mod remote;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, RawQuery, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    path::Path as FsPath,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::{TlsConnector, rustls::pki_types::ServerName};

/// Request bodies the router reads, as on a member's bulk route.
const BODY_LIMIT: usize = 8 * 1024 * 1024;
/// The most a member may answer.
const REPLY_LIMIT: usize = 64 * 1024 * 1024;
/// One exchange with one member.
const EXCHANGE: Duration = Duration::from_secs(30);
/// How long a request waits for a shard to name a leader.
const PATIENCE: Duration = Duration::from_secs(10);
const WINDOW: u64 = 10_000;

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// MurmurHash3, 32 bits, seed 0, over the UTF-16 little-endian code units
/// of the ID.
pub fn hash(id: &str) -> u32 {
    let bytes: Vec<u8> = id.encode_utf16().flat_map(u16::to_le_bytes).collect();
    murmur3(&bytes)
}

fn murmur3(bytes: &[u8]) -> u32 {
    const C1: u32 = 0xcc9e_2d51;
    const C2: u32 = 0x1b87_3593;
    let mut state = 0u32;
    let (blocks, tail) = bytes.as_chunks::<4>();
    for block in blocks {
        let k = u32::from_le_bytes(*block);
        state ^= k.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        state = state
            .rotate_left(13)
            .wrapping_mul(5)
            .wrapping_add(0xe654_6b64);
    }
    if !tail.is_empty() {
        let mut k = 0u32;
        for (at, byte) in tail.iter().enumerate() {
            k |= u32::from(*byte) << (8 * at);
        }
        state ^= k.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
    }
    state ^= bytes.len() as u32;
    state ^= state >> 16;
    state = state.wrapping_mul(0x85eb_ca6b);
    state ^= state >> 13;
    state = state.wrapping_mul(0xc2b2_ae35);
    state ^ (state >> 16)
}

/// The shard of an ID among `shards`: the hash as a signed number, modulo
/// the count, never negative.
pub fn shard_of(id: &str, shards: usize) -> usize {
    (hash(id) as i32).rem_euclid(shards as i32) as usize
}

struct Shard {
    members: Vec<SocketAddr>,
    /// The member that last answered a write for this shard, asked first.
    preferred: AtomicUsize,
    /// Present when members serve HTTPS.
    tls: Option<TlsConnector>,
}

struct Plan {
    shards: Vec<Shard>,
    /// Other clusters that searches and counts can name.
    remotes: Vec<remote::Remote>,
    /// The authority that vouches for the members' certificates.
    authority: Option<String>,
}

impl Plan {
    /// `shard N ADDRESS ADDRESS ...` per line, numbered from 0 without gaps,
    /// and optionally one `tls-ca FILE` and lines of `remote NAME ADDRESS ...`.
    fn parse(text: &str) -> Result<Self, Failure> {
        let mut shards = Vec::new();
        let mut remotes: Vec<remote::Remote> = Vec::new();
        let mut seen = HashSet::new();
        let mut authority = None;
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(file) = line.strip_prefix("tls-ca ").map(str::trim) {
                if authority.replace(file.to_owned()).is_some() {
                    return Err("tls-ca appears twice".into());
                }
                continue;
            }
            let mut words = line.split_ascii_whitespace();
            let name = match (words.next(), words.next()) {
                (Some("shard"), number) => {
                    let number: usize = number
                        .and_then(|n| n.parse().ok())
                        .ok_or("expected a shard number")?;
                    if number != shards.len() {
                        return Err("shards must be numbered from 0 without gaps".into());
                    }
                    None
                }
                (Some("remote"), Some(name)) => {
                    if !remote::valid(name) || remotes.iter().any(|known| known.name == name) {
                        return Err("a remote needs its own name of 1 to 64 lowercase letters, digits, - or _".into());
                    }
                    Some(name.to_owned())
                }
                _ => {
                    return Err(
                        "expected lines of: shard NUMBER ADDRESS... or remote NAME ADDRESS..."
                            .into(),
                    );
                }
            };
            let members = words
                .map(|word| word.parse::<SocketAddr>())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| "expected member addresses such as 127.0.0.1:19201")?;
            if members.is_empty() || members.len() > 7 {
                return Err("a shard or remote has 1 to 7 addresses".into());
            }
            for member in &members {
                // The caller's token passes through here.
                if !member.ip().is_loopback() || member.port() == 0 {
                    return Err("only loopback member addresses with a port are supported".into());
                }
                if !seen.insert(*member) {
                    return Err("a member address appears twice".into());
                }
            }
            let entry = Shard {
                members,
                preferred: AtomicUsize::new(0),
                tls: None,
            };
            match name {
                None => shards.push(entry),
                Some(name) => remotes.push(remote::Remote { name, entry }),
            }
        }
        if remotes.len() > 16 {
            return Err("a route file names at most 16 remotes".into());
        }
        if shards.is_empty() || shards.len() > 64 {
            return Err("a route file names 1 to 64 shards".into());
        }
        Ok(Self {
            shards,
            remotes,
            authority,
        })
    }
}

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

struct Reply {
    status: u16,
    kind: Option<String>,
    body: Vec<u8>,
}

enum Lost {
    /// Nothing reached the member. Another member may be asked.
    Unsent,
    /// The request was sent and no complete answer came back.
    Unknown,
}

struct Call<'a> {
    method: &'a Method,
    /// Path and query, as the member expects them.
    target: &'a str,
    authorization: Option<&'a [u8]>,
    kind: Option<&'a [u8]>,
    body: &'a [u8],
}

fn header_safe(value: &[u8]) -> bool {
    value.iter().all(|byte| !matches!(byte, b'\r' | b'\n' | 0))
}

async fn exchange(
    member: SocketAddr,
    tls: Option<&TlsConnector>,
    call: &Call<'_>,
) -> Result<Reply, Lost> {
    if !call.target.starts_with('/')
        || call.target.bytes().any(|b| b <= b' ' || b == 0x7f)
        || !call.authorization.is_none_or(header_safe)
        || !call.kind.is_none_or(header_safe)
    {
        return Err(Lost::Unsent);
    }
    let tcp = TcpStream::connect(member).await.map_err(|_| Lost::Unsent)?;
    let mut stream: Box<dyn Stream> = match tls {
        None => Box::new(tcp),
        // The certificate is checked before the token or a body is sent.
        Some(tls) => Box::new(
            tls.connect(ServerName::from(member.ip()), tcp)
                .await
                .map_err(|error| {
                    // Callers only see that no member answered. Tell the
                    // operator once why, without anything of the request.
                    static TOLD: AtomicBool = AtomicBool::new(false);
                    if !TOLD.swap(true, Ordering::Relaxed) {
                        eprintln!("TLS with member {member} failed: {error}");
                    }
                    Lost::Unsent
                })?,
        ),
    };
    let mut request = format!(
        "{} {} HTTP/1.1\r\nHost: {member}\r\nConnection: close\r\nContent-Length: {}\r\n",
        call.method,
        call.target,
        call.body.len()
    )
    .into_bytes();
    for (name, value) in [
        ("Authorization", call.authorization),
        ("Content-Type", call.kind),
    ] {
        if let Some(value) = value {
            request.extend_from_slice(name.as_bytes());
            request.extend_from_slice(b": ");
            request.extend_from_slice(value);
            request.extend_from_slice(b"\r\n");
        }
    }
    request.extend_from_slice(b"\r\n");
    request.extend_from_slice(call.body);
    stream
        .write_all(&request)
        .await
        .map_err(|_| Lost::Unknown)?;
    stream.flush().await.map_err(|_| Lost::Unknown)?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let read = stream.read(&mut chunk).await.map_err(|_| Lost::Unknown)?;
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..read]);
        if raw.len() > REPLY_LIMIT {
            return Err(Lost::Unknown);
        }
    }
    let end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or(Lost::Unknown)?;
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| Lost::Unknown)?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.strip_prefix("HTTP/1.1 "))
        .and_then(|rest| rest.get(..3))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or(Lost::Unknown)?;
    let (mut length, mut kind) = (None, None);
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(Lost::Unknown)?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(value.parse::<usize>().map_err(|_| Lost::Unknown)?);
        } else if name.eq_ignore_ascii_case("content-type") {
            kind = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            || name.eq_ignore_ascii_case("content-encoding")
        {
            return Err(Lost::Unknown);
        }
    }
    let body = raw.split_off(end + 4);
    // A reply to HEAD names the length of a body it does not carry.
    if call.method != Method::HEAD && length.is_some_and(|length| length != body.len()) {
        return Err(Lost::Unknown);
    }
    Ok(Reply { status, kind, body })
}

fn not_leader(reply: &Reply) -> bool {
    reply.status == 503
        && serde_json::from_slice::<Value>(&reply.body)
            .is_ok_and(|body| body["error"]["type"] == "cluster_not_leader")
}

impl Shard {
    /// Ask the members in turn until one answers for the shard. A member
    /// that is not the leader says so without applying anything, and a
    /// member that cannot be reached received nothing, so both are safe to
    /// pass over. A request that was sent and not answered is repeated only
    /// when `safe` says that repeating cannot apply it twice.
    async fn ask(&self, call: &Call<'_>, safe: bool) -> Result<Reply, Lost> {
        self.find(call, safe).await.map(|(_, reply)| reply)
    }

    /// Ask one member only. What it holds for a caller exists nowhere else.
    async fn ask_member(&self, at: usize, call: &Call<'_>) -> Result<Reply, Lost> {
        tokio::time::timeout(
            EXCHANGE,
            exchange(self.members[at], self.tls.as_ref(), call),
        )
        .await
        .unwrap_or(Err(Lost::Unknown))
    }

    /// The answer together with the member that gave it.
    async fn find(&self, call: &Call<'_>, safe: bool) -> Result<(usize, Reply), Lost> {
        let started = Instant::now();
        let first = self.preferred.load(Ordering::Relaxed);
        let mut unknown = false;
        loop {
            for step in 0..self.members.len() {
                let at = (first + step) % self.members.len();
                match tokio::time::timeout(
                    EXCHANGE,
                    exchange(self.members[at], self.tls.as_ref(), call),
                )
                .await
                {
                    Ok(Ok(reply)) if not_leader(&reply) => {}
                    Ok(Ok(reply)) => {
                        // Any member answers a read. Only an accepted write
                        // shows who leads.
                        if !safe && reply.status < 500 {
                            self.preferred.store(at, Ordering::Relaxed);
                        }
                        return Ok((at, reply));
                    }
                    Ok(Err(Lost::Unsent)) => {}
                    Ok(Err(Lost::Unknown)) | Err(_) if safe => unknown = true,
                    Ok(Err(Lost::Unknown)) | Err(_) => return Err(Lost::Unknown),
                }
            }
            if started.elapsed() >= PATIENCE {
                return Err(if unknown { Lost::Unknown } else { Lost::Unsent });
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn refuse(status: StatusCode, kind: &str, reason: &str) -> Response {
    (
        status,
        axum::Json(json!({"error":{"type":kind,"reason":reason},"status":status.as_u16()})),
    )
        .into_response()
}

fn invalid(reason: &str) -> Response {
    refuse(
        StatusCode::BAD_REQUEST,
        "illegal_argument_exception",
        reason,
    )
}

fn lost(lost: Lost) -> Response {
    match lost {
        Lost::Unsent => refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "shard_unavailable",
            "no member of a shard accepted the request, it was not applied there",
        ),
        Lost::Unknown => refuse(
            StatusCode::GATEWAY_TIMEOUT,
            "shard_outcome_unknown",
            "a shard received the request and did not answer, read the affected state before any retry",
        ),
    }
}

fn pass(reply: Reply) -> Response {
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut response = (status, reply.body).into_response();
    if let Some(kind) = reply.kind.and_then(|kind| kind.parse().ok()) {
        response.headers_mut().insert(header::CONTENT_TYPE, kind);
    }
    response
}

/// What the router needs of an incoming request.
struct Incoming {
    method: Method,
    authorization: Option<Vec<u8>>,
    kind: Option<Vec<u8>>,
    query: Option<String>,
    body: Bytes,
}

impl Incoming {
    fn new(
        method: Method,
        headers: &HeaderMap,
        query: Option<String>,
        body: Bytes,
    ) -> Result<Self, Response> {
        if headers.contains_key(header::CONTENT_ENCODING) {
            return Err(refuse(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "illegal_argument_exception",
                "the router reads request bodies and accepts no Content-Encoding",
            ));
        }
        let one = |name: header::HeaderName| -> Result<Option<Vec<u8>>, Response> {
            let mut values = headers.get_all(&name).iter();
            let first = values.next().map(|value| value.as_bytes().to_vec());
            if values.next().is_some() {
                return Err(invalid("repeated request header"));
            }
            Ok(first)
        };
        Ok(Self {
            method,
            authorization: one(header::AUTHORIZATION)?,
            kind: one(header::CONTENT_TYPE)?,
            query,
            body,
        })
    }

    fn call<'a>(&'a self, method: &'a Method, target: &'a str, body: &'a [u8]) -> Call<'a> {
        Call {
            method,
            target,
            authorization: self.authorization.as_deref(),
            kind: self.kind.as_deref(),
            body,
        }
    }

    fn json(&self) -> Result<Value, Response> {
        if self.body.iter().all(u8::is_ascii_whitespace) {
            return Ok(json!({}));
        }
        serde_json::from_slice(&self.body).map_err(|_| invalid("expected a JSON body"))
    }

    fn no_query(&self) -> Result<(), Response> {
        match self.query.as_deref() {
            None | Some("") => Ok(()),
            Some(_) => Err(invalid("the router accepts no URL options on this route")),
        }
    }
}

/// A path segment as the member must receive it.
fn segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn index_name(name: &str) -> Result<(), Response> {
    if crate::valid_name(name) {
        Ok(())
    } else {
        Err(invalid("expected a lowercase physical index name"))
    }
}

/// Send one call to every shard at once. Results come in shard order.
async fn fan_out(
    plan: &Arc<Plan>,
    request: &Arc<Incoming>,
    method: Method,
    target: String,
    bodies: Vec<Option<Vec<u8>>>,
    safe: bool,
    // Set when the router wrote the bodies itself.
    composed: bool,
) -> Vec<Option<Result<Reply, Lost>>> {
    let mut tasks = Vec::new();
    for (at, body) in bodies.into_iter().enumerate() {
        let Some(body) = body else {
            tasks.push(None);
            continue;
        };
        let (plan, request, method, target) = (
            plan.clone(),
            request.clone(),
            method.clone(),
            target.clone(),
        );
        tasks.push(Some(tokio::spawn(async move {
            let mut call = request.call(&method, &target, &body);
            if composed {
                call.kind = Some(b"application/json");
            }
            plan.shards[at].ask(&call, safe).await
        })));
    }
    let mut replies = Vec::new();
    for task in tasks {
        replies.push(match task {
            None => None,
            Some(task) => Some(task.await.unwrap_or(Err(Lost::Unknown))),
        });
    }
    replies
}

fn same_to_all(plan: &Plan, body: &[u8]) -> Vec<Option<Vec<u8>>> {
    plan.shards.iter().map(|_| Some(body.to_vec())).collect()
}

/// Every shard answered. Otherwise the first failure as a response.
fn all(replies: Vec<Option<Result<Reply, Lost>>>) -> Result<Vec<Reply>, Response> {
    let mut answered = Vec::new();
    for reply in replies.into_iter().flatten() {
        answered.push(reply.map_err(lost)?);
    }
    Ok(answered)
}

/// A refusal that every shard gave alike is the answer. A mixed outcome is
/// reported as such, because part of the request was applied.
fn uniform(replies: &[Reply], accept: &[u16]) -> Result<(), Response> {
    if replies.iter().all(|reply| accept.contains(&reply.status)) {
        return Ok(());
    }
    let first = replies[0].status;
    if replies.iter().all(|reply| reply.status == first) {
        let reply = &replies[0];
        return Err(pass(Reply {
            status: reply.status,
            kind: reply.kind.clone(),
            body: reply.body.clone(),
        }));
    }
    Err(disagree(replies))
}

fn disagree(replies: &[Reply]) -> Response {
    let statuses: Vec<u16> = replies.iter().map(|reply| reply.status).collect();
    // What a shard refused decides what to do next.
    let errors: Vec<Value> = replies
        .iter()
        .map(|reply| {
            serde_json::from_slice::<Value>(&reply.body)
                .ok()
                .filter(|_| reply.status >= 400)
                .and_then(|body| body.pointer("/error/type").cloned())
                .unwrap_or(Value::Null)
        })
        .collect();
    (
        StatusCode::BAD_GATEWAY,
        axum::Json(json!({"error":{"type":"shards_disagree",
            "reason":"the shards answered differently, the request may be applied on some of them",
            "shard_statuses":statuses,"shard_errors":errors},"status":502})),
    )
        .into_response()
}

fn parsed(reply: &Reply) -> Result<Value, Response> {
    serde_json::from_slice(&reply.body).map_err(|_| lost(Lost::Unknown))
}

async fn whole_index(
    State(plan): State<Arc<Plan>>,
    Path(index): Path<String>,
    method: Method,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let run = async {
        index_name(&index)?;
        let request = Arc::new(Incoming::new(method.clone(), &headers, query, body)?);
        request.no_query()?;
        let target = format!("/{index}");
        match method {
            // The first shard speaks for a name that all were given alike.
            Method::GET | Method::HEAD => {
                let call = request.call(&request.method, &target, &[]);
                Ok(pass(plan.shards[0].ask(&call, true).await.map_err(lost)?))
            }
            Method::PUT | Method::DELETE => {
                let bodies = same_to_all(&plan, &request.body);
                let replies = all(fan_out(
                    &plan,
                    &request,
                    method.clone(),
                    target,
                    bodies,
                    false,
                    false,
                )
                .await)?;
                // A repeat after a partial outcome finds some shards done.
                let done: &[u16] = if method == Method::PUT {
                    &[200]
                } else {
                    &[200, 404]
                };
                let repeat = replies.iter().any(|reply| reply.status == 200)
                    && replies.iter().all(|reply| {
                        done.contains(&reply.status)
                            || (method == Method::PUT
                                && reply.status == 400
                                && parsed(reply).is_ok_and(|body| {
                                    body["error"]["type"] == "resource_already_exists_exception"
                                }))
                    });
                if !repeat {
                    uniform(&replies, &[200])?;
                } else if method == Method::PUT && replies.iter().any(|reply| reply.status != 200) {
                    // An index that was there may have another mapping.
                    let target = format!("/{index}/_mapping");
                    let bodies = same_to_all(&plan, &[]);
                    let held =
                        all(
                            fan_out(&plan, &request, Method::GET, target, bodies, true, false)
                                .await,
                        )?;
                    uniform(&held, &[200])?;
                    let first = parsed(&held[0])?;
                    for other in &held[1..] {
                        if parsed(other)? != first {
                            return Err(disagree(&replies));
                        }
                    }
                }
                Ok(axum::Json(if method == Method::PUT {
                    json!({"acknowledged":true,"shards_acknowledged":true,"index":index})
                } else {
                    json!({"acknowledged":true})
                })
                .into_response())
            }
            _ => Err(refuse(
                StatusCode::METHOD_NOT_ALLOWED,
                "illegal_argument_exception",
                "the router accepts GET, HEAD, PUT and DELETE on an index",
            )),
        }
    };
    run.await.unwrap_or_else(|response: Response| response)
}

async fn document(
    State(plan): State<Arc<Plan>>,
    Path(path): Path<HashMap<String, String>>,
    method: Method,
    uri: axum::http::Uri,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let run = async {
        let index = &path["index"];
        index_name(index)?;
        let action = uri.path().split('/').nth(2).unwrap_or_default();
        let allowed = match action {
            "_doc" => matches!(
                method,
                Method::GET | Method::HEAD | Method::PUT | Method::POST | Method::DELETE
            ),
            "_create" => matches!(method, Method::PUT | Method::POST),
            "_source" => matches!(method, Method::GET | Method::HEAD),
            "_update" => method == Method::POST,
            _ => false,
        };
        if !allowed {
            return Err(refuse(
                StatusCode::METHOD_NOT_ALLOWED,
                "illegal_argument_exception",
                "unsupported method for a document route",
            ));
        }
        let request = Incoming::new(method.clone(), &headers, query, body)?;
        // Without an ID the router chooses one, so that it can choose the shard.
        let (id, action, method) = match path.get("id") {
            Some(id) => (id.clone(), action, method),
            None => (
                crate::generate_id().map_err(|_| lost(Lost::Unsent))?,
                "_create",
                Method::PUT,
            ),
        };
        if id.is_empty() {
            return Err(invalid("missing id"));
        }
        let mut target = format!("/{index}/{action}/{}", segment(&id));
        if let Some(query) = request.query.as_deref().filter(|query| !query.is_empty()) {
            target.push('?');
            target.push_str(query);
        }
        let shard = &plan.shards[shard_of(&id, plan.shards.len())];
        let safe = matches!(method, Method::GET | Method::HEAD);
        let call = request.call(&method, &target, &request.body);
        Ok(pass(shard.ask(&call, safe).await.map_err(lost)?))
    };
    run.await.unwrap_or_else(|response: Response| response)
}

/// One action of a bulk request with the lines that belong to it.
struct Action {
    shard: usize,
    op: String,
    id: String,
    lines: String,
}

fn actions(index: &str, body: &[u8], shards: usize) -> Result<Vec<Action>, Response> {
    let text = std::str::from_utf8(body).map_err(|_| invalid("expected UTF-8 NDJSON"))?;
    let mut lines = text.lines();
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    while let Some(line) = lines.next() {
        if found.len() >= 10_000 {
            return Err(invalid("at most 10000 bulk items"));
        }
        let meta: Value =
            serde_json::from_str(line).map_err(|_| invalid("expected NDJSON action lines"))?;
        let Some((op, info)) = meta
            .as_object()
            .filter(|meta| meta.len() == 1)
            .and_then(|meta| meta.iter().next())
        else {
            return Err(invalid("expected one action per line"));
        };
        if !matches!(op.as_str(), "index" | "create" | "update" | "delete") {
            return Err(invalid("expected index, create, update or delete action"));
        }
        if info.get("_index").is_some_and(|target| target != index) {
            return Err(invalid("different target index"));
        }
        // The shard follows from the ID, so every action names one.
        let id = info
            .get("_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid("the router requires an _id on every bulk action"))?;
        if !seen.insert(id.to_owned()) {
            return Err(invalid("duplicate id in batch"));
        }
        let mut text = format!("{line}\n");
        if op != "delete" {
            let source = lines.next().ok_or_else(|| invalid("missing source"))?;
            if !serde_json::from_str::<Value>(source).is_ok_and(|source| source.is_object()) {
                return Err(invalid("expected a JSON object after the action"));
            }
            text.push_str(source);
            text.push('\n');
        }
        found.push(Action {
            shard: shard_of(id, shards),
            op: op.clone(),
            id: id.to_owned(),
            lines: text,
        });
    }
    if found.is_empty() {
        return Err(invalid("empty bulk request"));
    }
    Ok(found)
}

async fn bulk(
    plan: &Arc<Plan>,
    index: &str,
    request: Arc<Incoming>,
    start: Instant,
) -> Result<Response, Response> {
    let found = actions(index, &request.body, plan.shards.len())?;
    let mut bodies: Vec<Option<Vec<u8>>> = plan.shards.iter().map(|_| None).collect();
    for action in &found {
        bodies[action.shard]
            .get_or_insert_with(Vec::new)
            .extend_from_slice(action.lines.as_bytes());
    }
    let mut target = format!("/{index}/_bulk");
    if let Some(query) = request.query.as_deref().filter(|query| !query.is_empty()) {
        target.push('?');
        target.push_str(query);
    }
    let replies = fan_out(plan, &request, Method::POST, target, bodies, false, false).await;
    // What each shard said, per item or for all its items.
    enum Outcome {
        Items(std::vec::IntoIter<Value>),
        Whole(u16, Value),
    }
    let mut refusals = Vec::new();
    let mut outcomes = Vec::new();
    for reply in replies {
        outcomes.push(match reply {
            None => None,
            Some(Ok(reply)) if reply.status == 200 => match parsed(&reply).ok().and_then(|mut body| {
                body.get_mut("items").map(Value::take)
            }) {
                Some(Value::Array(items)) => Some(Outcome::Items(items.into_iter())),
                _ => Some(Outcome::Whole(
                    504,
                    json!({"type":"shard_outcome_unknown","reason":"the shard gave an unreadable answer"}),
                )),
            },
            Some(Ok(reply)) => {
                let error = parsed(&reply)
                    .ok()
                    .map(|mut body| body["error"].take())
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({"type":"shard_refused","reason":"the shard refused its part of the request"}));
                refusals.push(Reply {
                    status: reply.status,
                    kind: reply.kind.clone(),
                    body: reply.body.clone(),
                });
                Some(Outcome::Whole(reply.status, error))
            }
            Some(Err(Lost::Unsent)) => Some(Outcome::Whole(
                503,
                json!({"type":"shard_unavailable","reason":"no member of the shard accepted the request, it was not applied there"}),
            )),
            Some(Err(Lost::Unknown)) => Some(Outcome::Whole(
                504,
                json!({"type":"shard_outcome_unknown","reason":"the shard did not answer, read the affected documents before any retry"}),
            )),
        });
    }
    // One refusal from every shard that was asked is the answer as it came.
    let asked = outcomes.iter().flatten().count();
    if refusals.len() == asked
        && refusals
            .iter()
            .all(|reply| reply.status == refusals[0].status)
    {
        return Err(pass(refusals.swap_remove(0)));
    }
    let mut errors = false;
    let mut items = Vec::with_capacity(found.len());
    for action in found {
        let item = match outcomes[action.shard].as_mut() {
            Some(Outcome::Items(rest)) => rest.next().ok_or_else(|| lost(Lost::Unknown))?,
            Some(Outcome::Whole(status, error)) => {
                json!({action.op.clone():{"_index":index,"_id":action.id,"status":status,"error":error}})
            }
            None => return Err(lost(Lost::Unknown)),
        };
        errors |= item
            .as_object()
            .and_then(|item| item.values().next())
            .is_none_or(|row| row.get("error").is_some());
        items.push(item);
    }
    Ok(
        axum::Json(
            json!({"took":start.elapsed().as_millis() as u64,"errors":errors,"items":items}),
        )
        .into_response(),
    )
}

fn object<'a>(body: &'a Value, allowed: &[&str]) -> Result<&'a Map<String, Value>, Response> {
    body.as_object()
        .filter(|fields| fields.keys().all(|key| allowed.contains(&key.as_str())))
        .ok_or_else(|| invalid("unsupported parameter for a search through the router"))
}

/// How merged hits are ordered: by score, or by one field with its direction.
struct Order {
    sorted: bool,
    descending: bool,
}

fn order(body: &Map<String, Value>) -> Result<Order, Response> {
    let Some(sort) = body.get("sort") else {
        return Ok(Order {
            sorted: false,
            descending: true,
        });
    };
    let first = match sort {
        Value::Array(keys) if !keys.is_empty() => &keys[0],
        Value::Array(_) => return Err(invalid("expected a sort field")),
        one => one,
    };
    let descending = match first {
        Value::String(_) => false,
        Value::Object(key) if key.len() == 1 => match key.values().next() {
            Some(Value::String(direction)) => direction == "desc",
            Some(Value::Object(options)) => {
                options.get("order").is_some_and(|order| order == "desc")
            }
            _ => return Err(invalid("expected asc or desc")),
        },
        _ => return Err(invalid("expected a sort field")),
    };
    Ok(Order {
        sorted: true,
        descending,
    })
}

/// Compare two sort values of one field. Missing values come last.
fn compare(left: &Value, right: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match (left, right) {
        (Value::Null, Value::Null) => Equal,
        (Value::Null, _) => Greater,
        (_, Value::Null) => Less,
        (Value::Number(a), Value::Number(b)) => match (a.as_i64(), b.as_i64()) {
            (Some(a), Some(b)) => a.cmp(&b),
            _ => a
                .as_f64()
                .unwrap_or(f64::NAN)
                .total_cmp(&b.as_f64().unwrap_or(f64::NAN)),
        },
        (Value::String(a), Value::String(b)) => a.cmp(b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        _ => Equal,
    }
}

async fn search(
    plan: &Arc<Plan>,
    targets: &[remote::Target],
    request: Arc<Incoming>,
    start: Instant,
) -> Result<Response, Response> {
    request.no_query()?;
    let body = request.json()?;
    let fields = object(
        &body,
        &[
            "query",
            "size",
            "from",
            "sort",
            "search_after",
            "_source",
            "version",
            "seq_no_primary_term",
            "aggs",
            "aggregations",
            "post_filter",
        ],
    )?;
    let number = |name: &str, default: u64| -> Result<u64, Response> {
        match fields.get(name) {
            None => Ok(default),
            Some(value) => value.as_u64().ok_or_else(|| invalid("invalid count")),
        }
    };
    let (size, from) = (number("size", 10)?, number("from", 0)?);
    if from.saturating_add(size) > WINDOW {
        return Err(invalid("from plus size must not exceed 10000"));
    }
    // A shard sees from=0, so the rule of its cursors is checked here. Every
    // shard continues behind the same key and ID.
    let keyed = fields
        .get("sort")
        .and_then(Value::as_array)
        .is_some_and(|keys| keys.len() > 1);
    if from != 0 && (keyed || fields.contains_key("search_after")) {
        return Err(invalid("cursor requires a long field and from=0"));
    }
    // A cursor of a value and an ID passes over an equal ID elsewhere.
    if targets.len() > 1 && fields.contains_key("search_after") {
        return Err(invalid(
            "search_after needs one index, IDs can repeat between indexes",
        ));
    }
    let order = order(fields)?;
    // Every shard returns its own first from+size hits.
    let mut part = fields.clone();
    part.insert("from".into(), json!(0));
    part.insert("size".into(), json!(from + size));
    let fault = |fault| match fault {
        aggs::Fault::Refused(reason) => invalid(reason),
        aggs::Fault::Invalid(reason) => invalid(&reason),
        aggs::Fault::Unreadable => lost(Lost::Unknown),
    };
    let wanted = match (fields.get("aggs"), fields.get("aggregations")) {
        (Some(_), Some(_)) => return Err(invalid("duplicate aggregations")),
        (short, long) => short.or(long),
    };
    let merge = match wanted {
        None => None,
        Some(wanted) => {
            let (asked, merge) = aggs::prepare(wanted).map_err(fault)?;
            part.remove("aggregations");
            part.insert("aggs".into(), asked);
            Some(merge)
        }
    };
    let part = serde_json::to_vec(&part).map_err(|_| lost(Lost::Unsent))?;
    let found = remote::ask(plan, &request, targets, "_search", part, true).await?;
    let (total, page, groups) = merge_hits(&found.replies, &found.labels, &order, from, size)?;
    let count = found.shards()?;
    let mut out = json!({
        "took": start.elapsed().as_millis() as u64,
        "timed_out": false,
        "_shards": {"total": count, "successful": count, "failed": 0},
        "hits": {"total": {"value": total, "relation": "eq"}, "hits": page},
    });
    if let Some(clusters) = remote::clusters(targets) {
        out["_clusters"] = clusters;
    }
    if let Some(merge) = merge {
        out["aggregations"] = aggs::merge(merge, &groups).map_err(fault)?;
    }
    Ok(axum::Json(out).into_response())
}

/// Add the totals and put the hits of all shards in one order. Also returns
/// what each shard aggregated. A label names the remote a reply came from.
fn merge_hits(
    replies: &[Reply],
    labels: &[Option<String>],
    order: &Order,
    from: u64,
    size: u64,
) -> Result<(u64, Vec<Value>, Vec<Value>), Response> {
    let mut total = 0u64;
    let mut hits = Vec::new();
    let mut groups = Vec::new();
    for (at, reply) in replies.iter().enumerate() {
        let mut body = parsed(reply)?;
        groups.push(body["aggregations"].take());
        total += body["hits"]["total"]["value"]
            .as_u64()
            .ok_or_else(|| lost(Lost::Unknown))?;
        match body["hits"]["hits"].take() {
            Value::Array(mut found) => {
                if let Some(Some(label)) = labels.get(at) {
                    for hit in &mut found {
                        let index = hit["_index"].as_str().ok_or_else(|| lost(Lost::Unknown))?;
                        hit["_index"] = json!(format!("{label}:{index}"));
                    }
                }
                hits.extend(found);
            }
            _ => return Err(lost(Lost::Unknown)),
        }
    }
    // Ties are broken by ID, so that pages are stable across shards.
    hits.sort_by(|a, b| {
        let primary = if order.sorted {
            let ordering = compare(&a["sort"][0], &b["sort"][0]);
            // A missing value stays last in both directions.
            if order.descending && !a["sort"][0].is_null() && !b["sort"][0].is_null() {
                ordering.reverse()
            } else {
                ordering
            }
        } else {
            b["_score"]
                .as_f64()
                .unwrap_or(f64::MIN)
                .total_cmp(&a["_score"].as_f64().unwrap_or(f64::MIN))
        };
        primary
            .then_with(|| a["_id"].as_str().cmp(&b["_id"].as_str()))
            .then_with(|| a["_index"].as_str().cmp(&b["_index"].as_str()))
    });
    let page: Vec<Value> = hits
        .into_iter()
        .skip(from as usize)
        .take(size as usize)
        .collect();
    Ok((total, page, groups))
}

async fn collection(
    State(plan): State<Arc<Plan>>,
    Path((index, action)): Path<(String, String)>,
    method: Method,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let start = Instant::now();
    let run = async {
        let targets = remote::targets(&plan, &index)?;
        let request = Arc::new(Incoming::new(method.clone(), &headers, query, body)?);
        let shards = plan.shards.len();
        let read = matches!(method, Method::GET | Method::POST);
        match action.as_str() {
            "_count" if read => return remote::count(&plan, &targets, &request).await,
            // A scroll is opened below. Other URL options are refused.
            "_search"
                if read
                    && !request
                        .query
                        .as_deref()
                        .is_some_and(|query| query.starts_with("scroll=")) =>
            {
                return search(&plan, &targets, request, start).await;
            }
            _ => index_name(&index)
                .map_err(|_| invalid("only _search without URL options and _count accept several indexes or a remote cluster"))?,
        }
        match (action.as_str(), &method) {
            ("_bulk", &Method::POST | &Method::PUT) => bulk(&plan, &index, request, start).await,
            ("_search", &Method::POST | &Method::GET)
                if request
                    .query
                    .as_deref()
                    .is_some_and(|query| query.starts_with("scroll=")) =>
            {
                pit::scroll(&plan, &index, request, start).await
            }
            ("_mget", &Method::POST | &Method::GET) => {
                request.no_query()?;
                let body = request.json()?;
                let ids: Vec<&str> = object(&body, &["ids"])?
                    .get("ids")
                    .and_then(Value::as_array)
                    .filter(|ids| (1..=256).contains(&ids.len()))
                    .and_then(|ids| ids.iter().map(Value::as_str).collect())
                    .ok_or_else(|| invalid("expected 1 to 256 string ids"))?;
                let mut wanted: Vec<Vec<&str>> = vec![Vec::new(); shards];
                for id in &ids {
                    wanted[shard_of(id, shards)].push(id);
                }
                let bodies = wanted
                    .iter()
                    .map(|ids| {
                        (!ids.is_empty()).then(|| json!({"ids": ids}).to_string().into_bytes())
                    })
                    .collect();
                let target = format!("/{index}/_mget");
                let replies =
                    fan_out(&plan, &request, Method::POST, target, bodies, true, true).await;
                let mut docs: Vec<Option<std::vec::IntoIter<Value>>> = Vec::new();
                let mut answered = Vec::new();
                for reply in replies {
                    match reply {
                        None => docs.push(None),
                        Some(reply) => {
                            let reply = reply.map_err(lost)?;
                            docs.push(
                                match parsed(&reply).ok().map(|mut body| body["docs"].take()) {
                                    Some(Value::Array(found)) if reply.status == 200 => {
                                        Some(found.into_iter())
                                    }
                                    _ => None,
                                },
                            );
                            answered.push(reply);
                        }
                    }
                }
                uniform(&answered, &[200])?;
                let mut merged = Vec::with_capacity(ids.len());
                for id in &ids {
                    merged.push(
                        docs[shard_of(id, shards)]
                            .as_mut()
                            .and_then(Iterator::next)
                            .ok_or_else(|| lost(Lost::Unknown))?,
                    );
                }
                Ok(axum::Json(json!({"docs": merged})).into_response())
            }
            ("_mapping", &Method::GET) => {
                request.no_query()?;
                let target = format!("/{index}/_mapping");
                let call = request.call(&Method::GET, &target, &[]);
                Ok(pass(plan.shards[0].ask(&call, true).await.map_err(lost)?))
            }
            ("_refresh", &Method::POST | &Method::GET) => {
                request.no_query()?;
                let target = format!("/{index}/_refresh");
                let replies = all(fan_out(
                    &plan,
                    &request,
                    Method::POST,
                    target,
                    same_to_all(&plan, &[]),
                    true,
                    false,
                )
                .await)?;
                uniform(&replies, &[200])?;
                Ok(
                    axum::Json(json!({"_shards":{"total":shards,"successful":shards,"failed":0}}))
                        .into_response(),
                )
            }
            ("_delete_by_query" | "_update_by_query", &Method::POST) => {
                let mut target = format!("/{index}/{action}");
                if let Some(query) = request.query.as_deref().filter(|query| !query.is_empty()) {
                    // No known option name needs an escape, and one could
                    // hide max_docs from this check.
                    let hides = |pair: &str| {
                        let name = pair.split('=').next().unwrap_or(pair);
                        name.contains(['%', '+']) || name.contains("max_docs")
                    };
                    if query.split('&').any(hides) {
                        return Err(invalid(
                            "max_docs counts per shard and an escaped option name is not read, neither is accepted through the router",
                        ));
                    }
                    // Task numbers of several shards are no result.
                    if query.split('&').any(|pair| {
                        pair.starts_with("wait_for_completion=") && !pair.ends_with("=true")
                    }) {
                        return Err(invalid(
                            "wait_for_completion=false is not accepted through the router",
                        ));
                    }
                    target.push('?');
                    target.push_str(query);
                }
                // Rewriting every document needs no body.
                let bare = action == "_update_by_query" && request.body.is_empty();
                if !bare && request.json()?.get("max_docs").is_some() {
                    return Err(invalid(
                        "max_docs counts per shard and is not accepted through the router",
                    ));
                }
                let bodies = same_to_all(&plan, &request.body);
                let replies =
                    all(
                        fan_out(&plan, &request, Method::POST, target, bodies, false, false).await,
                    )?;
                uniform(&replies, &[200])?;
                let mut merged = json!({
                    "took": start.elapsed().as_millis() as u64, "timed_out": false, "version_conflicts": 0, "noops": 0, "retries": {"bulk": 0, "search": 0},
                    "throttled_millis": 0, "requests_per_second": -1.0, "throttled_until_millis": 0, "failures": [],
                });
                let mut counts = vec!["total", "deleted", "batches"];
                if action == "_update_by_query" {
                    counts.push("updated");
                }
                for name in counts {
                    let mut sum = 0;
                    for reply in &replies {
                        sum += parsed(reply)?[name]
                            .as_u64()
                            .ok_or_else(|| lost(Lost::Unknown))?;
                    }
                    merged[name] = json!(sum);
                }
                Ok(axum::Json(merged).into_response())
            }
            _ => Err(refuse(
                StatusCode::NOT_FOUND,
                "illegal_argument_exception",
                "this route is not available through the router, ask a member of one shard",
            )),
        }
    };
    run.await.unwrap_or_else(|response: Response| response)
}

async fn identity(State(plan): State<Arc<Plan>>) -> Response {
    let shards: Vec<Value> = plan
        .shards
        .iter()
        .enumerate()
        .map(|(number, shard)| json!({"shard": number, "members": shard.members.len()}))
        .collect();
    axum::Json(
        json!({"name":"rustsearch-router","version":env!("CARGO_PKG_VERSION"),"shards":shards,"remotes":plan.remotes.len()}),
    )
    .into_response()
}

/// The router for the shards a route file names.
pub fn router_app(file: &FsPath) -> Result<Router, Failure> {
    let text = std::fs::read_to_string(file)?;
    let mut plan = Plan::parse(&text)?;
    if let Some(name) = &plan.authority {
        let path = file.parent().unwrap_or(FsPath::new("")).join(name);
        let connector = crate::tls::trust(&path)?;
        let remotes = plan.remotes.iter_mut().map(|remote| &mut remote.entry);
        for shard in plan.shards.iter_mut().chain(remotes) {
            shard.tls = Some(connector.clone());
        }
    }
    let plan = Arc::new(plan);
    Ok(Router::new()
        .route("/", get(identity))
        .route("/healthz", get(|| async { StatusCode::OK }))
        .route("/_search", get(pit::page).post(pit::page))
        .route("/_search/point_in_time", axum::routing::delete(pit::close))
        .route(
            "/{index}/_search/point_in_time",
            axum::routing::post(pit::open),
        )
        .route(
            "/_search/scroll",
            get(pit::scrolled).post(pit::scrolled).delete(pit::scrolled),
        )
        .route("/{index}", any(whole_index))
        .route("/{index}/_doc", axum::routing::post(document))
        .route("/{index}/_doc/{id}", any(document))
        .route("/{index}/_create/{id}", any(document))
        .route("/{index}/_source/{id}", any(document))
        .route("/{index}/_update/{id}", any(document))
        .route("/{index}/{action}", any(collection))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(plan))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn murmur3_matches_its_published_vectors() {
        // Seed 0, from the reference implementation's test values.
        assert_eq!(murmur3(b""), 0);
        assert_eq!(murmur3(b"hello"), 0x248b_fa47);
        assert_eq!(murmur3(b"hello, world"), 0x149b_bb7f);
        assert_eq!(murmur3(b"abc"), 0xb3dd_93fa);
        assert_eq!(
            murmur3(b"The quick brown fox jumps over the lazy dog"),
            0x2e4f_f723
        );
        // The ID is hashed as UTF-16, so one ASCII letter is two bytes.
        assert_eq!(hash("a"), murmur3(&[b'a', 0]));
        assert_eq!(hash("\u{20ac}"), murmur3(&[0xac, 0x20]));
        assert_eq!(hash("\u{1f600}"), murmur3(&[0x3d, 0xd8, 0x00, 0xde]));
    }

    #[test]
    fn every_id_has_one_shard_and_the_shards_fill_evenly() {
        for shards in [1, 2, 3, 5, 8, 64] {
            let mut counts = vec![0usize; shards];
            for n in 0..20_000 {
                let id = format!("item-{n}");
                let shard = shard_of(&id, shards);
                assert_eq!(shard, shard_of(&id, shards));
                counts[shard] += 1;
            }
            let expected = 20_000 / shards;
            for count in counts {
                assert!(
                    count * 10 > expected * 8 && count * 10 < expected * 12,
                    "{shards}: {count}"
                );
            }
        }
    }

    #[test]
    fn negative_hashes_keep_their_signed_remainder() {
        // Computed with a separate implementation of the rule. The IDs
        // marked true hash to a negative number.
        for (id, three, five, negative) in [
            ("item-0", 0, 4, false),
            ("item-1", 0, 3, true),
            ("item-2", 2, 4, false),
            ("item-4", 0, 0, true),
            ("item-5", 1, 4, true),
            ("item-8", 1, 3, true),
            ("item-9", 1, 0, true),
            ("item-10", 2, 2, true),
            ("caf\u{e9}", 1, 2, true),
            ("\u{20ac}", 0, 1, true),
            ("\u{1f600}", 0, 3, false),
        ] {
            assert_eq!((hash(id) as i32) < 0, negative, "{id}");
            assert_eq!(shard_of(id, 3), three, "{id}");
            assert_eq!(shard_of(id, 5), five, "{id}");
        }
    }

    #[test]
    fn route_files_are_checked() {
        let good =
            "# two shards\nshard 0 127.0.0.1:19201 127.0.0.1:19202\n\nshard 1 127.0.0.1:19211\n";
        let plan = Plan::parse(good).unwrap();
        assert_eq!(plan.shards.len(), 2);
        assert_eq!(plan.shards[0].members.len(), 2);
        let plan = Plan::parse(&format!("remote eu-1 127.0.0.1:19301\n{good}")).unwrap();
        assert_eq!((plan.shards.len(), plan.remotes.len()), (2, 1));
        for bad in [
            "",
            "shard 1 127.0.0.1:19201",
            "shard 0 127.0.0.1:19201\nshard 2 127.0.0.1:19202",
            "shard 0",
            "shard 0 localhost:19201",
            "shard 0 192.0.2.1:19201",
            "shard 0 127.0.0.1:0",
            "shard 0 127.0.0.1:19201 127.0.0.1:19201",
            "shard 0 127.0.0.1:19201\nshard 1 127.0.0.1:19201",
            "node 0 127.0.0.1:19201",
            "shard zero 127.0.0.1:19201",
            "remote eu 127.0.0.1:19201",
            "shard 0 127.0.0.1:19201\nremote eu",
            "shard 0 127.0.0.1:19201\nremote 127.0.0.1:19202",
            "shard 0 127.0.0.1:19201\nremote EU 127.0.0.1:19202",
            "shard 0 127.0.0.1:19201\nremote eu 127.0.0.1:19201",
            "shard 0 127.0.0.1:19201\nremote eu 192.0.2.1:19202",
            "shard 0 127.0.0.1:19201\nremote eu 127.0.0.1:19202\nremote eu 127.0.0.1:19203",
        ] {
            assert!(Plan::parse(bad).is_err(), "{bad}");
        }
        let many: String = (0..65)
            .map(|n| format!("shard {n} 127.0.0.1:{}\n", 20000 + n))
            .collect();
        assert!(Plan::parse(&many).is_err());
    }

    #[test]
    fn sort_values_compare_with_missing_last() {
        use std::cmp::Ordering::*;
        assert_eq!(compare(&json!(1), &json!(2)), Less);
        assert_eq!(compare(&json!(-5), &json!(-5)), Equal);
        assert_eq!(compare(&json!(1.5), &json!(1)), Greater);
        assert_eq!(compare(&json!("a"), &json!("b")), Less);
        assert_eq!(compare(&json!(null), &json!(9)), Greater);
        assert_eq!(compare(&json!(9), &json!(null)), Less);
    }
}
