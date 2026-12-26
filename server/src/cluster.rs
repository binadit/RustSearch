//! Replicated writes for a group of local server processes on Unix.
//! Every member keeps a full copy. A write is applied, on every member and
//! in one order, only after a majority made it durable in the consensus log.
//! Peers talk over loopback TCP with a shared secret and optional mutual TLS.
use crate::{
    ApiError, Catalog, Changes, Entry, Result,
    consensus::{self, Hard, Message, Node, NodeId, Position, store::Store},
    invalid,
    query::Schema,
};
use axum::http::StatusCode;
use rustsearch_core::Index;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Failure = Box<dyn std::error::Error + Send + Sync>;

const STORE: &str = ".consensus";
const CURSOR: &str = ".cluster-applied";
const TICK: Duration = Duration::from_millis(100);
const COMMIT_WAIT: Duration = Duration::from_secs(10);
/// One encoded command. A larger request is refused before it is proposed.
pub(crate) const MAX_COMMAND: usize = 32 * 1024 * 1024;
const MAX_FRAME: usize = MAX_COMMAND + 8 * 1024 * 1024;
const ZERO: Position = Position { term: 0, index: 0 };
const MESSAGES: &[u8; 4] = b"RSP1";
const BATCH: u8 = 1;
const CREATE: u8 = 2;
const DELETE: u8 = 3;
/// Names every voting member with its addresses. The index name is empty.
const MEMBERS: u8 = 4;
const ROSTER: &str = ".cluster-members";
/// Records the identity of the process that first spoke for a member.
const SEAT: u8 = 5;
/// Sets or removes the write block of one index.
const BLOCK: u8 = 6;
/// A random value that is lost together with the directory.
const IDENTITY: &str = ".cluster-identity";
/// Applied entries kept for members that fall behind, unless configured.
const RETAIN: u64 = 4096;

mod snapshot;
mod wire;
mod witness;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    id: NodeId,
    peer: SocketAddr,
    http: SocketAddr,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    group: String,
    id: NodeId,
    secret: String,
    members: Vec<Member>,
    retain: Option<u64>,
    join: Option<bool>,
    tls: Option<TlsFiles>,
    witness: Option<PathBuf>,
}

/// Paths, relative to the cluster file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TlsFiles {
    cert: PathBuf,
    key: PathBuf,
    ca: PathBuf,
}

pub struct Config {
    group: [u8; 16],
    id: NodeId,
    secret: Vec<u8>,
    // The founding members. For a member that joins later, the members it
    // may talk to until a snapshot names the real ones.
    members: Vec<Member>,
    retain: u64,
    join: bool,
    // Read from the data directory, 32 hexadecimal digits.
    identity: String,
    tls: Option<wire::Tls>,
    https: bool,
    // Outside the data directory, so that it does not go back with it.
    witness: Option<PathBuf>,
}

/// The voting members and the highest identity ever given out. An identity
/// is never used twice, so a replaced member cannot come back as itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Roster {
    members: Vec<Member>,
    highest: NodeId,
    // The identity of the directory behind each member, once the group has
    // logged it. A process that presents another one lost that directory.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    seats: BTreeMap<NodeId, String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Seat {
    id: NodeId,
    identity: String,
}

