//! Optional durable audit trail of the CLI. One private append-only file of
//! chained records. A request runs only after its record is on disk, and its
//! response leaves only after the outcome is. No path beyond the index name
//! and route keyword, no query, body, document ID or credential is written.
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::SystemTime,
};
use tokio::sync::{mpsc, oneshot};

const INVALID: &str = "audit file is damaged, keep it and start with a new file";
const PRIVATE: &str = "audit file must be a regular file with mode 0600 in an existing directory";

const SIGNED: &str = "audit file is signed, continue it with its --audit-key";
const UNSIGNED: &str = "audit file is not signed, start a new file with --audit-key";
const CLOSED: &str = "audit file was closed by a rotation, start with the file that follows it";
const SIGNATURE: usize = 64;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Exactly N bytes of lowercase hex.
fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != 2 * N
        || !text
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return None;
    }
    let mut out = [0; N];
    for (at, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * at..2 * at + 2], 16).ok()?;
    }
    Some(out)
}

/// The private half stays on the server. Its public half verifies a trail
/// elsewhere without being able to write one.
pub struct Signer(Ed25519KeyPair);

impl Signer {
    /// Create a private key file that did not exist and return the public key.
    #[cfg(unix)]
    pub fn create(path: &Path) -> Result<String, &'static str> {
        use std::os::unix::fs::OpenOptionsExt;
        const ERROR: &str = "audit key must be a new file in an existing directory";
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(|_| "no random numbers available")?;
        let signer = Self::from_seed(&seed).ok_or(ERROR)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|_| ERROR)?;
        file.write_all(format!("{}\n", hex(&seed)).as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|_| ERROR)?;
        Ok(signer.public())
    }

    #[cfg(not(unix))]
    pub fn create(_: &Path) -> Result<String, &'static str> {
        Err("--create-audit-key requires Unix")
    }

    /// The text of a private key file.
    pub fn parse(text: &str) -> Result<Self, &'static str> {
        unhex(text.trim_ascii_end())
            .and_then(|seed: [u8; 32]| Self::from_seed(&seed))
            .ok_or("invalid audit key, create one with --create-audit-key")
    }

    fn from_seed(seed: &[u8; 32]) -> Option<Self> {
        Ed25519KeyPair::from_seed_unchecked(seed).ok().map(Self)
    }

    pub fn public(&self) -> String {
        hex(self.0.public_key().as_ref())
    }
}

/// What the next record builds on.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Link {
    crc: u32,
    signature: [u8; SIGNATURE],
}

const FIRST: Link = Link {
    crc: 0,
    signature: [0; SIGNATURE],
};

/// Each signature covers the previous one, so signed records of another
/// trail or another moment do not fit either.
fn message(previous: &Link, crc: u32, body: &[u8]) -> Vec<u8> {
    [
        b"rustsearch-audit-v1\0",
        previous.signature.as_slice(),
        &crc.to_be_bytes(),
        body,
    ]
    .concat()
}

/// What an offline verification demands beyond an intact chain.
#[derive(Clone, Default)]
pub struct Demand {
    key: Option<[u8; 32]>,
    checkpoint: Option<(u64, [u8; SIGNATURE])>,
}

impl Demand {
    /// A public key in hex and a `SEQ:SIGNATURE` noted from an earlier report.
    pub fn parse(key: Option<&str>, checkpoint: Option<&str>) -> Result<Self, &'static str> {
        let key = key
            .map(|key| unhex(key).ok_or("expected a public key of 64 lowercase hex characters"))
            .transpose()?;
        let checkpoint = checkpoint
            .map(|text| {
                text.split_once(':')
                    .and_then(|(seq, signature)| {
                        Some((seq.parse().ok().filter(|n| *n > 0)?, unhex(signature)?))
                    })
                    .ok_or("expected SEQ:SIGNATURE from an earlier verification")
            })
            .transpose()?;
        if key.is_none() && checkpoint.is_some() {
            return Err("--audit-checkpoint requires --audit-public-key");
        }
        Ok(Self { key, checkpoint })
    }
}

/// A fixed word for the method, never the caller's own spelling.
pub fn method(method: &axum::http::Method) -> &'static str {
    use axum::http::Method;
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

