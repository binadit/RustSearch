//! Optional durable audit trail of the CLI. One private append-only file of
//! chained records. A request runs only after its record is on disk, and its
//! response leaves only after the outcome is. No path beyond the index name
//! and route keyword, no query, body, document ID or credential is written.
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::SystemTime,
};
use tokio::sync::{mpsc, oneshot};

const INVALID: &str = "audit file is damaged, keep it and start with a new file";
const PRIVATE: &str = "audit file must be a regular file with mode 0600 in an existing directory";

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
    fn line(&self, seq: u64, previous: u32) -> (Vec<u8>, u32) {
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
        chained(&fields, previous)
    }
}

fn chained(fields: &serde_json::Value, previous: u32) -> (Vec<u8>, u32) {
    let body = fields.to_string();
    let crc = checksum(previous, body.as_bytes());
    (format!("{crc:08x} {body}\n").into_bytes(), crc)
}

/// Each checksum covers the previous one, so records cannot be reordered,
/// removed from the middle or edited without a mismatch. It is not a
/// signature: someone who can write the file can recompute the chain.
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
    crc: u32,
    /// Bytes of a cut-off final line that no start has acknowledged yet.
    tail: u64,
}

/// Read the whole chain. Nothing is repaired.
pub fn verify(path: &Path) -> Result<Report, &'static str> {
    let mut input = BufReader::new(File::open(path).map_err(|_| PRIVATE)?);
    let mut report = Report {
        records: 0,
        last_seq: 0,
        torn: 0,
        crc: 0,
        tail: 0,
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
        match (parse(text, report.last_seq + 1, report.crc), pending) {
            (Some((crc, fields)), waiting) => {
                let named = waiting.map_or(0, |(bytes, _)| bytes);
                if !complete
                    || (fields["event"] == "start") != fields["torn"].is_u64()
                    || (fields["event"] == "start" && fields["torn"] != named)
                    || (fields["event"] != "start" && waiting.is_some())
                {
                    return Err(INVALID);
                }
                report.torn += u64::from(waiting.is_some());
                pending = None;
                report.crc = crc;
                report.last_seq += 1;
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
    Ok(report)
}

fn parse(line: &[u8], seq: u64, previous: u32) -> Option<(u32, serde_json::Value)> {
    let (crc, body) = (line.get(..8)?, line.get(9..)?);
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
        .then_some((crc, fields))
}

trait Sink: Send + 'static {
    fn append(&mut self, bytes: &[u8]) -> io::Result<()>;
}

impl Sink for File {
    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.write_all(bytes)?;
        self.sync_data()
    }
}

struct Job {
    record: Record,
    done: oneshot::Sender<Option<u64>>,
}

#[derive(Clone)]
pub struct Trail {
    jobs: mpsc::Sender<Job>,
    failed: Arc<AtomicBool>,
}