fn identity(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Roster {
    fn ids(&self) -> Vec<NodeId> {
        self.members.iter().map(|member| member.id).collect()
    }

    fn find(&self, id: NodeId) -> Option<Member> {
        self.members.iter().find(|member| member.id == id).copied()
    }

    fn valid(&self) -> bool {
        let mut ids = self.ids();
        ids.sort_unstable();
        ids.dedup();
        let mut addresses: Vec<_> = self
            .members
            .iter()
            .flat_map(|member| [member.peer, member.http])
            .collect();
        addresses.sort();
        addresses.dedup();
        !ids.is_empty()
            && ids.len() == self.members.len()
            && ids.len() <= consensus::MAX_MEMBERS
            && ids.iter().all(|id| *id != 0 && *id <= self.highest)
            && addresses.len() == 2 * ids.len()
            && addresses
                .iter()
                .all(|a| a.ip().is_loopback() && a.port() != 0)
            && self
                .seats
                .iter()
                .all(|(id, seat)| ids.contains(id) && identity(seat))
    }

    /// The members after one more applied command, if it changes them. A
    /// change of members keeps the seats of those who stay. A seat is
    /// given once, to the first identity the log names for a member.
    fn follow(&self, payload: &[u8]) -> Option<Self> {
        match header(payload)? {
            (MEMBERS, "", body) => {
                let mut next = Self::parse(body)?;
                next.seats = self.seats.clone();
                next.seats
                    .retain(|id, _| next.members.iter().any(|m| m.id == *id));
                Some(next)
            }
            (SEAT, "", body) => {
                let seat: Seat = serde_json::from_slice(body).ok()?;
                let mut next = self.clone();
                if next.find(seat.id).is_some() && identity(&seat.identity) {
                    next.seats.entry(seat.id).or_insert(seat.identity);
                }
                Some(next)
            }
            _ => None,
        }
    }

    fn parse(body: &[u8]) -> Option<Self> {
        serde_json::from_slice::<Self>(body)
            .ok()
            .filter(Self::valid)
    }
}

/// The roster a logged command carries, if it is a membership change.
fn roster(payload: &[u8]) -> Option<Roster> {
    match header(payload)? {
        (MEMBERS, "", body) => Roster::parse(body),
        _ => None,
    }
}

/// Tells the consensus log which entries change the voting members.
fn membership(payload: &[u8]) -> Option<Vec<NodeId>> {
    // Every other command is recognized by its first byte alone.
    (payload.first() == Some(&MEMBERS))
        .then(|| roster(payload))
        .flatten()
        .map(|roster| roster.ids())
}

fn read_roster(dir: &Path) -> io::Result<Option<Roster>> {
    let bytes = match fs::read(dir.join(ROSTER)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    bytes
        .split_last_chunk::<4>()
        .filter(|(body, sum)| crc32fast::hash(body).to_be_bytes() == **sum)
        .and_then(|(body, _)| Roster::parse(body))
        .map(Some)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid member list"))
}

/// Durable before the position that names it is recorded as applied.
fn write_roster(dir: &Path, roster: &Roster) -> io::Result<()> {
    let body = serde_json::to_vec(roster)?;
    let mut file = tempfile::Builder::new()
        .prefix(".pending-")
        .tempfile_in(dir)?;
    file.write_all(&body)?;
    file.write_all(&crc32fast::hash(&body).to_be_bytes())?;
    file.as_file().sync_all()?;
    file.persist(dir.join(ROSTER))?;
    crate::publication::sync(dir)
}

impl Config {
    /// Read a private JSON file. Every address must be loopback.
    pub fn load(path: &Path) -> std::result::Result<Self, Failure> {
        use std::os::unix::fs::MetadataExt;
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || meta.mode() & 0o7777 != 0o600 || meta.len() > 65536 {
            return Err("cluster file must be a regular file with mode 0600".into());
        }
        let file: File =
            serde_json::from_slice(&fs::read(path)?).map_err(|_| "invalid cluster file")?;
        let mut group = [0; 16];
        if file.group.len() != 32 || !file.group.is_ascii() {
            return Err("cluster group must be 32 hexadecimal digits".into());
        }
        for (byte, pair) in group.iter_mut().zip(file.group.as_bytes().chunks(2)) {
            let text = std::str::from_utf8(pair)?;
            *byte = u8::from_str_radix(text, 16).map_err(|_| "invalid cluster group")?;
        }
        let ids: Vec<_> = file.members.iter().map(|member| member.id).collect();
        let mut addresses: Vec<_> = file
            .members
            .iter()
            .flat_map(|member| [member.peer, member.http])
            .collect();
        addresses.sort();
        addresses.dedup();
        if group == [0; 16]
            || file.secret.len() < 32
            || file.secret.len() > 1024
            || file
                .retain
                .is_some_and(|retain| !(1..=1_000_000).contains(&retain))
            || addresses.len() != 2 * ids.len()
            || addresses
                .iter()
                .any(|a| !a.ip().is_loopback() || a.port() == 0)
            || !ids.contains(&file.id)
            || ids.contains(&0)
            || ids.len() > consensus::MAX_MEMBERS
            // A founding group has an odd size. A joining member lists
            // whoever it may hear from, and that list decides no vote.
            || (file.join != Some(true)
                && Node::restore(file.id, &ids, Hard::default(), ZERO, Vec::new(), 0, 0).is_none())
        {
            return Err(
                "cluster file needs a nonzero group, a secret of 32 to 1024 bytes, 1, 3, 5 or 7 members with distinct loopback addresses and, if set, retain from 1 to 1000000"
                    .into(),
            );
        }
        let base = path.parent().unwrap_or(Path::new("."));
        let tls = file
            .tls
            .map(|tls| {
                let [cert, key, ca] = [tls.cert, tls.key, tls.ca].map(|path| base.join(path));
                wire::Tls::load(&cert, &key, &ca, group, file.id)
            })
            .transpose()?;
        Ok(Self {
            group,
            tls,
            id: file.id,
            secret: file.secret.into_bytes(),
            members: file.members,
            retain: file.retain.unwrap_or(RETAIN),
            join: file.join == Some(true),
            identity: String::new(),
            https: false,
            witness: file.witness.map(|path| base.join(path)),
        })
    }

    /// Clients reach every member of the group over HTTPS.
    pub(crate) fn over_https(mut self) -> Self {
        self.https = true;
        self
    }
}

fn unavailable(kind: &'static str, reason: String) -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, kind, reason)
}

fn uncertain() -> ApiError {
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "publication_uncertain",
        "the group has not confirmed this write, read the stored result from the leader before retrying"
            .into(),
    )
}

pub(crate) fn unsupported() -> ApiError {
    invalid("this operation is not available in cluster mode")
}

#[derive(Serialize)]
struct BatchRef<'a> {
    term: u64,
    before: u64,
    partial: bool,
    changes: &'a Changes,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    term: u64,
    before: u64,
    partial: bool,
    changes: Changes,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    term: u64,
    schema: Schema,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delete {
    term: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Block {
    term: u64,
    blocked: bool,
}

fn command(kind: u8, index: &str, body: &impl Serialize) -> Result<Vec<u8>> {
    struct Limited(Vec<u8>);
    impl Write for Limited {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data.len() > MAX_COMMAND - self.0.len() {
                return Err(io::Error::other("command too large"));
            }
            self.0.extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let name = u8::try_from(index.len()).map_err(|_| ApiError::internal())?;
    let mut out = Limited(vec![kind, name]);
    out.0.extend_from_slice(index.as_bytes());
    serde_json::to_writer(&mut out, body).map_err(|_| {
        ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "content_too_long_exception",
            "request exceeds the replicated command limit".into(),
        )
    })?;
    Ok(out.0)
}

/// Kind, index name and JSON body of a logged command.
fn header(payload: &[u8]) -> Option<(u8, &str, &[u8])> {
    let (&kind, rest) = payload.split_first()?;
    let (&length, rest) = rest.split_first()?;
    let (name, body) = rest.split_at_checked(usize::from(length))?;
    Some((kind, std::str::from_utf8(name).ok()?, body))
}

enum Outcome {
    Batch(Vec<Option<String>>),
    Done,
    Refused(ApiError),
    /// Never logged, or another entry took its position. It cannot apply.
    Lost,
}

enum Event {
    Message(NodeId, Message),
    Propose {
        term: u64,
        payload: Vec<u8>,
        reply: mpsc::Sender<Outcome>,
    },
    /// A membership change. The payload names the wanted members.
    Reconfigure {
        payload: Vec<u8>,
        reply: mpsc::Sender<Outcome>,
    },
    /// A checked copy of a peer's applied state, staged for adoption.
    Snapshot(snapshot::Offer),
    /// The leader may record the identity of a member that has none yet.
    Seat,
    Stop,
}

#[derive(Default)]
struct Shared {
    term: u64,
    leading: bool,
    leader: Option<NodeId>,
    commit: u64,
    applied: u64,
    last: u64,
    base: u64,
    adopted: u64,
    reused: u64,
    // Logged commands not yet applied, by index name. Empty names count
    // commands that change the set of indexes and block every write.
    pending: HashMap<String, usize>,
    failed: bool,
    // The members as this one knows them now, committed or not.
    roster: Roster,
    // The identity each peer presented on its latest accepted connection,
    // and the members whose latest connection presented a wrong one.
    seen: BTreeMap<NodeId, String>,
    rejected: std::collections::BTreeSet<NodeId>,
    // Members that miss entries they confirmed to this leader.
    rolled_back: Vec<NodeId>,
}

/// One step of a membership change.
pub(crate) enum Change {
    Add(Member),
    Remove(NodeId),
}

pub(crate) struct Handle {
    id: NodeId,
    /// How clients reach the members, for the addresses this member names.
    scheme: &'static str,
    events: mpsc::SyncSender<Event>,
    shared: Mutex<Shared>,
    /// Document writes share this lock. Index creation and deletion take it
    /// exclusively, before any catalog lock, for the whole request.
    pub(crate) order: RwLock<()>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

/// Stops the member when the catalog that owns it goes away.
pub(crate) struct Owner(pub(crate) Arc<Handle>);
impl Drop for Owner {
    fn drop(&mut self) {
        for task in self
            .0
            .tasks
            .lock()
            .map(|mut t| std::mem::take(&mut *t))
            .unwrap_or_default()
        {
            task.abort();
        }
        let _ = self.0.events.send(Event::Stop);
        let thread = self.0.thread.lock().ok().and_then(|mut slot| slot.take());
        if let Some(thread) = thread
            && thread.thread().id() != std::thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

/// What an index needs to route its writes through the group.
pub(crate) struct Binding {
    handle: Arc<Handle>,
    name: String,
    // Leader term observed when the writer took the per-index guard.
    term: AtomicU64,
}

impl Binding {
    pub(crate) fn new(handle: &Arc<Handle>, name: &str) -> Self {
        Self {
            handle: handle.clone(),
            name: name.to_owned(),
            term: AtomicU64::new(0),
        }
    }

    /// Called with the per-index write guard held, before reading any state.
    pub(crate) fn admit(&self) -> Result<()> {
        self.term
            .store(self.handle.gate(&self.name)?, Ordering::Release);
        Ok(())
    }

    pub(crate) fn apply(
        &self,
        entry: &Entry,
        changes: &Changes,
        partial: bool,
    ) -> Result<Vec<Option<String>>> {
        let clock = entry.read()?.index.clock();
        let body = BatchRef {
            term: clock.primary_term,
            before: clock.seq_no,
            partial,
            changes,
        };
        let payload = command(BATCH, &self.name, &body)?;
        match self
            .handle
            .submit(self.term.load(Ordering::Acquire), payload)?
        {
            Outcome::Batch(result) => Ok(result),
            _ => Err(ApiError::internal()),
        }
    }
}

impl Handle {
    fn hint(&self, shared: &Shared) -> String {
        shared.leader.and_then(|id| shared.roster.find(id)).map_or(
            "no leader is known yet".into(),
            |member| {
                format!(
                    "send writes to the leader at {}://{}",
                    self.scheme, member.http
                )
            },
        )
    }

    /// Admit a write to this index only on a leader with nothing unresolved
    /// for it. Returns the term the proposal must still hold.
    fn gate(&self, index: &str) -> Result<u64> {
        let shared = self.shared.lock().map_err(|_| ApiError::internal())?;
        if shared.failed {
            return Err(unavailable(
                "cluster_member_failed",
                "this member stopped applying the log, restart it".into(),
            ));
        }
        if !shared.leading {
            return Err(unavailable("cluster_not_leader", self.hint(&shared)));
        }
        if shared.pending.contains_key(index) || shared.pending.contains_key("") {
            return Err(unavailable(
                "cluster_write_pending",
                "an earlier write to this index is not resolved yet".into(),
            ));
        }
        Ok(shared.term)
    }

    /// Only the leader knows which indexes exist. Refuse like a write.
    pub(crate) fn leading(&self) -> Result<()> {
        self.gate("").map(|_| ())
    }

    fn submit(&self, term: u64, payload: Vec<u8>) -> Result<Outcome> {
        let (reply, outcome) = mpsc::channel();
        let event = Event::Propose {
            term,
            payload,
            reply,
        };
        self.send(event, outcome)
    }

    fn send(&self, event: Event, outcome: mpsc::Receiver<Outcome>) -> Result<Outcome> {
        self.events.try_send(event).map_err(|_| {
            ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "the member is busy".into(),
            )
        })?;
        match outcome.recv_timeout(COMMIT_WAIT) {
            Ok(Outcome::Refused(error)) => Err(error),
            Ok(Outcome::Lost) => Err(unavailable(
                "cluster_not_leader",
                "leadership changed before the write was confirmed, it was not applied".into(),
            )),
            Ok(done) => Ok(done),
            // Still waiting for a majority, or this member stopped with
            // the command in its log. Another leader may yet commit it.
            Err(_) => Err(uncertain()),
        }
    }

    pub(crate) fn create(&self, index: &str, schema: Schema) -> Result<()> {
        let term = (getrandom::u64().map_err(|_| ApiError::internal())? >> 12) + 1;
        let payload = command(CREATE, index, &Create { term, schema })?;
        self.submit(self.gate(index)?, payload).map(|_| ())
    }

    pub(crate) fn delete(&self, index: &str, term: u64) -> Result<()> {
        let payload = command(DELETE, index, &Delete { term })?;
        self.submit(self.gate(index)?, payload).map(|_| ())
    }

    /// The caller holds the write guard of the index and was admitted under
    /// it, so every earlier batch is applied and no later one can start.
    pub(crate) fn block(&self, index: &str, term: u64, blocked: bool) -> Result<()> {
        let payload = command(BLOCK, index, &Block { term, blocked })?;
        self.submit(self.gate(index)?, payload).map(|_| ())
    }

    /// Add one member or remove one, on the leader. The change is applied
    /// on every member once a majority of the changed group has logged it.
    pub(crate) fn reconfigure(&self, change: Change) -> Result<()> {
        let payload = {
            let shared = self.shared.lock().map_err(|_| ApiError::internal())?;
            if shared.failed {
                return Err(unavailable(
                    "cluster_member_failed",
                    "this member stopped applying the log, restart it".into(),
                ));
            }
            if !shared.leading {
                return Err(unavailable("cluster_not_leader", self.hint(&shared)));
            }
            let mut wanted = shared.roster.clone();
            // Seats follow the log on every member, not this request.
            wanted.seats.clear();
            match change {
                Change::Add(member) => {
                    if member.id <= wanted.highest {
                        return Err(invalid(
                            "a member id is never used twice, choose one above every earlier id",
                        ));
                    }
                    wanted.highest = member.id;
                    wanted.members.push(member);
                }
                Change::Remove(id) => {
                    if id == self.id {
                        return Err(invalid(
                            "the leader cannot remove itself, stop it and ask the next leader",
                        ));
                    }
                    if wanted.find(id).is_none() {
                        return Err(invalid("no such member"));
                    }
                    wanted.members.retain(|member| member.id != id);
                }
            }
            if !wanted.valid() {
                return Err(invalid(
                    "a group has 1 to 7 members with distinct loopback addresses",
                ));
            }

            command(MEMBERS, "", &wanted)?
        };
        let (reply, outcome) = mpsc::channel();
        self.send(Event::Reconfigure { payload, reply }, outcome)
            .map(|_| ())
    }

    pub(crate) fn status(&self) -> serde_json::Value {
        let Ok(shared) = self.shared.lock() else {
            return serde_json::json!({"role":"member","error":true});
        };
        let leader = shared
            .leader
            .and_then(|id| shared.roster.find(id))
            .map(|member| member.http);
        let members: Vec<_> = shared
            .roster
            .members
            .iter()
            .map(|member| {
                serde_json::json!({"id": member.id, "http": format!("{}://{}", self.scheme, member.http),
                "seated": shared.roster.seats.contains_key(&member.id)})
            })
            .collect();
        let rejected: Vec<_> = shared
            .rejected
            .iter()
            .filter(|id| shared.roster.find(**id).is_some())
            .collect();
        serde_json::json!({
            "role": if shared.leading { "leader" } else { "member" },
            "member": self.id,
            "term": shared.term,
            "leader": leader.map(|address| format!("{}://{address}", self.scheme)),
            "commit": shared.commit,
            "applied": shared.applied,
            "last": shared.last,
            "base": shared.base,
            "adopted": shared.adopted,
            "reused": shared.reused,
            "members": members,
            "voter": shared.roster.find(self.id).is_some(),
            "rejected": rejected,
            "rolled_back": shared.rolled_back,
            "error": shared.failed,
        })
    }
}

fn read_cursor(path: &Path) -> io::Result<u64> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let valid = bytes.len() == 12 && crc32fast::hash(&bytes[..8]).to_be_bytes() == bytes[8..];
    let index: [u8; 8] = bytes
        .get(..8)
        .filter(|_| valid)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid apply cursor"))?;
    Ok(u64::from_be_bytes(index))
}

/// The cursor may trail the catalog. It must never run ahead of it.
fn write_cursor(dir: &Path, index: u64, publish: bool) -> io::Result<()> {
    let mut file = tempfile::Builder::new()
        .prefix(".pending-")
        .tempfile_in(dir)?;
    file.write_all(&index.to_be_bytes())?;
    file.write_all(&crc32fast::hash(&index.to_be_bytes()).to_be_bytes())?;
    file.as_file().sync_all()?;
    file.persist(dir.join(CURSOR))?;
    if publish {
        crate::publication::sync(dir)?;
    }
    Ok(())
}

/// Everything the member thread owns.
pub(crate) struct Pending {
    node: Node,
    store: Store,
    witness: Option<witness::Witness>,
    inbox: mpsc::Receiver<Event>,
    listener: std::net::TcpListener,
    config: Config,
    durable: Roster,
}

/// Open or bootstrap the durable member state before any index is loaded.
pub(crate) fn prepare(
    dir: &Path,
    config: Config,
    empty: bool,
    bind: Option<SocketAddr>,
) -> std::result::Result<(Arc<Handle>, Pending), Failure> {
    let mut config = config;
    let own = config.members.iter().find(|member| member.id == config.id);
    if bind.is_some_and(|bind| own.is_none_or(|member| member.http != bind)) {
        return Err("--bind must equal this member's http address in the cluster file".into());
    }
    let path = dir.join(STORE);
    let (store, hard, base, log) = if path.symlink_metadata().is_ok() {
        Store::open(&path, config.group, config.id)
            .map_err(|_| "consensus state is damaged, in use or belongs to another member")?
    } else if dir.join(CURSOR).symlink_metadata().is_ok() {
        return Err("the consensus state of this member is missing".into());
    } else {
        // Copies must start equal. Only an empty catalog can join a new group.
        if !empty {
            return Err("a new cluster member needs an empty data directory".into());
        }
        let staging = tempfile::Builder::new()
            .prefix(".consensus-")
            .tempdir_in(dir)?;
        drop(Store::initialize(staging.path(), config.group, config.id)?);
        fs::rename(staging.path(), &path)?;
        drop(staging.keep());
        crate::publication::sync(dir)?;
        Store::open(&path, config.group, config.id)?
    };
    // Finish or discard an interrupted installation before reading its result.
    snapshot::recover(dir, base)?;
    // Durable before this member says anything to a peer.
    config.identity = match fs::read_to_string(dir.join(IDENTITY)) {
        Ok(text) if identity(&text) => text,
        Ok(_) => return Err("the identity of this member is damaged".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut bytes = [0; 16];
            getrandom::fill(&mut bytes).map_err(|_| "entropy unavailable")?;
            let text: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            let mut file = tempfile::Builder::new()
                .prefix(".pending-")
                .tempfile_in(dir)?;
            file.write_all(text.as_bytes())?;
            file.as_file().sync_all()?;
            file.persist(dir.join(IDENTITY))?;
            crate::publication::sync(dir)?;
            text
        }
        Err(error) => return Err(error.into()),
    };
    let applied = read_cursor(&dir.join(CURSOR))?;
    // The members named by the last applied change. Before any change these
    // are the founders. A member that joins knows none until it adopts the
    // state of the group, which names them.
    let durable = match read_roster(dir)? {
        Some(roster) => roster,
        None if config.join && applied == 0 && base == ZERO => Roster::default(),
        None if config.join => return Err("the member list of this member is missing".into()),
        None => Roster {
            highest: config.members.iter().map(|m| m.id).max().unwrap_or(0),
            members: config.members.clone(),
            seats: BTreeMap::new(),
        },
    };
    let seed = getrandom::u64().map_err(|_| "entropy unavailable")?;
    let node = Node::restore_with(
        config.id,
        &durable.ids(),
        hard,
        base,
        log,
        applied,
        seed,
        membership,
    )
    .ok_or("consensus state does not match the cluster file or the apply cursor")?;
    let own = config
        .members
        .iter()
        .find(|member| member.id == config.id)
        .ok_or("missing own member")?;
    let witness = witness::Witness::open(
        config.witness.as_deref(),
        dir,
        (config.group, config.id, &config.identity),
        node.hard(),
        node.last(),
    )?;
    let listener = std::net::TcpListener::bind(own.peer)?;
    listener.set_nonblocking(true)?;
    let (events, inbox) = mpsc::sync_channel(4096);
    let handle = Arc::new(Handle {
        id: config.id,
        scheme: if config.https { "https" } else { "http" },
        events,
        shared: Mutex::new(Shared {
            term: hard.term,
            applied,
            commit: applied,
            base: base.index,
            roster: durable.clone(),
            ..Shared::default()
        }),
        order: RwLock::new(()),
        thread: Mutex::new(None),
        tasks: Mutex::new(Vec::new()),
    });
    Ok((
        handle,
        Pending {
            node,
            store,
            witness,
            inbox,
            listener,
            config,
            durable,
        },
    ))
}

/// Start the member once the catalog exists. Requires a Tokio runtime.
pub(crate) fn start(
    catalog: &Arc<Catalog>,
    handle: &Arc<Handle>,
    pending: Pending,
) -> std::result::Result<(), Failure> {
    let Pending {
        node,
        store,
        witness,
        inbox,
        listener,
        config,
        durable,
    } = pending;
    let config = Arc::new(config);
    let mut tasks = Vec::new();
    let listener = tokio::net::TcpListener::from_std(listener)?;
    tasks.push(tokio::spawn(accept(
        config.clone(),
        listener,
        Arc::downgrade(handle),
        catalog.dir.clone(),
        Arc::downgrade(catalog),
    )));
    *handle.tasks.lock().map_err(|_| "task registry")? = tasks;
    let mut member = Runner {
        node,
        store,
        witness,
        catalog: Arc::downgrade(catalog),
        handle: handle.clone(),
        outbound: BTreeMap::new(),
        waiting: BTreeMap::new(),
        dir: catalog.dir.clone(),
        config,
        sending: Arc::new(Mutex::new(BTreeMap::new())),
        adopted: 0,
        reused: 0,
        seating: None,
        asked: false,
        effective: durable.clone(),
        durable,
        runtime: tokio::runtime::Handle::current(),
    };
    member.reconcile();
    let thread = std::thread::Builder::new()
        .name("consensus".into())
        .spawn(move || member.run(inbox))?;
    *handle.thread.lock().map_err(|_| "thread registry")? = Some(thread);
    Ok(())
}

fn hello(config: &Config, to: NodeId, magic: &[u8; 4]) -> Vec<u8> {
    let mut bytes = magic.to_vec();
    bytes.extend_from_slice(&config.group);
    bytes.push(config.id);
    bytes.push(to);
    bytes.extend_from_slice(&(config.secret.len() as u16).to_be_bytes());
    bytes.extend_from_slice(&config.secret);
    bytes.extend_from_slice(config.identity.as_bytes());
    bytes
}

fn welcome(id: NodeId) -> [u8; 5] {
    [b'R', b'S', b'W', b'1', id]
}

async fn dial(
    config: Arc<Config>,
    member: Member,
    mut queue: tokio::sync::mpsc::Receiver<Vec<u8>>,
) {
    loop {
        let Ok(mut stream) = wire::Wire::dial(config.tls.as_ref(), member).await else {
            tokio::time::sleep(Duration::from_millis(200)).await;
            // Election messages go stale quickly. Do not replay a backlog.
            while queue.try_recv().is_ok() {}
            if queue.is_closed() {
                return;
            }
            continue;
        };
        // Dialing a loopback port nobody listens on can connect a socket to
        // itself. Require the answer only the intended member gives.
        let mut answer = [0; 5];
        let greeted = stream
            .write_all(&hello(&config, member.id, MESSAGES))
            .await
            .is_ok()
            && stream.flush().await.is_ok()
            && matches!(
                tokio::time::timeout(Duration::from_secs(2), stream.read_exact(&mut answer)).await,
                Ok(Ok(_))
            )
            && answer == welcome(member.id);
        if !greeted {
            drop(stream);
            tokio::time::sleep(Duration::from_millis(200)).await;
            // Something else can listen in the place of a stopped member.
            while queue.try_recv().is_ok() {}
            if queue.is_closed() {
                return;
            }
            continue;
        }
        while let Some(frame) = queue.recv().await {
            let length = (frame.len() as u32).to_be_bytes();
            if stream.write_all(&length).await.is_err()
                || stream.write_all(&frame).await.is_err()
                || stream.flush().await.is_err()
            {
                break;
            }
        }
        if queue.is_closed() {
            return;
        }
    }
}

async fn accept(
    config: Arc<Config>,
    listener: tokio::net::TcpListener,
    handle: Weak<Handle>,
    dir: PathBuf,
    catalog: Weak<Catalog>,
) {
    let receiving = Arc::new(Receiving {
        catalog,
        busy: Default::default(),
        whole: Default::default(),
    });
    let mut connections = tokio::task::JoinSet::new();
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        // Dropping the set with this task closes every accepted connection.
        while connections.try_join_next().is_some() {}
        if connections.len() < 64 {
            connections.spawn(receive(
                config.clone(),
                stream,
                handle.clone(),
                dir.clone(),
                receiving.clone(),
            ));
        }
    }
}

/// What incoming state transfers share.
struct Receiving {
    catalog: Weak<Catalog>,
    // One at a time bounds the disk they can take.
    busy: std::sync::atomic::AtomicBool,
    // The last one could not continue from this member's own copies. Ask
    // for everything instead of failing the same way again.
    whole: std::sync::atomic::AtomicBool,
}

impl Receiving {
    /// Link every index this member can continue from.
    fn held(&self, staging: &Path) -> Vec<snapshot::Held> {
        let mut held = Vec::new();
        if self.whole.load(Ordering::Acquire) {
            return held;
        }
        let Some(catalog) = self.catalog.upgrade() else {
            return held;
        };
        let Ok(indices) = catalog.indices.read() else {
            return held;
        };
        for (name, entry) in indices.iter() {
            let directory = format!("index-{name}");
            let to = staging.join(&directory);
            let linked = entry
                .read()
                .ok()
                .filter(|generation| generation.path.is_none())
                .and_then(|generation| {
                    let from = catalog.dir.join(&directory);
                    generation.index.branch(&from, &to).ok()
                });
            match linked {
                Some(clock) => held.push(snapshot::Held {
                    name: name.clone(),
                    clock,
                }),
                // The sender supplies this one completely.
                None => drop(fs::remove_dir_all(&to)),
            }
        }
        held
    }
}

async fn receive(
    config: Arc<Config>,
    stream: tokio::net::TcpStream,
    handle: Weak<Handle>,
    dir: PathBuf,
    receiving: Arc<Receiving>,
) {
    use subtle::ConstantTimeEq;
    let Ok(mut stream) = wire::Wire::accept(config.tls.as_ref(), stream).await else {
        return;
    };
    let expected = hello(&config, config.id, MESSAGES);
    let mut greeting = vec![0; expected.len()];
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read_exact(&mut greeting));
    if !matches!(read.await, Ok(Ok(_))) {
        return;
    }
    // Everything but the sender must match, compared without early exit.
    let from = greeting[20];
    greeting[20] = config.id;
    let tail = greeting.len() - config.identity.len();
    let presented = String::from_utf8_lossy(&greeting[tail..]).into_owned();
    greeting[tail..].copy_from_slice(config.identity.as_bytes());
    // The purpose of the connection is not a secret.
    let delta = greeting[..4] == snapshot::MAGIC_DELTA[..];
    let transfer = delta || greeting[..4] == snapshot::MAGIC[..];
    if transfer {
        greeting[..4].copy_from_slice(MESSAGES);
    }
    // Who belongs to the group changes with its log. The secret admits a
    // sender, and the log decides what its messages are worth.
    let known = from != 0 && from != config.id;
    if !bool::from(greeting.ct_eq(&expected))
        || !known
        || !identity(&presented)
        || !stream.proves(config.tls.as_ref(), from)
    {
        return;
    }
    // A member is the directory the group first heard under its number. A
    // process that presents another identity lost its vote and its log,
    // and nothing it says counts here.
    let events = {
        let Some(handle) = handle.upgrade() else {
            return;
        };
        let Ok(mut shared) = handle.shared.lock() else {
            return;
        };
        if shared
            .roster
            .seats
            .get(&from)
            .is_some_and(|seat| *seat != presented)
        {
            shared.seen.remove(&from);
            if shared.rejected.insert(from) {
                eprintln!(
                    "RustSearch cluster member {from} presents a new identity, so it lost its directory. Remove it and add a member with a new id"
                );
            }
            return;
        }
        shared.rejected.remove(&from);
        shared.seen.insert(from, presented);
        handle.events.clone()
    };
    if stream.write_all(&welcome(config.id)).await.is_err() || stream.flush().await.is_err() {
        return;
    }
    if transfer {
        if receiving.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Ok(stream) = stream.into_blocking() {
            let shared = receiving.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let mut linked = false;
                let held = delta.then_some(|staging: &Path| {
                    let held = shared.held(staging);
                    linked = !held.is_empty();
                    held
                });
                let failed = snapshot::receive(stream, from, &dir, &events, held).is_err();
                shared.whole.store(failed && linked, Ordering::Release);
            })
            .await;
        }
        receiving.busy.store(false, Ordering::Release);
        return;
    }
    loop {
        let mut length = [0; 4];
        if stream.read_exact(&mut length).await.is_err() {
            return;
        }
        let length = u32::from_be_bytes(length) as usize;
        if length > MAX_FRAME {
            return;
        }
        let mut frame = vec![0; length];
        if stream.read_exact(&mut frame).await.is_err() {
            return;
        }
        let Some(message) = decode(&frame) else {
            return;
        };
        // A full inbox drops the message. The protocol tolerates loss.
        if let Err(mpsc::TrySendError::Disconnected(_)) =
            events.try_send(Event::Message(from, message))
        {
            return;
        }
    }
}