/// What one record says about a request. Only fixed or validated text.
#[derive(Clone, Default)]
pub struct Record {
    pub event: &'static str,
    pub caller: Option<Arc<str>>,
    pub role: Option<&'static str>,
    pub method: &'static str,
    pub index: Option<String>,
    pub action: Option<String>,
    pub status: Option<u16>,
    pub request: Option<u64>,
}

impl Record {
    fn line(&self, seq: u64, previous: Link, signer: Option<&Signer>) -> (Vec<u8>, Link) {
        let unix_ms = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mut fields = serde_json::json!({
            "seq": seq, "unix_ms": unix_ms, "event": self.event, "caller": self.caller.as_deref(),
            "role": self.role, "method": self.method, "index": self.index, "action": self.action,
        });
        if let Some(status) = self.status {
            fields["status"] = status.into();
        }
        if let Some(request) = self.request {
            fields["request"] = request.into();
        }
        chained(&fields, previous, signer)
    }
}

fn chained(fields: &serde_json::Value, previous: Link, signer: Option<&Signer>) -> (Vec<u8>, Link) {
    let body = fields.to_string();
    let crc = checksum(previous.crc, body.as_bytes());
    let mut next = Link { crc, ..FIRST };
    let Some(Signer(pair)) = signer else {
        return (format!("{crc:08x} {body}\n").into_bytes(), next);
    };
    let signature = pair.sign(&message(&previous, crc, body.as_bytes()));
    next.signature.copy_from_slice(signature.as_ref());
    let line = format!("{crc:08x} {body} {}\n", hex(&next.signature));
    (line.into_bytes(), next)
}

/// Each checksum covers the previous one, so records cannot be reordered,
/// removed from the middle or edited without a mismatch. Without a signer
/// someone who can write the file can recompute the chain.
fn checksum(previous: u32, body: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&previous.to_be_bytes());
    hasher.update(body);
    hasher.finalize()
}

#[derive(Debug, PartialEq)]
pub struct Report {
    pub records: u64,
    pub last_seq: u64,
    /// Lines cut off by a crash and acknowledged by the following start.
    pub torn: u64,
    /// Bytes of a cut-off final line that no start has acknowledged yet.
    pub tail: u64,
    /// Whether the records carry signatures. None: there are no records.
    signed: Option<bool>,
    link: Link,
    /// The end of the file before this one, as its first record tells it.
    pub follows: Option<String>,
    /// Whether the last record says that another file follows.
    pub closed: bool,
}

/// How the end of a file is named: by its signature or else its checksum.
fn end(seq: u64, link: &Link) -> String {
    if link.signature == FIRST.signature {
        format!("{seq}:{:08x}", link.crc)
    } else {
        format!("{seq}:{}", hex(&link.signature))
    }
}

impl Report {
    /// Equal to `follows` of the next file after a rotation.
    pub fn end(&self) -> Option<String> {
        (self.records > 0).then(|| end(self.last_seq, &self.link))
    }

    /// `SEQ:SIGNATURE` of the last record, to keep outside this machine.
    pub fn checkpoint(&self) -> Option<String> {
        (self.signed == Some(true))
            .then(|| format!("{}:{}", self.last_seq, hex(&self.link.signature)))
    }
}