impl Trail {
    /// Verify or create the file, note the start and begin writing.
    #[cfg(unix)]
    pub fn open(path: &Path) -> Result<Self, &'static str> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let mut options = std::fs::OpenOptions::new();
        options.append(true).mode(0o600);
        let (mut file, report) = match std::fs::symlink_metadata(path) {
            Ok(found) => {
                if !found.is_file() || found.mode() & 0o7777 != 0o600 {
                    return Err(PRIVATE);
                }
                let report = verify(path)?;
                (options.open(path).map_err(|_| PRIVATE)?, report)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let file = options.create_new(true).open(path).map_err(|_| PRIVATE)?;
                let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
                File::open(parent.unwrap_or(Path::new(".")))
                    .and_then(|directory| directory.sync_all())
                    .map_err(|_| PRIVATE)?;
                (file, verify(path)?)
            }
            Err(_) => return Err(PRIVATE),
        };
        let opened = file.metadata().map_err(|_| PRIVATE)?;
        if !opened.is_file() || opened.mode() & 0o7777 != 0o600 {
            return Err(PRIVATE);
        }
        // A cut-off line stays in the file. The start record names its length.
        let seq = report.last_seq + 1;
        let (line, crc) = chained(
            &serde_json::json!({"seq": seq, "event": "start", "version": 1, "torn": report.tail,
                "unix_ms": SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis() as u64}),
            report.crc,
        );
        let mut bytes = if report.tail > 0 {
            vec![b'\n']
        } else {
            Vec::new()
        };
        bytes.extend(line);
        file.append(&bytes)
            .map_err(|_| "audit file could not be written")?;
        Self::spawn(file, seq, crc).map_err(|_| "audit writer could not start")
    }

    #[cfg(not(unix))]
    pub fn open(_: &Path) -> Result<Self, &'static str> {
        Err("--audit-file requires Unix")
    }

    fn spawn(sink: impl Sink, seq: u64, crc: u32) -> io::Result<Self> {
        let (jobs, queue) = mpsc::channel(1024);
        let failed = Arc::new(AtomicBool::new(false));
        let flag = failed.clone();
        std::thread::Builder::new()
            .name("audit-trail".into())
            .spawn(move || write(queue, sink, seq, crc, flag))?;
        Ok(Self { jobs, failed })
    }

    /// The record's number once it is on disk. None: it is not, and no
    /// later record will be either until the operator restarts the server.
    pub async fn record(&self, record: Record) -> Option<u64> {
        if self.failed.load(SeqCst) {
            return None;
        }
        let (done, written) = oneshot::channel();
        self.jobs.send(Job { record, done }).await.ok()?;
        written.await.ok().flatten()
    }
}

/// One write and one sync cover every record that waited meanwhile.
fn write(
    mut queue: mpsc::Receiver<Job>,
    mut sink: impl Sink,
    mut seq: u64,
    mut crc: u32,
    failed: Arc<AtomicBool>,
) {
    while let Some(first) = queue.blocking_recv() {
        let mut jobs = vec![first];
        while jobs.len() < 256
            && let Ok(job) = queue.try_recv()
        {
            jobs.push(job);
        }
        let first = seq + 1;
        if !failed.load(SeqCst) {
            let mut bytes = Vec::new();
            for job in &jobs {
                seq += 1;
                let (line, next) = job.record.line(seq, crc);
                crc = next;
                bytes.extend(line);
            }
            if sink.append(&bytes).is_err() {
                // A partial write may be on disk. Never write behind it.
                failed.store(true, SeqCst);
            }
        }
        let lost = failed.load(SeqCst);
        for (at, job) in jobs.into_iter().enumerate() {
            let _ = job.done.send((!lost).then_some(first + at as u64));
        }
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
        let trail = Trail::spawn(memory.clone(), 0, 0).unwrap();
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
        let trail = Trail::spawn(memory.clone(), 7, 99).unwrap();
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
            let (next, fields) = parse(line, seq + 1, crc).expect("valid record");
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
            let (mut bytes, mut crc) = (Vec::new(), 0);
            for record in records {
                let (line, next) = chained(record, crc);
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
        assert!(verify(&path).is_err());
        // A start may only claim a torn line that is really there.
        std::fs::write(&path, build(&[start(1, 0), start(2, 4)])).unwrap();
        assert!(verify(&path).is_err());
        let check = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            verify(&path).map(|report| (report.records, report.torn, report.tail))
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
            let (mut bytes, mut crc) = (Vec::new(), 0);
            for record in [start(1, 0), other(2)] {
                let (line, next) = chained(&record, crc);
                crc = next;
                bytes.extend(line);
            }
            (bytes, crc)
        };
        let resumed = |torn: u64, claimed: u64| {
            let mut bytes = prefix.clone();
            bytes.extend(std::iter::repeat_n(b'x', torn as usize));
            bytes.push(b'\n');
            let (line, next) = chained(&start(3, claimed), crc);
            bytes.extend(line);
            bytes.extend(chained(&other(4), next).0);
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
}