fn encode(message: &Message) -> Vec<u8> {
    let mut out = Vec::new();
    let number = |out: &mut Vec<u8>, value: u64| out.extend_from_slice(&value.to_be_bytes());
    match message {
        Message::RequestVote { term, last } => {
            out.push(1);
            number(&mut out, *term);
            number(&mut out, last.term);
            number(&mut out, last.index);
        }
        Message::Vote { term, granted } => {
            out.push(2);
            number(&mut out, *term);
            out.push(u8::from(*granted));
        }
        Message::Append {
            term,
            previous,
            entries,
            commit,
        } => {
            out.push(3);
            number(&mut out, *term);
            number(&mut out, previous.term);
            number(&mut out, previous.index);
            number(&mut out, *commit);
            number(&mut out, entries.len() as u64);
            for entry in entries {
                number(&mut out, entry.term);
                number(&mut out, entry.payload.len() as u64);
                out.extend_from_slice(&entry.payload);
            }
        }
        Message::Install { term, last, voters } => {
            out.push(5);
            number(&mut out, *term);
            number(&mut out, last.term);
            number(&mut out, last.index);
            out.push(voters.len() as u8);
            out.extend_from_slice(voters);
        }
        Message::Appended {
            term,
            matched,
            hint,
        } => {
            out.push(4);
            number(&mut out, *term);
            out.push(u8::from(matched.is_some()));
            number(&mut out, matched.unwrap_or(0));
            number(&mut out, *hint);
        }
    }
    out
}