/// Read the whole chain. Nothing is repaired. Without a key signatures are
/// not checked.
pub fn verify(path: &Path, demand: &Demand) -> Result<Report, &'static str> {
    let key = demand.key.map(|key| UnparsedPublicKey::new(&ED25519, key));
    let mut found = false;
    let mut input = BufReader::new(File::open(path).map_err(|_| PRIVATE)?);
    let mut report = Report {
        records: 0,
        last_seq: 0,
        torn: 0,
        tail: 0,
        signed: None,
        link: FIRST,
        follows: None,
        closed: false,
    };
    let mut line = Vec::new();
    // A line that does not fit, waiting for the start record that names it.
    let mut pending: Option<(u64, bool)> = None;
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line).map_err(|_| INVALID)? == 0 {
            break;
        }
        let complete = line.last() == Some(&b'\n');
        let text = &line[..line.len() - usize::from(complete)];
        // After a rotation the numbers go on, so that a response still names
        // its request in the file before.
        if report.records == 0
            && pending.is_none()
            && let Some(before) = follows(text)
        {
            report.last_seq = before;
        }
        match (parse(text, report.last_seq + 1, report.link.crc), pending) {
            (Some((body, crc, fields, signature)), waiting) => {
                let named = waiting.map_or(0, |(bytes, _)| bytes);
                if !complete
                    // Nothing comes after the last record of a closed file,
                    // and only the first one names the file before it.
                    || report.closed
                    || (report.records > 0 && !fields["follows"].is_null())
                    || (fields["event"] == "start") != fields["torn"].is_u64()
                    || (fields["event"] == "start" && fields["torn"] != named)
                    || (fields["event"] != "start" && waiting.is_some())
                {
                    return Err(INVALID);
                }
                report.closed = fields["event"] == "close";
                if report.records == 0 {
                    report.follows = fields["follows"].as_str().map(str::to_owned);
                }
                report.torn += u64::from(waiting.is_some());
                pending = None;
                // One trail is signed from its first record to its last.
                if *report.signed.get_or_insert(signature.is_some()) != signature.is_some() {
                    return Err(INVALID);
                }
                if let Some(key) = &key {
                    let signature = signature.ok_or(UNSIGNED)?;
                    key.verify(&message(&report.link, crc, body), &signature)
                        .map_err(|_| "audit file does not fit this key, or it was changed")?;
                }
                report.link = Link {
                    crc,
                    signature: signature.unwrap_or(FIRST.signature),
                };
                report.last_seq += 1;
                found |= demand
                    .checkpoint
                    .is_some_and(|at| at == (report.last_seq, report.link.signature));
                report.records += 1;
            }
            (None, None) if !text.is_empty() => pending = Some((text.len() as u64, complete)),
            (None, _) => return Err(INVALID),
        }
    }
    // Only the very end of the file may be cut off, and only inside a line.
    match pending {
        Some((_, true)) => return Err(INVALID),
        Some((bytes, false)) => report.tail = bytes,
        None => {}
    }
    if demand.checkpoint.is_some() && !found {
        return Err("audit file does not contain the checkpoint, records were removed or replaced");
    }
    Ok(report)
}

/// The last number of the file that a first record names.
fn follows(line: &[u8]) -> Option<u64> {
    let body = line.get(9..=line.iter().rposition(|c| *c == b'}')?)?;
    let fields: serde_json::Value = serde_json::from_slice(body).ok()?;
    let (seq, _) = fields["follows"].as_str()?.split_once(':')?;
    seq.parse().ok().filter(|seq| *seq < u64::MAX)
}

type Parsed<'a> = (&'a [u8], u32, serde_json::Value, Option<[u8; SIGNATURE]>);

fn parse(line: &[u8], seq: u64, previous: u32) -> Option<Parsed<'_>> {
    let (crc, body) = (line.get(..8)?, line.get(9..)?);
    // The JSON object ends with a brace. Only a signature can follow it.
    let (body, signature) = match body.iter().rposition(|c| *c == b'}')? + 1 {
        end if end == body.len() => (body, None),
        end => {
            let text = std::str::from_utf8(body.get(end..)?).ok()?;
            (&body[..end], Some(unhex(text.strip_prefix(' ')?)?))
        }
    };
    if line[8] != b' '
        || !crc
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
    {
        return None;
    }
    let crc = u32::from_str_radix(std::str::from_utf8(crc).ok()?, 16).ok()?;
    let fields: serde_json::Value = serde_json::from_slice(body).ok()?;
    (crc == checksum(previous, body) && fields["seq"] == seq && fields.is_object())
        .then_some((body, crc, fields, signature))
}

trait Sink: Send + Sized + 'static {
    fn append(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// A new empty sink when the operator moved this one away.
    fn successor(&self) -> Result<Option<Self>, &'static str> {
        Ok(None)
    }
}

/// The open file and the name it was opened by.
struct Disk {
    file: File,
    #[cfg_attr(not(unix), allow(dead_code))]
    path: PathBuf,
}

impl Sink for Disk {
    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)?;
        self.file.sync_data()
    }

    #[cfg(unix)]
    fn successor(&self) -> Result<Option<Self>, &'static str> {
        use std::os::unix::fs::MetadataExt;
        match std::fs::symlink_metadata(&self.path) {
            Ok(found) => {
                let open = self.file.metadata().map_err(|_| PRIVATE)?;
                if (found.dev(), found.ino()) == (open.dev(), open.ino()) {
                    return Ok(None);
                }
                Err("another file stands in the place of the audit file, move it away")
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let file = create(&self.path)?;
                let path = self.path.clone();
                Ok(Some(Self { file, path }))
            }
            Err(_) => Err(PRIVATE),
        }
    }
}

/// A new private file whose name is on disk too.
#[cfg(unix)]
fn create(path: &Path) -> Result<File, &'static str> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .append(true)
        .mode(0o600)
        .create_new(true)
        .open(path)
        .map_err(|_| PRIVATE)?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    File::open(parent.unwrap_or(Path::new(".")))
        .and_then(|directory| directory.sync_all())
        .map_err(|_| PRIVATE)?;
    Ok(file)
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

enum Job {
    Record(Record, oneshot::Sender<Option<u64>>),
    Rotate(oneshot::Sender<Result<bool, &'static str>>),
}

#[derive(Clone)]
pub struct Trail {
    jobs: mpsc::Sender<Job>,
    failed: Arc<AtomicBool>,
}

impl Trail {
    /// Verify or create the file, note the start and begin writing.
    #[cfg(unix)]
    pub fn open(path: &Path, signer: Option<Signer>) -> Result<Self, &'static str> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let demand = Demand {
            key: signer.as_ref().and_then(|signer| unhex(&signer.public())),
            checkpoint: None,
        };
        let mut options = std::fs::OpenOptions::new();
        options.append(true).mode(0o600);
        let (file, report) = match std::fs::symlink_metadata(path) {
            Ok(found) => {
                if !found.is_file() || found.mode() & 0o7777 != 0o600 {
                    return Err(PRIVATE);
                }
                let report = verify(path, &demand)?;
                if signer.is_none() && report.signed == Some(true) {
                    return Err(SIGNED);
                }
                if report.closed {
                    return Err(CLOSED);
                }
                (options.open(path).map_err(|_| PRIVATE)?, report)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                (create(path)?, verify(path, &demand)?)
            }
            Err(_) => return Err(PRIVATE),
        };
        let opened = file.metadata().map_err(|_| PRIVATE)?;
        if !opened.is_file() || opened.mode() & 0o7777 != 0o600 {
            return Err(PRIVATE);
        }
        // A cut-off line stays in the file. The start record names its length.
        let seq = report.last_seq + 1;
        let (line, link) = chained(
            &serde_json::json!({"seq": seq, "event": "start", "version": 1, "torn": report.tail,
                "unix_ms": unix_ms()}),
            report.link,
            signer.as_ref(),
        );
        let mut bytes = if report.tail > 0 {
            vec![b'\n']
        } else {
            Vec::new()
        };
        bytes.extend(line);
        let mut disk = Disk {
            file,
            path: std::path::absolute(path).map_err(|_| PRIVATE)?,
        };
        disk.append(&bytes)
            .map_err(|_| "audit file could not be written")?;
        Self::spawn(disk, seq, link, signer).map_err(|_| "audit writer could not start")
    }

    #[cfg(not(unix))]
    pub fn open(_: &Path, _: Option<Signer>) -> Result<Self, &'static str> {
        Err("--audit-file requires Unix")
    }

    fn spawn(sink: impl Sink, seq: u64, link: Link, signer: Option<Signer>) -> io::Result<Self> {
        let (jobs, queue) = mpsc::channel(1024);
        let failed = Arc::new(AtomicBool::new(false));
        let flag = failed.clone();
        std::thread::Builder::new()
            .name("audit-trail".into())
            .spawn(move || write(queue, sink, seq, link, signer, flag))?;
        Ok(Self { jobs, failed })
    }

    /// The record's number once it is on disk. None: it is not, and no
    /// later record will be either until the operator restarts the server.
    pub async fn record(&self, record: Record) -> Option<u64> {
        if self.failed.load(SeqCst) {
            return None;
        }
        let (done, written) = oneshot::channel();
        self.jobs.send(Job::Record(record, done)).await.ok()?;
        written.await.ok().flatten()
    }

    /// Close the file when it was moved away and continue in a new one under
    /// the old name. Tells whether that happened.
    #[allow(dead_code)] // The CLI rotates, tests of one file do not.
    pub async fn rotate(&self) -> Result<bool, &'static str> {
        const LOST: &str = "the audit trail could not be written";
        if self.failed.load(SeqCst) {
            return Err(LOST);
        }
        let (done, rotated) = oneshot::channel();
        let sent = self.jobs.send(Job::Rotate(done)).await;
        sent.map_err(|_| LOST)?;
        rotated.await.map_err(|_| LOST)?
    }
}