fn decode(frame: &[u8]) -> Option<Message> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, count: usize) -> Option<&'a [u8]> {
            let (head, tail) = self.0.split_at_checked(count)?;
            self.0 = tail;
            Some(head)
        }
        fn number(&mut self) -> Option<u64> {
            Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
        }
        fn flag(&mut self) -> Option<bool> {
            match self.take(1)? {
                [0] => Some(false),
                [1] => Some(true),
                _ => None,
            }
        }
    }
    let (&kind, rest) = frame.split_first()?;
    let mut input = Reader(rest);
    let term = input.number()?;
    let message = match kind {
        1 => Message::RequestVote {
            term,
            last: Position {
                term: input.number()?,
                index: input.number()?,
            },
        },
        2 => Message::Vote {
            term,
            granted: input.flag()?,
        },
        3 => {
            let previous = Position {
                term: input.number()?,
                index: input.number()?,
            };
            let commit = input.number()?;
            let count = input.number()?;
            let mut entries = Vec::new();
            for _ in 0..count {
                let term = input.number()?;
                let length = usize::try_from(input.number()?).ok()?;
                entries.push(consensus::Entry {
                    term,
                    payload: input.take(length)?.to_vec(),
                });
            }
            Message::Append {
                term,
                previous,
                entries,
                commit,
            }
        }
        4 => {
            let matched = input.flag()?;
            let index = input.number()?;
            Message::Appended {
                term,
                matched: matched.then_some(index),
                hint: input.number()?,
            }
        }
        5 => Message::Install {
            term,
            last: Position {
                term: input.number()?,
                index: input.number()?,
            },
            voters: {
                let count = usize::from(input.take(1)?[0]);
                input.take(count)?.to_vec()
            },
        },
        _ => return None,
    };
    input.0.is_empty().then_some(message)
}