/// One write and one sync cover every record that waited meanwhile.
fn write(
    mut queue: mpsc::Receiver<Job>,
    mut sink: impl Sink,
    mut seq: u64,
    mut link: Link,
    signer: Option<Signer>,
    failed: Arc<AtomicBool>,
) {
    while let Some(first) = queue.blocking_recv() {
        let (mut jobs, mut rotate) = (Vec::new(), None);
        let mut next = Some(first);
        while let Some(job) = next.take() {
            match job {
                Job::Record(record, done) => jobs.push((record, done)),
                // What came before it belongs to the old file.
                Job::Rotate(done) => {
                    rotate = Some(done);
                    break;
                }
            }
            if jobs.len() < 256 {
                next = queue.try_recv().ok();
            }
        }
        let first = seq + 1;
        if !failed.load(SeqCst) {
            let mut bytes = Vec::new();
            for (record, _) in &jobs {
                seq += 1;
                let (line, next) = record.line(seq, link, signer.as_ref());
                link = next;
                bytes.extend(line);
            }
            if !jobs.is_empty() && sink.append(&bytes).is_err() {
                // A partial write may be on disk. Never write behind it.
                failed.store(true, SeqCst);
            }
        }
        let lost = failed.load(SeqCst);
        for (at, (_, done)) in jobs.into_iter().enumerate() {
            let _ = done.send((!lost).then_some(first + at as u64));
        }
        let Some(done) = rotate else {
            continue;
        };
        let _ = done.send(match sink.successor() {
            _ if lost => Err("the audit trail could not be written"),
            Err(reason) => Err(reason),
            Ok(None) => Ok(false),
            Ok(Some(mut next)) => {
                let close = serde_json::json!({"seq": seq + 1, "event": "close", "unix_ms": unix_ms()});
                let (line, last) = chained(&close, link, signer.as_ref());
                let start = serde_json::json!({"seq": seq + 2, "event": "start", "version": 1, "torn": 0,
                    "follows": end(seq + 1, &last), "unix_ms": unix_ms()});
                let (begin, fresh) = chained(&start, FIRST, signer.as_ref());
                if sink.append(&line).and_then(|()| next.append(&begin)).is_ok() {
                    (sink, seq, link) = (next, seq + 2, fresh);
                    Ok(true)
                } else {
                    failed.store(true, SeqCst);
                    Err("the audit trail could not be written")
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct Memory(Arc<Mutex<(Vec<u8>, usize)>>);
    impl Sink for Memory {
        fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
            let mut state = self.0.lock().unwrap();
            if state.1 == 0 {
                // Half of the batch lands before the device gives up.
                let half = bytes.len() / 2;
                state.0.extend_from_slice(&bytes[..half]);
                return Err(io::Error::other("full"));
            }
            state.1 -= 1;
            state.0.extend_from_slice(bytes);
            Ok(())
        }
    }

    fn request(caller: &str) -> Record {
        Record {
            event: "request",
            caller: Some(caller.into()),
            role: Some("admin"),
            method: "GET",
            index: Some("items".into()),
            action: Some("_search".into()),
            ..Record::default()
        }
    }

    #[tokio::test]
    async fn a_failed_write_is_reported_and_nothing_follows_it() {
        let memory = Memory::default();
        memory.0.lock().unwrap().1 = 2;
        let trail = Trail::spawn(memory.clone(), 0, FIRST, None).unwrap();
        assert_eq!(trail.record(request("a")).await, Some(1));
        assert_eq!(trail.record(request("b")).await, Some(2));
        let written = memory.0.lock().unwrap().0.len();
        assert_eq!(trail.record(request("c")).await, None);
        let torn = memory.0.lock().unwrap().0.len();
        assert!(torn > written, "the failing write left a partial record");
        // The device recovers, but the trail stays closed behind the gap.
        memory.0.lock().unwrap().1 = 9;
        assert_eq!(trail.record(request("d")).await, None);
        assert_eq!(memory.0.lock().unwrap().0.len(), torn);
    }

    #[tokio::test]
    async fn concurrent_records_get_distinct_consecutive_numbers() {
        let memory = Memory::default();
        memory.0.lock().unwrap().1 = usize::MAX;
        let from = Link { crc: 99, ..FIRST };
        let trail = Trail::spawn(memory.clone(), 7, from, None).unwrap();
        let mut tasks = Vec::new();
        for at in 0..200 {
            let trail = trail.clone();
            tasks.push(tokio::spawn(async move {
                trail.record(request(&format!("c{at}"))).await
            }));
        }
        let mut seen = Vec::new();
        for task in tasks {
            seen.push(task.await.unwrap().unwrap());
        }
        seen.sort_unstable();
        assert_eq!(seen, (8..208).collect::<Vec<u64>>());
        // The bytes form one valid chain continuing from the given position.
        let bytes = memory.0.lock().unwrap().0.clone();
        let (mut seq, mut crc) = (7, 99);
        for line in bytes.split(|c| *c == b'\n').filter(|line| !line.is_empty()) {
            let (_, next, fields, _) = parse(line, seq + 1, crc).expect("valid record");
            assert_eq!(fields["event"], "request");
            seq += 1;
            crc = next;
        }
        assert_eq!(seq, 207);
    }

    #[cfg(unix)]
    #[test]
    fn verification_accepts_only_an_intact_chain_and_named_torn_lines() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("audit.log");
        let build = |records: &[serde_json::Value]| {
            let (mut bytes, mut crc) = (Vec::new(), FIRST);
            for record in records {
                let (line, next) = chained(record, crc, None);
                crc = next;
                bytes.extend(line);
            }
            bytes
        };
        let start =
            |seq: u64, torn: u64| serde_json::json!({"seq": seq, "event": "start", "torn": torn});
        let other = |seq: u64| serde_json::json!({"seq": seq, "event": "request"});
        // Numbers count without gaps even when the checksums fit.
        std::fs::write(&path, build(&[start(1, 0), other(3)])).unwrap();
        assert!(verify(&path, &Demand::default()).is_err());
        // A start may only claim a torn line that is really there.
        std::fs::write(&path, build(&[start(1, 0), start(2, 4)])).unwrap();
        assert!(verify(&path, &Demand::default()).is_err());
        let check = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            verify(&path, &Demand::default())
                .map(|report| (report.records, report.torn, report.tail))
        };
        assert_eq!(check(b""), Ok((0, 0, 0)));
        let good = build(&[start(1, 0), other(2), other(3)]);
        assert_eq!(check(&good), Ok((3, 0, 0)));
        // A cut-off end is reported as a tail and nothing else.
        let cut = &good[..good.len() - 5];
        let tail = cut.len() - cut.iter().rposition(|c| *c == b'\n').unwrap() - 1;
        assert_eq!(check(cut), Ok((2, 0, tail as u64)));
        // A start record that names the torn line continues the chain.
        let (prefix, crc) = {
            let (mut bytes, mut crc) = (Vec::new(), FIRST);
            for record in [start(1, 0), other(2)] {
                let (line, next) = chained(&record, crc, None);
                crc = next;
                bytes.extend(line);
            }
            (bytes, crc)
        };
        let resumed = |torn: u64, claimed: u64| {
            let mut bytes = prefix.clone();
            bytes.extend(std::iter::repeat_n(b'x', torn as usize));
            bytes.push(b'\n');
            let (line, next) = chained(&start(3, claimed), crc, None);
            bytes.extend(line);
            bytes.extend(chained(&other(4), next, None).0);
            bytes
        };
        assert_eq!(check(&resumed(12, 12)), Ok((4, 1, 0)));
        assert!(check(&resumed(12, 11)).is_err());
        assert!(check(&resumed(12, 0)).is_err());
        // Everything else is damage.
        let lines: Vec<&[u8]> = good.split_inclusive(|c| *c == b'\n').collect();
        for damaged in [
            [lines[0], lines[2]].concat(),
            [lines[1], lines[2]].concat(),
            [lines[0], lines[2], lines[1]].concat(),
            [lines[0], lines[1], lines[1], lines[2]].concat(),
            [lines[0], b"garbage\n", lines[1], lines[2]].concat(),
            [lines[0], lines[1], b"garbage\n"].concat(),
            [lines[0], b"a\n", b"b\n", lines[1]].concat(),
            good.iter()
                .map(|c| if *c == b'2' { b'5' } else { *c })
                .collect(),
        ] {
            assert!(
                check(&damaged).is_err(),
                "{}",
                String::from_utf8_lossy(&damaged)
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_that_was_moved_away_is_closed_and_followed() {
        for key in [None, Some(3)] {
            let signer = || key.map(|n| Signer::from_seed(&[n; 32]).unwrap());
            let demand = Demand::parse(signer().map(|s| s.public()).as_deref(), None).unwrap();
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("audit.log");
            let old = directory.path().join("old.log");
            let trail = Trail::open(&path, signer()).unwrap();
            assert_eq!(trail.record(request("a")).await, Some(2));
            assert_eq!(trail.rotate().await, Ok(false));
            std::fs::rename(&path, &old).unwrap();
            // Still written to the same file, whatever its name is.
            assert_eq!(trail.record(request("b")).await, Some(3));
            std::fs::write(&path, "foreign").unwrap();
            assert!(trail.rotate().await.is_err());
            assert_eq!(trail.record(request("c")).await, Some(4));
            std::fs::remove_file(&path).unwrap();
            assert_eq!(trail.rotate().await, Ok(true));
            assert_eq!(trail.rotate().await, Ok(false));
            assert_eq!(trail.record(request("d")).await, Some(7));
            let before = verify(&old, &demand).unwrap();
            let after = verify(&path, &demand).unwrap();
            assert_eq!(
                (before.records, before.last_seq, before.closed),
                (5, 5, true)
            );
            assert_eq!((after.records, after.last_seq, after.closed), (2, 7, false));
            assert_eq!(
                (before.follows.clone(), before.end()),
                (None, after.follows)
            );
            drop(trail);
            // A restart goes on with the new file and never with the old one.
            assert_eq!(Trail::open(&old, signer()).err(), Some(CLOSED));
            let trail = Trail::open(&path, signer()).unwrap();
            assert_eq!(trail.record(request("e")).await, Some(9));
            assert_eq!(verify(&path, &demand).unwrap().records, 4);
            let mut bytes = std::fs::read(&old).unwrap();
            let last = bytes
                .split_inclusive(|c| *c == b'\n')
                .next_back()
                .unwrap()
                .to_vec();
            bytes.extend(last);
            std::fs::write(&old, bytes).unwrap();
            assert!(verify(&old, &demand).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_signed_trail_refuses_what_the_checksum_alone_accepts() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("audit.log");
        let signer = |n: u8| Signer::from_seed(&[n; 32]).unwrap();
        let record = |seq: u64, status: u64| {
            if seq == 1 {
                serde_json::json!({"seq": seq, "event": "start", "torn": 0, "status": status})
            } else {
                serde_json::json!({"seq": seq, "event": "request", "status": status})
            }
        };
        // (record, key) pairs, chained from the first record on.
        let build = |rows: &[(serde_json::Value, Option<u8>)]| {
            let mut link = FIRST;
            rows.iter()
                .map(|(fields, key)| {
                    let (line, next) = chained(fields, link, key.map(signer).as_ref());
                    link = next;
                    line
                })
                .collect::<Vec<_>>()
        };
        let own = |status: u64, count: u64| {
            build(
                &(1..=count)
                    .map(|seq| (record(seq, status), Some(1)))
                    .collect::<Vec<_>>(),
            )
        };
        let public = signer(1).public();
        let demand = |checkpoint: Option<&str>| Demand::parse(Some(&public), checkpoint).unwrap();
        let check = |lines: &[Vec<u8>], demand: &Demand| {
            std::fs::write(&path, lines.concat()).unwrap();
            verify(&path, demand)
        };
        let good = own(200, 4);
        let report = check(&good, &demand(None)).unwrap();
        assert_eq!((report.records, report.signed), (4, Some(true)));
        let checkpoint = report.checkpoint().unwrap();
        assert!(check(&good, &demand(Some(&checkpoint))).is_ok());
        assert!(check(&own(200, 6), &demand(Some(&checkpoint))).is_ok());
        // Everything below is a perfect checksum chain.
        let other = own(201, 4);
        let unkeyed = Demand::default();
        for (name, forged) in [
            (
                "another key",
                build(
                    &(1..=4)
                        .map(|n| (record(n, 200), Some(2)))
                        .collect::<Vec<_>>(),
                ),
            ),
            (
                "no signatures",
                build(&(1..=4).map(|n| (record(n, 200), None)).collect::<Vec<_>>()),
            ),
        ] {
            assert!(check(&forged, &unkeyed).is_ok(), "{name}");
            assert!(check(&forged, &demand(None)).is_err(), "{name}");
        }
        let mixed = build(&[(record(1, 200), Some(1)), (record(2, 200), None)]);
        assert!(check(&mixed, &unkeyed).is_err(), "partly signed");
        // A recomputed checksum with the old signature behind it.
        let text = String::from_utf8(good[3].clone())
            .unwrap()
            .replace("200", "403");
        let (_, rest) = text.split_once(' ').unwrap();
        let body = &rest[..rest.rfind('}').unwrap() + 1];
        let previous =
            u32::from_str_radix(std::str::from_utf8(&good[2][..8]).unwrap(), 16).unwrap();
        let edited = format!("{:08x} {rest}", checksum(previous, body.as_bytes())).into_bytes();
        let edited = [good[..3].to_vec(), vec![edited]].concat();
        assert!(check(&edited, &unkeyed).is_ok());
        assert!(check(&edited, &demand(None)).is_err());
        // Signed records of another trail do not continue this one. Their
        // signature covers what came before, even if the checksum is redone.
        let (_, tail) = std::str::from_utf8(&other[3])
            .unwrap()
            .split_once(' ')
            .unwrap();
        let body = &tail[..tail.rfind('}').unwrap() + 1];
        let moved = format!("{:08x} {tail}", checksum(previous, body.as_bytes())).into_bytes();
        let moved = [good[..3].to_vec(), vec![moved]].concat();
        assert!(check(&moved, &unkeyed).is_ok());
        assert!(check(&moved, &demand(None)).is_err());
        // A different earlier record can be made to give the same CRC32. The
        // signature of the next record must still not fit behind it.
        let behind = |status: u64| {
            let (_, link) = chained(&record(1, status), FIRST, Some(&signer(1)));
            Link { crc: 7, ..link }
        };
        let (line, _) = chained(&record(2, 200), behind(200), Some(&signer(1)));
        let (body, crc, _, signature) = parse(line.trim_ascii_end(), 2, 7).unwrap();
        let key = unhex::<32>(&public).unwrap();
        let fits = |link: Link| {
            UnparsedPublicKey::new(&ED25519, key)
                .verify(&message(&link, crc, body), &signature.unwrap())
                .is_ok()
        };
        assert!(fits(behind(200)));
        assert!(!fits(behind(201)));
        // Removing the end or replacing the whole file needs the checkpoint.
        for shorter in [&good[..3], &other[..]] {
            assert!(check(shorter, &demand(None)).is_ok());
            assert!(check(shorter, &demand(Some(&checkpoint))).is_err());
        }
        for (key, at) in [
            (None, Some(checkpoint.as_str())),
            (Some("00"), None),
            (Some(public.to_uppercase().as_str()), None),
            (Some(public.as_str()), Some("4")),
            (Some(public.as_str()), Some("0:00")),
        ] {
            assert!(Demand::parse(key, at).is_err());
        }
        // A server continues a trail only the way it began.
        std::fs::write(&path, good.concat()).unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
        assert_eq!(Trail::open(&path, None).err(), Some(SIGNED));
        assert!(Trail::open(&path, Some(signer(2))).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), good.concat());
        assert!(Trail::open(&path, Some(signer(1))).is_ok());
        assert_eq!(
            verify(&path, &demand(Some(&checkpoint))).unwrap().records,
            5
        );
        let plain = build(&[(record(1, 200), None)]);
        std::fs::write(&path, plain.concat()).unwrap();
        assert_eq!(Trail::open(&path, Some(signer(1))).err(), Some(UNSIGNED));
    }
}