struct Runner {
    node: Node,
    store: Store,
    witness: Option<witness::Witness>,
    catalog: Weak<Catalog>,
    handle: Arc<Handle>,
    // One connection per member this one may have to talk to.
    outbound: BTreeMap<NodeId, (SocketAddr, tokio::sync::mpsc::Sender<Vec<u8>>)>,
    // Proposals made here, by log index, with the term they were given.
    waiting: BTreeMap<u64, (u64, mpsc::Sender<Outcome>)>,
    dir: PathBuf,
    config: Arc<Config>,
    // Peers with a state transfer under way, and when the last one began.
    sending: Arc<Mutex<BTreeMap<NodeId, (bool, Instant)>>>,
    adopted: u64,
    // Documents the last adoption took from this member's own files.
    reused: u64,
    // The log position and term of a seat this leader proposed, and whether
    // a request to propose one is in the inbox.
    seating: Option<Position>,
    asked: bool,
    // The members named by the last applied change, and by the latest
    // change in the log, which already decides who votes.
    durable: Roster,
    effective: Roster,
    runtime: tokio::runtime::Handle,
}

/// The member cannot continue. Its copy may no longer follow the log.
struct Fatal;

impl Runner {
    fn run(mut self, inbox: mpsc::Receiver<Event>) {
        let mut next_tick = Instant::now() + TICK;
        let mut applied = self.node.commit();
        loop {
            let now = Instant::now();
            let mut staged = None;
            let ready = if now >= next_tick {
                next_tick = now + TICK;
                self.node.tick()
            } else {
                match inbox.recv_timeout(next_tick - now) {
                    // An offer of state arrives only with that state.
                    Ok(Event::Message(_, Message::Install { .. })) => continue,
                    Ok(Event::Message(from, message)) => self.node.step(from, message),
                    Ok(Event::Snapshot(offer)) => {
                        let message = Message::Install {
                            term: offer.term,
                            last: offer.last,
                            voters: offer.roster.ids(),
                        };
                        let ready = self.node.step(offer.from, message);
                        if ready.reset == Some(offer.last) {
                            staged = Some(offer);
                        }
                        ready
                    }
                    Ok(Event::Propose {
                        term,
                        payload,
                        reply,
                    }) => {
                        // The caller read its state under another term.
                        if self.node.hard().term != term {
                            let _ = reply.send(Outcome::Lost);
                            continue;
                        }
                        let Ok((position, ready)) = self.node.propose(payload) else {
                            let _ = reply.send(Outcome::Lost);
                            continue;
                        };
                        self.waiting.insert(position.index, (position.term, reply));
                        ready
                    }
                    Ok(Event::Reconfigure { payload, reply }) => {
                        use consensus::Refused;
                        match self.node.reconfigure(payload) {
                            Ok((position, ready)) => {
                                self.waiting.insert(position.index, (position.term, reply));
                                ready
                            }
                            Err(refused) => {
                                let _ = reply.send(match refused {
                                    Refused::NotLeader(_) => Outcome::Lost,
                                    Refused::Busy => Outcome::Refused(unavailable(
                                        "cluster_write_pending",
                                        "an earlier membership change or the leader's first entry is not committed yet".into(),
                                    )),
                                    Refused::Invalid => Outcome::Refused(invalid(
                                        "a membership change adds or removes exactly one member",
                                    )),
                                });
                                continue;
                            }
                        }
                    }
                    Ok(Event::Seat) => {
                        self.asked = false;
                        let Some(seat) = self.unseated() else {
                            continue;
                        };
                        let Ok(payload) = command(SEAT, "", &seat) else {
                            continue;
                        };
                        let Ok((position, ready)) = self.node.propose(payload) else {
                            continue;
                        };
                        self.seating = Some(position);
                        ready
                    }
                    Ok(Event::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                }
            };
            let adopting = match (ready.reset, staged) {
                (None, _) => None,
                (Some(last), Some(offer)) => {
                    // What was proposed here at or below that position may
                    // be part of the adopted state. Its outcome is unknown.
                    self.waiting.retain(|index, _| *index > last.index);
                    let members = offer.roster.clone();
                    let reused = offer.reused;
                    match snapshot::intend(&self.dir, offer) {
                        Ok((staging, names)) => Some((staging, names, last, members, reused)),
                        Err(_) => return self.fail(),
                    }
                }
                (Some(_), None) => return self.fail(),
            };
            let (hard, last) = (self.node.hard(), self.node.last());
            let witness = &mut self.witness;
            let saved = witness
                .as_mut()
                .map_or(Ok(()), |known| known.before(last))
                .and_then(|()| self.store.persist(&self.node, &ready))
                .and_then(|()| {
                    witness
                        .as_mut()
                        .map_or(Ok(()), |known| known.record(hard, last))
                });
            if saved.is_err() {
                eprintln!(
                    "RustSearch cluster member could not persist its log or witness and stopped"
                );
                return self.fail();
            }
            // Release callers whose position was replaced before anything
            // that may need the locks they hold is applied.
            let node = &self.node;
            self.waiting.retain(|index, (term, reply)| {
                let kept = node.term_at(*index) == Some(*term);
                if !kept {
                    let _ = reply.send(Outcome::Lost);
                }
                kept
            });
            if let Some((staging, names, last, members, reused)) = adopting {
                let Some(catalog) = self.catalog.upgrade() else {
                    return;
                };
                if let Err(step) = adopt(&catalog, &self.handle, &staging, &names, last.index) {
                    eprintln!(
                        "RustSearch cluster member could not adopt a peer's state ({step}) and stopped, restart it"
                    );
                    return self.fail();
                }
                applied = last.index;
                self.adopted += 1;
                self.reused = reused;
                self.durable = members;
            }
            // A change of members decides at once whom this one talks to.
            self.reconcile();
            let mut wanted = Vec::new();
            for (to, message) in &ready.messages {
                if matches!(message, Message::Install { .. }) {
                    wanted.push(*to);
                } else if let Some((_, queue)) = self.outbound.get(to) {
                    let _ = queue.try_send(encode(message));
                }
            }
            for (index, entry) in ready.committed {
                let Some(catalog) = self.catalog.upgrade() else {
                    return;
                };
                // Who votes and who holds which seat is durable before the
                // position that says so.
                if let Some(members) = self.durable.follow(&entry.payload) {
                    if write_roster(&self.dir, &members).is_err() {
                        return self.fail();
                    }
                    self.durable = members;
                    self.reconcile();
                }
                let Ok(outcome) = apply(&catalog, &self.handle, &entry.payload) else {
                    eprintln!(
                        "RustSearch cluster member could not apply a committed entry and stopped"
                    );
                    return self.fail();
                };
                let structural = header(&entry.payload).is_some_and(|(kind, ..)| kind != BATCH);
                if write_cursor(&self.dir, index, structural).is_err() {
                    return self.fail();
                }
                applied = index;
                // The caller's next request must already see this resolved.
                self.publish(applied);
                if let Some((_, reply)) = self.waiting.remove(&index) {
                    let _ = reply.send(outcome);
                }
            }
            for peer in wanted {
                self.offer(peer, applied);
            }
            // Keep a window of applied entries for members that fall behind.
            let retain = self.config.retain;
            if applied - self.node.base().index >= 2 * retain {
                // The position must be durable before the entries go.
                let dropped = write_cursor(&self.dir, applied, true).is_ok()
                    && self.node.compact(applied - retain)
                    && self.store.compact(&self.node).is_ok();
                if !dropped {
                    eprintln!("RustSearch cluster member could not shorten its log and stopped");
                    return self.fail();
                }
            }
            self.publish(applied);
            // One seat at a time, and only while this member leads.
            if self.seating.is_some_and(|at| {
                applied >= at.index || self.node.term_at(at.index) != Some(at.term)
            }) {
                self.seating = None;
            }
            if self.seating.is_none() && !self.asked && self.unseated().is_some() {
                self.asked = self.handle.events.try_send(Event::Seat).is_ok();
            }
        }
    }

    /// A member without a seat whose identity this leader knows.
    fn unseated(&self) -> Option<Seat> {
        if !self.node.is_leader() {
            return None;
        }
        let shared = self.handle.shared.lock().ok()?;
        self.durable.members.iter().find_map(|member| {
            let identity = if member.id == self.config.id {
                Some(&self.config.identity)
            } else {
                shared.seen.get(&member.id)
            }?;
            (!self.durable.seats.contains_key(&member.id)).then(|| Seat {
                id: member.id,
                identity: identity.clone(),
            })
        })
    }

    /// Send this member's applied state to a peer that needs dropped entries.
    fn offer(&self, peer: NodeId, applied: u64) {
        let (Some(catalog), Some(term)) = (self.catalog.upgrade(), self.node.term_at(applied))
        else {
            return;
        };
        let Some(member) = self.effective.find(peer) else {
            return;
        };
        // Only the directory the group recorded for this member gets its
        // state. Any other process under that number forgot what it stored.
        let seated = self.handle.shared.lock().is_ok_and(|shared| {
            shared.seen.contains_key(&peer)
                && shared.seen.get(&peer) == self.durable.seats.get(&peer)
        });
        if !seated {
            return;
        }
        let Ok(members) = serde_json::to_vec(&self.durable) else {
            return;
        };
        let Ok(mut sending) = self.sending.lock() else {
            return;
        };
        let now = Instant::now();
        if sending.get(&peer).is_some_and(|(busy, began)| {
            *busy || now.duration_since(*began) < Duration::from_secs(1)
        }) {
            return;
        }
        // Frozen here, between two applied entries, so every view matches
        // exactly this position.
        let mut views = Vec::new();
        {
            let Ok(indices) = catalog.indices.read() else {
                return;
            };
            for (name, entry) in indices.iter() {
                let Ok(view) = entry.read().and_then(|g| Ok(g.index.freeze()?)) else {
                    return;
                };
                views.push((name.clone(), view, entry.block.active()));
            }
        }
        let last = Position {
            term,
            index: applied,
        };
        let (config, registry, leader_term) = (
            self.config.clone(),
            self.sending.clone(),
            self.node.hard().term,
        );
        sending.insert(peer, (true, now));
        let spawned = std::thread::Builder::new()
            .name("state-transfer".into())
            .spawn(move || {
                let _ = snapshot::send(&config, member, leader_term, last, &members, views);
                if let Ok(mut sending) = registry.lock()
                    && let Some(slot) = sending.get_mut(&peer)
                {
                    slot.0 = false;
                }
            });
        if spawned.is_err() {
            sending.remove(&peer);
        }
    }

    /// Follow the latest change of members in the log, and keep one
    /// connection to every member this one may have to answer.
    fn reconcile(&mut self) {
        let effective = self
            .node
            .membership_index()
            .and_then(|index| self.node.entries_after(index - 1).first())
            .and_then(|entry| roster(&entry.payload))
            .map(|mut named| {
                // Seats take effect when applied. Keep those of who stays.
                named.seats = self.durable.seats.clone();
                named
                    .seats
                    .retain(|id, _| named.members.iter().any(|m| m.id == *id));
                named
            })
            .unwrap_or_else(|| self.durable.clone());
        // The log says who is a member. Where this one reaches a member it
        // lists itself is up to its own file. An id is never used twice, so
        // such an entry cannot point at somebody else's successor.
        let mut effective = effective;
        for member in &mut effective.members {
            if let Some(local) = self.config.members.iter().find(|m| m.id == member.id) {
                *member = *local;
            }
        }
        // A member that knows no voters yet answers whoever its file lists.
        let targets = if effective.members.is_empty() {
            self.config.members.clone()
        } else {
            effective.members.clone()
        };
        self.effective = effective;
        self.outbound.retain(|id, (address, _)| {
            targets
                .iter()
                .any(|member| member.id == *id && member.peer == *address)
        });
        for member in targets {
            if member.id == self.config.id || self.outbound.contains_key(&member.id) {
                continue;
            }
            let (sender, queue) = tokio::sync::mpsc::channel(256);
            self.outbound.insert(member.id, (member.peer, sender));
            let task = self.runtime.spawn(dial(self.config.clone(), member, queue));
            if let Ok(mut tasks) = self.handle.tasks.lock() {
                tasks.retain(|task| !task.is_finished());
                tasks.push(task);
            }
        }
    }

    fn fail(&mut self) {
        if let Ok(mut shared) = self.handle.shared.lock() {
            shared.failed = true;
            shared.leading = false;
        }
        self.waiting.clear();
    }

    fn publish(&self, applied: u64) {
        let mut pending = HashMap::new();
        for entry in self.node.entries_after(applied) {
            if let Some((kind, name, _)) = header(&entry.payload) {
                // A seat changes no index and holds up no write.
                if kind == SEAT {
                    continue;
                }
                let key = if kind == BATCH { name } else { "" };
                *pending.entry(key.to_owned()).or_insert(0) += 1;
                if kind != BATCH {
                    *pending.entry(name.to_owned()).or_insert(0) += 1;
                }
            }
        }
        if let Ok(mut shared) = self.handle.shared.lock() {
            shared.term = self.node.hard().term;
            shared.leading = self.node.is_leader();
            shared.leader = self.node.leader();
            shared.commit = self.node.commit();
            shared.applied = applied;
            shared.last = self.node.last_index();
            shared.base = self.node.base().index;
            shared.adopted = self.adopted;
            shared.reused = self.reused;
            let rolled_back = self.node.rolled_back();
            for id in &rolled_back {
                if !shared.rolled_back.contains(id) {
                    eprintln!(
                        "RustSearch cluster member {id} lost entries it confirmed, as after restoring its directory from a copy. Remove it and add a member with a new id"
                    );
                }
            }
            shared.rolled_back = rolled_back;
            shared.pending = pending;
            if shared.roster != self.effective {
                shared.roster = self.effective.clone();
            }
        }
    }
}

/// Replace every index by the staged copies of a peer's applied state.
/// The error names the step that failed.
fn adopt(
    catalog: &Arc<Catalog>,
    handle: &Arc<Handle>,
    staging: &Path,
    names: &[String],
    last: u64,
) -> std::result::Result<(), String> {
    let _creator = catalog.creating.lock().map_err(|_| "catalog lock")?;
    let mut indices = catalog.indices.write().map_err(|_| "catalog lock")?;
    for name in indices.keys() {
        catalog.pits.invalidate(name);
    }
    // Close every index before its directory is replaced.
    indices.clear();
    snapshot::complete(&catalog.dir, staging, names, last)
        .map_err(|error| format!("replacing directories: {}", error.kind()))?;
    for name in names {
        let mut entry = Entry::open(&catalog.dir.join(format!("index-{name}")))
            .map_err(|error| format!("opening an adopted index: {}", error.1))?;
        entry.cluster = Some(Binding::new(handle, name));
        indices.insert(name.clone(), entry);
    }
    catalog
        .namespace
        .confirm(&catalog.dir)
        .map_err(|_| "confirming the catalog")?;
    Ok(())
}

fn apply(
    catalog: &Arc<Catalog>,
    handle: &Arc<Handle>,
    payload: &[u8],
) -> std::result::Result<Outcome, Fatal> {
    if payload.is_empty() {
        return Ok(Outcome::Done);
    }
    let (kind, name, body) = header(payload).ok_or(Fatal)?;
    if kind == MEMBERS || kind == SEAT {
        // The member thread recorded who votes as of this position.
        return if name.is_empty() {
            Ok(Outcome::Done)
        } else {
            Err(Fatal)
        };
    }
    if !crate::valid_name(name) {
        return Err(Fatal);
    }
    let refused = |error: ApiError| Ok(Outcome::Refused(error));
    let changed = || crate::conflict();
    match kind {
        BATCH => {
            let batch: Batch = serde_json::from_slice(body).map_err(|_| Fatal)?;
            let indices = catalog.indices.read().map_err(|_| Fatal)?;
            let Some(entry) = indices.get(name) else {
                return refused(changed());
            };
            let clock = entry.read().map_err(|_| Fatal)?.index.clock();
            if clock.primary_term != batch.term || clock.seq_no > batch.before {
                // Another incarnation of the name, or a batch already applied
                // before this member restarted.
                return refused(changed());
            }
            if clock.seq_no < batch.before {
                eprintln!("RustSearch cluster batch does not follow the local index position");
                return Err(Fatal);
            }
            let mut attempts = 0;
            loop {
                match entry.apply_unlogged(batch.changes.clone(), batch.partial) {
                    Ok(result) => return Ok(Outcome::Batch(result)),
                    // Deletion history expires by local time. Wait it out so
                    // every member reaches the same result.
                    Err(error) if error.0 == StatusCode::TOO_MANY_REQUESTS && attempts < 90 => {
                        attempts += 1;
                        std::thread::sleep(Duration::from_secs(1));
                    }
                    Err(error) if error.0 == StatusCode::BAD_REQUEST => return refused(error),
                    Err(error) => {
                        // The status and type name no document or query.
                        eprintln!(
                            "RustSearch cluster batch failed with {} {}",
                            error.0.as_u16(),
                            error.1
                        );
                        return Err(Fatal);
                    }
                }
            }
        }
        CREATE => {
            let create: Create = serde_json::from_slice(body).map_err(|_| Fatal)?;
            let _creator = catalog.creating.lock().map_err(|_| Fatal)?;
            let mut indices = catalog.indices.write().map_err(|_| Fatal)?;
            if indices.contains_key(name) {
                return refused(ApiError(
                    StatusCode::BAD_REQUEST,
                    "resource_already_exists_exception",
                    "index already exists".into(),
                ));
            }
            if indices.len() >= 32 {
                return refused(invalid("this server supports up to 32 open indexes"));
            }
            let dest = catalog.dir.join(format!("index-{name}"));
            let build = || -> Result<Entry> {
                let staging = tempfile::Builder::new()
                    .prefix(".creating-")
                    .tempdir_in(&catalog.dir)?;
                drop(Index::create_with_term(
                    staging.path(),
                    create.schema.clone(),
                    create.term,
                )?);
                crate::sync_directory(staging.path())?;
                fs::rename(staging.path(), &dest)?;
                let mut entry = Entry::open(&dest)?;
                entry.cluster = Some(Binding::new(handle, name));
                Ok(entry)
            };
            match build() {
                Ok(entry) => {
                    indices.insert(name.to_owned(), entry);
                    catalog.namespace.confirm(&catalog.dir).map_err(|_| Fatal)?;
                    Ok(Outcome::Done)
                }
                Err(error) if error.0 == StatusCode::BAD_REQUEST => refused(error),
                Err(_) => Err(Fatal),
            }
        }
        DELETE => {
            let delete: Delete = serde_json::from_slice(body).map_err(|_| Fatal)?;
            let _creator = catalog.creating.lock().map_err(|_| Fatal)?;
            let mut indices = catalog.indices.write().map_err(|_| Fatal)?;
            let current = match indices.get(name) {
                Some(entry) => entry.read().map_err(|_| Fatal)?.index.clock().primary_term,
                None => return refused(changed()),
            };
            if current != delete.term {
                return refused(changed());
            }
            let trash = tempfile::Builder::new()
                .prefix(".deleted-")
                .tempdir_in(&catalog.dir)
                .map_err(|_| Fatal)?;
            fs::rename(catalog.dir.join(format!("index-{name}")), trash.path())
                .map_err(|_| Fatal)?;
            catalog.pits.invalidate(name);
            indices.remove(name);
            catalog.namespace.confirm(&catalog.dir).map_err(|_| Fatal)?;
            drop(indices);
            if trash.close().is_err() {
                eprintln!("unable to reclaim a deleted index directory");
            }
            Ok(Outcome::Done)
        }
        BLOCK => {
            let block: Block = serde_json::from_slice(body).map_err(|_| Fatal)?;
            let indices = catalog.indices.read().map_err(|_| Fatal)?;
            let Some(entry) = indices.get(name) else {
                return refused(changed());
            };
            let clock = entry.read().map_err(|_| Fatal)?.index.clock();
            if clock.primary_term != block.term {
                return refused(changed());
            }
            // Setting the same state again after a restart changes nothing.
            let root = catalog.dir.join(format!("index-{name}"));
            entry.block.set(&root, block.blocked).map_err(|_| Fatal)?;
            Ok(Outcome::Done)
        }
        _ => Err(Fatal),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consensus::Entry;

    #[test]
    fn seats_are_given_once_and_follow_the_members() {
        let member = |id: NodeId| Member {
            id,
            peer: format!("127.0.0.1:{}", 100 + u16::from(id))
                .parse()
                .unwrap(),
            http: format!("127.0.0.1:{}", 200 + u16::from(id))
                .parse()
                .unwrap(),
        };
        let (first, second) = ("0".repeat(32), "f".repeat(32));
        let seat = |id, identity: &str| {
            command(
                SEAT,
                "",
                &Seat {
                    id,
                    identity: identity.to_owned(),
                },
            )
            .unwrap_or_default()
        };
        let founders = Roster {
            members: vec![member(1), member(2), member(3)],
            highest: 3,
            seats: BTreeMap::new(),
        };
        assert!(founders.valid());
        // The first identity the log names for a member stays.
        let seated = founders.follow(&seat(2, &first)).unwrap();
        assert_eq!(seated.seats, BTreeMap::from([(2, first.clone())]));
        assert_eq!(seated.follow(&seat(2, &second)).unwrap(), seated);
        // Nobody else and nothing malformed gets a seat.
        for payload in [seat(4, &first), seat(1, "short"), seat(1, &"G".repeat(32))] {
            assert_eq!(seated.follow(&payload).unwrap(), seated);
        }
        let all = seated
            .follow(&seat(1, &second))
            .and_then(|roster| roster.follow(&seat(3, &second)))
            .unwrap();
        assert_eq!(all.seats.len(), 3);
        // A change of members keeps the seats of those who stay, whatever
        // the request carried, and forgets the one who leaves.
        let mut wanted = Roster {
            members: vec![member(1), member(2)],
            highest: 3,
            seats: BTreeMap::from([(1, first.clone())]),
        };
        let change = command(MEMBERS, "", &wanted).unwrap_or_default();
        let after = all.follow(&change).unwrap();
        assert_eq!(after.ids(), [1, 2]);
        assert_eq!(
            after.seats,
            BTreeMap::from([(1, second.clone()), (2, first.clone())])
        );
        assert_eq!(membership(&change), Some(vec![1, 2]));
        // The newcomer has no seat until the log gives it one.
        wanted.members.push(member(4));
        wanted.highest = 4;
        wanted.seats.clear();
        let grown = after
            .follow(&command(MEMBERS, "", &wanted).unwrap_or_default())
            .unwrap();
        assert_eq!(grown.seats, after.seats);
        assert!(grown.valid());
        // A seat names no voters, and a write names neither.
        assert_eq!(membership(&seat(2, &first)), None);
        assert!(
            all.follow(&command(BATCH, "items", &1).unwrap_or_default())
                .is_none()
        );
        // A stored list with a seat for a stranger is refused.
        let mut stray = after.clone();
        stray.seats.insert(3, first);
        assert!(!stray.valid());
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_roster(dir.path()).unwrap(), None);
        write_roster(dir.path(), &grown).unwrap();
        assert_eq!(read_roster(dir.path()).unwrap(), Some(grown));
        let path = dir.path().join(ROSTER);
        let mut bytes = fs::read(&path).unwrap();
        bytes[12] ^= 1;
        fs::write(&path, bytes).unwrap();
        assert!(read_roster(dir.path()).is_err());
    }

    #[test]
    fn peer_messages_round_trip_and_reject_trailing_or_short_input() {
        let entry = |term, text: &str| Entry {
            term,
            payload: text.as_bytes().to_vec(),
        };
        let last = Position { term: 3, index: 9 };
        let messages = [
            Message::RequestVote { term: 4, last },
            Message::Install {
                term: 6,
                last,
                voters: vec![1, 2, 3],
            },
            Message::Vote {
                term: 4,
                granted: true,
            },
            Message::Append {
                term: 5,
                previous: last,
                entries: vec![entry(4, "one"), entry(5, ""), entry(5, "three")],
                commit: 8,
            },
            Message::Appended {
                term: 5,
                matched: Some(12),
                hint: 0,
            },
            Message::Appended {
                term: 5,
                matched: None,
                hint: 7,
            },
        ];
        for message in messages {
            let bytes = encode(&message);
            assert_eq!(decode(&bytes), Some(message));
            for cut in 0..bytes.len() {
                assert_eq!(decode(&bytes[..cut]), None);
            }
            let mut longer = bytes.clone();
            longer.push(0);
            assert_eq!(decode(&longer), None);
        }
        assert_eq!(decode(&[9, 0, 0, 0, 0, 0, 0, 0, 1]), None);
        assert_eq!(decode(&[2, 0, 0, 0, 0, 0, 0, 0, 1, 2]), None);
    }

    #[test]
    fn commands_carry_their_index_and_respect_the_limit() {
        let payload = command(DELETE, "items", &Delete { term: 7 }).unwrap();
        let (kind, name, body) = header(&payload).unwrap();
        assert_eq!((kind, name), (DELETE, "items"));
        assert_eq!(serde_json::from_slice::<Delete>(body).unwrap().term, 7);
        assert!(header(&[BATCH]).is_none());
        assert!(header(&[BATCH, 4, b'a']).is_none());
        let large = vec![(
            "a".to_owned(),
            Some(serde_json::json!("x".repeat(MAX_COMMAND))),
            1,
        )];
        let body = BatchRef {
            term: 1,
            before: 0,
            partial: false,
            changes: &large,
        };
        assert_eq!(
            command(BATCH, "items", &body).unwrap_err().0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }
}
