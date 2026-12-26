//! Move a member's applied state to one that needs dropped log entries.
//! The sender streams frozen views of every index. The receiver spools and
//! checks the stream, builds exact copies in a staging directory and hands
//! them to its member thread, which decides whether to adopt them.
//!
//! A receiver that still has an index says how far its copy goes. Sequence
//! numbers follow the log, so every member gave the same document the same
//! one. The sender then streams what is newer and only names the rest,
//! which the receiver takes from its own segment files. A checksum over all
//! documents covers both parts.
use super::{
    Config, Event, Failure, Member, Roster, hello, welcome,
    wire::{self, Duplex},
    write_cursor, write_roster,
};
use crate::{
    consensus::{NodeId, Position},
    query::Schema,
};
use rustsearch_core::{Frozen, Index, Revision};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::mpsc,
};

/// A complete state, for members that do not know the other form.
pub(super) const MAGIC: &[u8; 4] = b"RSS1";
/// The receiver first names the indexes it can bring forward itself.
pub(super) const MAGIC_DELTA: &[u8; 4] = b"RSS2";
const MARKER: &str = ".cluster-install";
const STAGING: &str = ".installing-";
const SPOOL: &str = ".snapshot-";
const REPLACED: &str = ".replaced-";
const MAX_RECORD: usize = 72 * 1024 * 1024;
const END: u8 = 0;
const INDEX: u8 = 1;
const ROW: u8 = 2;
const HISTORY: u8 = 3;
/// The voting members as of the position, first in every stream.
const MEMBERS: u8 = 4;
/// Runs of sequence numbers below the receiver's clock that still live.
const KEPT: u8 = 5;
/// Count and checksum of all documents, after the last of them.
const SUM: u8 = 6;
/// Documents to look at before the sender lets the receiver hear from it.
const CHUNK: usize = 65_536;
const MAX_INVENTORY: usize = 64 * 1024;
const ROSTER: &str = "members";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    name: String,
    schema: Schema,
    clock: Revision,
    // Absent without a block, so that older members still understand it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    blocked: bool,
    // The receiver's clock this section starts from. Absent in a full one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<u64>,
}

/// An index of the receiver, linked into its staging directory.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Held {
    pub name: String,
    pub clock: Revision,
}

/// Adds up in any order, so segments need not match between members.
#[derive(Default, PartialEq)]
struct Tally {
    count: u64,
    sum: u64,
}
impl Tally {
    fn add(&mut self, id: &str, source: &[u8], version: u64, seq_no: u64) {
        let half = |salt: u8| {
            let mut crc = crc32fast::Hasher::new();
            crc.update(&[salt]);
            crc.update(&(id.len() as u32).to_be_bytes());
            crc.update(id.as_bytes());
            crc.update(&version.to_be_bytes());
            crc.update(&seq_no.to_be_bytes());
            crc.update(source);
            u64::from(crc.finalize())
        };
        // Spread the bits, or equal checksums of small changes could cancel.
        let mut mixed = (half(0) << 32 | half(1)) ^ seq_no.rotate_left(17);
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        self.sum = self.sum.wrapping_add(mixed ^ (mixed >> 31));
        self.count += 1;
    }

    fn bytes(&self) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&self.count.to_be_bytes());
        bytes[8..].copy_from_slice(&self.sum.to_be_bytes());
        bytes
    }
}

/// Sorted numbers as runs of a start and a length, 12 bytes each.
fn runs(numbers: &mut Vec<u64>) -> Vec<u8> {
    numbers.sort_unstable();
    let mut runs: Vec<(u64, u32)> = Vec::new();
    for number in numbers.drain(..) {
        match runs.last_mut() {
            Some((start, length)) if *start + u64::from(*length) == number => *length += 1,
            _ => runs.push((number, 1)),
        }
    }
    runs.iter()
        .flat_map(|(start, length)| {
            let mut bytes = [0; 12];
            bytes[..8].copy_from_slice(&start.to_be_bytes());
            bytes[8..].copy_from_slice(&length.to_be_bytes());
            bytes
        })
        .collect()
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

struct Summed<W: Write>(W, crc32fast::Hasher);
impl<W: Write> Summed<W> {
    fn record(&mut self, kind: u8, parts: &[&[u8]]) -> io::Result<()> {
        let length: usize = parts.iter().map(|part| part.len()).sum();
        if length > MAX_RECORD {
            return Err(invalid("snapshot record too large"));
        }
        let mut head = [kind, 0, 0, 0, 0];
        head[1..].copy_from_slice(&(length as u32).to_be_bytes());
        for part in [&head[..]].iter().chain(parts) {
            self.0.write_all(part)?;
            self.1.update(part);
        }
        Ok(())
    }
}

/// Stream the views to one peer. Blocks until done or failed.
pub(super) fn send(
    config: &Config,
    peer: Member,
    term: u64,
    last: Position,
    members: &[u8],
    // Each with its write block at the same position.
    views: Vec<(String, Frozen, bool)>,
) -> Result<(), Failure> {
    let greet = |magic| -> Result<Box<dyn Duplex>, Failure> {
        let mut stream = wire::connect(config.tls.as_ref(), peer)?;
        stream.write_all(&hello(config, peer.id, magic))?;
        stream.flush()?;
        let mut answer = [0; 5];
        stream.read_exact(&mut answer)?;
        if answer != welcome(peer.id) {
            return Err("unexpected peer".into());
        }
        Ok(stream)
    };
    let mut held = Vec::new();
    let mut stream = match greet(MAGIC_DELTA) {
        Ok(mut stream) => {
            let mut length = [0; 4];
            stream.read_exact(&mut length)?;
            let length = u32::from_be_bytes(length) as usize;
            if length > MAX_INVENTORY {
                return Err(invalid("inventory too large").into());
            }
            let mut body = vec![0; length];
            stream.read_exact(&mut body)?;
            held = serde_json::from_slice::<Vec<Held>>(&body)?;
            stream
        }
        // An older member hangs up on a greeting it does not know.
        Err(_) => greet(MAGIC)?,
    };
    let mut out = Summed(BufWriter::new(&mut stream), crc32fast::Hasher::new());
    let mut start = [0; 24];
    start[..8].copy_from_slice(&term.to_be_bytes());
    start[8..16].copy_from_slice(&last.index.to_be_bytes());
    start[16..].copy_from_slice(&last.term.to_be_bytes());
    out.0.write_all(&start)?;
    out.1.update(&start);
    out.record(MEMBERS, &[members])?;
    for (name, view, blocked) in views {
        // The same incarnation of the name, and no further than this state.
        let base = held
            .iter()
            .find(|held| {
                held.name == name
                    && held.clock.primary_term == view.clock.primary_term
                    && held.clock.seq_no <= view.clock.seq_no
            })
            .map(|held| held.clock.seq_no);
        let head = Head {
            name,
            schema: view.types.clone(),
            clock: view.clock,
            blocked,
            base,
        };
        out.record(INDEX, &[&serde_json::to_vec(&head)?])?;
        let mut failure = None;
        let (mut tally, mut kept, mut quiet) = (Tally::default(), Vec::new(), 0);
        let visited = view.visit(|id, source, version, seq_no| {
            if let Some(base) = base {
                tally.add(id, source, version, seq_no);
                quiet += 1;
                if seq_no < base {
                    kept.push(seq_no);
                }
                // Also shows a waiting receiver that this side still works.
                if quiet == CHUNK {
                    quiet = 0;
                    let told = out
                        .record(KEPT, &[&runs(&mut kept)])
                        .and_then(|()| out.0.flush());
                    if let Err(error) = told {
                        failure = Some(error);
                        return Err(rustsearch_core::Error::Corrupt);
                    }
                }
                if seq_no < base {
                    return Ok(());
                }
            }
            let parts = [
                &(id.len() as u16).to_be_bytes()[..],
                id.as_bytes(),
                &version.to_be_bytes(),
                &seq_no.to_be_bytes(),
                source,
            ];
            out.record(ROW, &parts).map_err(|error| {
                failure = Some(error);
                rustsearch_core::Error::Corrupt
            })
        });
        if let Some(error) = failure {
            return Err(error.into());
        }
        visited.map_err(|_| "unable to read a frozen index")?;
        if base.is_some() {
            out.record(KEPT, &[&runs(&mut kept)])?;
            out.record(SUM, &[&tally.bytes()])?;
        }
        out.record(HISTORY, &[&serde_json::to_vec(&view.history)?])?;
    }
    let sum = out.1.clone().finalize().to_be_bytes();
    out.record(END, &[&sum])?;
    out.0.flush()?;
    drop(out);
    // The receiver confirms once the stream is complete and intact.
    stream.read_exact(&mut [0; 5])?;
    Ok(())
}

fn read_record(input: &mut impl Read, body: &mut Vec<u8>) -> io::Result<u8> {
    let mut head = [0; 5];
    input.read_exact(&mut head)?;
    let length = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if length > MAX_RECORD {
        return Err(invalid("snapshot record too large"));
    }
    body.resize(length, 0);
    input.read_exact(body)?;
    Ok(head[0])
}

/// A complete, checked state waiting for the member thread's decision.
pub(super) struct Offer {
    pub from: NodeId,
    pub term: u64,
    pub last: Position,
    pub staging: tempfile::TempDir,
    pub names: Vec<String>,
    pub roster: Roster,
    /// Documents taken from this member's own files.
    pub reused: u64,
}

/// Receive one stream after the handshake and offer it to the member.
pub(super) fn receive(
    mut stream: Box<dyn Duplex>,
    from: NodeId,
    dir: &Path,
    events: &mpsc::SyncSender<Event>,
    // Links this member's own indexes into the staging directory, when the
    // sender can continue from them.
    held: Option<impl FnOnce(&Path) -> Vec<Held>>,
) -> Result<(), Failure> {
    let staging = tempfile::Builder::new().prefix(STAGING).tempdir_in(dir)?;
    let mut linked = Vec::new();
    if let Some(held) = held {
        linked = held(staging.path());
        let body = serde_json::to_vec(&linked)?;
        stream.write_all(&(body.len() as u32).to_be_bytes())?;
        stream.write_all(&body)?;
        stream.flush()?;
    }
    let mut start = [0; 24];
    stream.read_exact(&mut start)?;
    let number = |at: usize| u64::from_be_bytes(start[at..at + 8].try_into().unwrap_or([0; 8]));
    let (term, last) = (
        number(0),
        Position {
            index: number(8),
            term: number(16),
        },
    );
    // Spool first. Nothing is built from a stream that was cut or damaged.
    let mut spool = tempfile::Builder::new().prefix(SPOOL).tempfile_in(dir)?;
    let mut sum = crc32fast::Hasher::new();
    sum.update(&start);
    let mut body = Vec::new();
    {
        let mut input = BufReader::new(&mut stream);
        let mut output = BufWriter::new(spool.as_file_mut());
        loop {
            let kind = read_record(&mut input, &mut body)?;
            if kind == END {
                if body != sum.clone().finalize().to_be_bytes() {
                    return Err("snapshot checksum mismatch".into());
                }
                output.write_all(&[END, 0, 0, 0, 0])?;
                break;
            }
            let head = [&[kind][..], &(body.len() as u32).to_be_bytes()].concat();
            for part in [&head[..], &body[..]] {
                sum.update(part);
                output.write_all(part)?;
            }
        }
        output.flush()?;
    }
    spool.as_file_mut().seek(SeekFrom::Start(0))?;
    let (names, roster, reused) = build(
        &mut BufReader::new(spool.as_file_mut()),
        staging.path(),
        &linked,
    )?;
    drop(spool);
    // Building can outlast the sender's patience. The state is complete and
    // checked, so it counts whether or not the sender still hears this.
    let _ = stream
        .write_all(&welcome(from))
        .and_then(|()| stream.flush());
    let offer = Offer {
        from,
        term,
        last,
        staging,
        names,
        roster,
        reused,
    };
    events
        .try_send(Event::Snapshot(offer))
        .map_err(|_| "member is busy")?;
    Ok(())
}

/// Build one exact index copy per section of a checked spool file.
fn build(
    input: &mut (impl Read + Seek),
    staging: &Path,
    linked: &[Held],
) -> Result<(Vec<String>, Roster, u64), Failure> {
    let mut names = Vec::new();
    let mut body = Vec::new();
    let mut current: Option<rustsearch_core::Exact> = None;
    // What a section that continues from a linked index must add up to.
    let mut tally: Option<Tally> = None;
    let mut reused = 0;
    // The members travel with the state and are installed with it.
    if read_record(input, &mut body)? != MEMBERS {
        return Err("a snapshot starts with its members".into());
    }
    let roster = Roster::parse(&body).ok_or("invalid snapshot members")?;
    fs::write(staging.join(ROSTER), &body)?;
    fs::File::open(staging.join(ROSTER))?.sync_all()?;
    loop {
        match (read_record(input, &mut body)?, &mut current) {
            (END, None) => break,
            (INDEX, None) => {
                let head: Head = serde_json::from_slice(&body)?;
                if !crate::valid_name(&head.name) || names.contains(&head.name) || names.len() >= 32
                {
                    return Err("invalid snapshot index".into());
                }
                let path = staging.join(format!("index-{}", head.name));
                let base = linked.iter().find(|held| held.name == head.name);
                match (head.base, base) {
                    (None, None) => fs::create_dir(&path)?,
                    // It changed too much, or its name was given out again.
                    (None, Some(_)) => {
                        fs::remove_dir_all(&path)?;
                        fs::create_dir(&path)?;
                    }
                    (Some(base), Some(held)) if held.clock.seq_no == base => {}
                    _ => return Err("a snapshot continues from an unknown index".into()),
                }
                if head.blocked {
                    crate::block::Block::default()
                        .set(&path, true)
                        .map_err(|_| "unable to store a write block")?;
                }
                current = Some(match head.base {
                    None => Index::exact(&path, head.schema, head.clock)?,
                    Some(base) => {
                        let kept = kept(input, base)?;
                        let mut sum = Tally::default();
                        let exact =
                            Index::advance(&path, head.clock, |id, source, version, seq_no| {
                                let keep = contains(&kept, seq_no);
                                if keep {
                                    sum.add(id, source, version, seq_no);
                                }
                                keep
                            })?;
                        if *exact.schema() != head.schema {
                            return Err("this member's copy has other fields".into());
                        }
                        reused += sum.count;
                        tally = Some(sum);
                        exact
                    }
                });
                names.push(head.name);
            }
            (ROW, Some(exact)) => {
                let length = body
                    .get(..2)
                    .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
                    .ok_or("short snapshot row")?;
                let rest = body.get(2..).ok_or("short snapshot row")?;
                let (id, rest) = rest.split_at_checked(length).ok_or("short snapshot row")?;
                let (numbers, source) = rest.split_at_checked(16).ok_or("short snapshot row")?;
                let number = |at: usize| {
                    u64::from_be_bytes(numbers[at..at + 8].try_into().unwrap_or([0; 8]))
                };
                let id = std::str::from_utf8(id)?;
                if let Some(tally) = &mut tally {
                    tally.add(id, source, number(0), number(8));
                }
                exact.add(id, serde_json::from_slice(source)?, number(0), number(8))?;
            }
            // Read ahead when the section began.
            (KEPT, Some(_)) if tally.is_some() => {}
            (SUM, Some(_)) => {
                if tally.take().is_none_or(|tally| body != tally.bytes()) {
                    return Err("the documents of a continued index do not add up".into());
                }
            }
            (HISTORY, Some(_)) if tally.is_none() => {
                let exact = current.take().ok_or("snapshot order")?;
                drop(exact.finish(serde_json::from_slice(&body)?)?);
                let name = names.last().ok_or("snapshot order")?;
                crate::sync_directory(&staging.join(format!("index-{name}")))?;
            }
            _ => return Err("unexpected snapshot record".into()),
        }
    }
    // Linked for nothing: the group no longer has these.
    for held in linked {
        if !names.contains(&held.name) {
            fs::remove_dir_all(staging.join(format!("index-{}", held.name)))?;
        }
    }
    crate::sync_directory(staging)?;
    Ok((names, roster, reused))
}

/// Collect the runs of one section, from any place among its rows, and
/// return to where the section begins.
fn kept(input: &mut (impl Read + Seek), base: u64) -> Result<Vec<(u64, u32)>, Failure> {
    let begin = input.stream_position()?;
    let (mut runs, mut body) = (Vec::new(), Vec::new());
    loop {
        match read_record(input, &mut body)? {
            KEPT if body.len().is_multiple_of(12) => {
                for run in body.as_chunks::<12>().0 {
                    runs.push((
                        u64::from_be_bytes(run[..8].try_into()?),
                        u32::from_be_bytes(run[8..].try_into()?),
                    ));
                }
            }
            ROW => {}
            SUM => break,
            _ => return Err("unexpected snapshot record".into()),
        }
    }
    input.seek(SeekFrom::Start(begin))?;
    runs.sort_unstable();
    let mut next = 0;
    for &(start, length) in &runs {
        if start < next || length == 0 {
            return Err("overlapping runs in a snapshot".into());
        }
        next = start
            .checked_add(u64::from(length))
            .filter(|end| *end <= base)
            .ok_or("a run beyond this member's copy")?;
    }
    Ok(runs)
}

fn contains(runs: &[(u64, u32)], number: u64) -> bool {
    let after = runs.partition_point(|run| run.0 <= number);
    after > 0 && number - runs[after - 1].0 < u64::from(runs[after - 1].1)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    index: u64,
    term: u64,
    staging: String,
    names: Vec<String>,
}

/// Record the decision to adopt, before the consensus log is replaced.
/// From here on a restart completes or discards the installation.
pub(super) fn intend(dir: &Path, offer: Offer) -> io::Result<(PathBuf, Vec<String>)> {
    let staging = offer.staging.keep();
    let name = staging
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("staging name"))?
        .to_owned();
    let marker = Marker {
        index: offer.last.index,
        term: offer.last.term,
        staging: name,
        names: offer.names.clone(),
    };
    let mut file = tempfile::Builder::new()
        .prefix(".pending-")
        .tempfile_in(dir)?;
    file.write_all(&serde_json::to_vec(&marker)?)?;
    file.as_file().sync_all()?;
    file.persist(dir.join(MARKER))?;
    crate::publication::sync(dir)?;
    Ok((staging, offer.names))
}

/// Replace every index directory by the staged ones and record the
/// position. Safe to repeat after an interruption at any point.
pub(super) fn complete(dir: &Path, staging: &Path, names: &[String], last: u64) -> io::Result<()> {
    // A replaced directory is moved aside in one step, because background
    // work of the index that was just closed may still write into it.
    let trash = tempfile::Builder::new().prefix(REPLACED).tempdir_in(dir)?;
    let mut moved = 0;
    let mut aside = |path: &Path| -> io::Result<()> {
        moved += 1;
        fs::rename(path, trash.path().join(moved.to_string()))
    };
    for name in names {
        let staged = staging.join(format!("index-{name}"));
        let target = dir.join(format!("index-{name}"));
        if staged.symlink_metadata().is_ok() {
            if target.symlink_metadata().is_ok() {
                aside(&target)?;
            }
            fs::rename(staged, target)?;
        }
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(index) = name.to_str().and_then(|name| name.strip_prefix("index-")) else {
            continue;
        };
        if !names.iter().any(|kept| kept == index) {
            aside(&entry.path())?;
        }
    }
    crate::publication::sync(dir)?;
    // Who votes as of the position, durable before the position itself.
    if let Ok(body) = fs::read(staging.join(ROSTER)) {
        let roster = Roster::parse(&body).ok_or_else(|| invalid("staged members"))?;
        write_roster(dir, &roster)?;
    }
    write_cursor(dir, last, true)?;
    fs::remove_dir_all(staging)?;
    fs::remove_file(dir.join(MARKER))?;
    crate::publication::sync(dir)?;
    // What was replaced is no longer part of the member. A later start
    // removes whatever cannot be removed now.
    if trash.close().is_err() {
        eprintln!("unable to reclaim replaced index directories");
    }
    Ok(())
}

/// At startup, before any index is opened: finish an installation whose
/// log replacement was stored, discard one that was not, and remove what
/// an interrupted transfer left behind.
pub(super) fn recover(dir: &Path, base: Position) -> Result<(), Failure> {
    let path = dir.join(MARKER);
    if path.symlink_metadata().is_ok() {
        let marker: Marker = serde_json::from_slice(&fs::read(&path)?)?;
        let plain = |name: &str| {
            !name.contains(['/', '\\']) && name != "." && name != ".." && !name.is_empty()
        };
        if !marker.staging.starts_with(STAGING)
            || !plain(&marker.staging)
            || !marker.names.iter().all(|name| crate::valid_name(name))
        {
            return Err("invalid installation marker".into());
        }
        let staging = dir.join(&marker.staging);
        if (marker.index, marker.term) == (base.index, base.term) {
            if staging.symlink_metadata().is_ok() {
                complete(dir, &staging, &marker.names, marker.index)?;
            } else if super::read_cursor(&dir.join(super::CURSOR)).ok() == Some(marker.index) {
                // Everything was installed. Only the marker was left.
                fs::remove_file(&path)?;
            } else {
                return Err("an interrupted installation lost its staged indexes".into());
            }
        } else {
            if staging.symlink_metadata().is_ok() {
                fs::remove_dir_all(staging)?;
            }
            fs::remove_file(&path)?;
        }
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(STAGING) || name.starts_with(REPLACED) {
            fs::remove_dir_all(entry.path())?;
        } else if name.starts_with(SPOOL) {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(crate::publication::sync(dir)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::{MESSAGES, read_cursor};
    use rustsearch_core::FieldType;
    use serde_json::json;
    use std::net::{TcpListener, TcpStream};

    fn config(peer: std::net::SocketAddr) -> (Config, Member) {
        let member = |id, peer| Member {
            id,
            peer,
            http: "127.0.0.1:1".parse().unwrap(),
        };
        let members = vec![member(1, "127.0.0.1:2".parse().unwrap()), member(2, peer)];
        let config = Config {
            group: [7; 16],
            id: 1,
            secret: vec![b's'; 32],
            members: members.clone(),
            retain: 4,
            join: false,
            https: false,
            witness: None,
            identity: "0123456789abcdef0123456789abcdef".into(),
            tls: None,
        };
        (config, members[1])
    }

    fn roster() -> Roster {
        let member = |id, port: u16| Member {
            id,
            peer: format!("127.0.0.1:{port}").parse().unwrap(),
            http: format!("127.0.0.1:{}", port + 1).parse().unwrap(),
        };
        Roster {
            members: vec![member(1, 10), member(2, 20), member(6, 30)],
            highest: 9,
            seats: [(6, "00112233445566778899aabbccddeeff".to_owned())].into(),
        }
    }

    fn origin(dir: &Path) -> Index {
        let types = [
            ("n".to_owned(), FieldType::Long),
            ("label".to_owned(), FieldType::Text),
        ];
        let index = Index::create_with_term(dir, types.into_iter().collect(), 9).unwrap();
        let put = |id: &str, n: i64| (id.to_owned(), Some(json!({"n": n, "label": "row"})), 1);
        index
            .write_versioned(vec![put("a", 1), put("b", 2), put("c", 3)], false)
            .unwrap();
        index
            .write_versioned(vec![("b".into(), None, 2)], false)
            .unwrap();
        index
    }

    /// Run `send` against a listener that records the stream after the greeting.
    fn recorded(index: &Index, last: Position) -> Vec<u8> {
        recorded_with(index, last, &serde_json::to_vec(&roster()).unwrap())
    }

    fn recorded_with(index: &Index, last: Position, members: &[u8]) -> Vec<u8> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (config, peer) = config(listener.local_addr().unwrap());
        let greeting = hello(&config, 2, MAGIC).len();
        let reader = std::thread::spawn(move || {
            let mut head = vec![0; greeting];
            // A member that knows only complete states hangs up first.
            let (mut stream, _) = listener.accept().unwrap();
            stream.read_exact(&mut head).unwrap();
            assert_eq!(&head[..4], MAGIC_DELTA);
            drop(stream);
            let (mut stream, _) = listener.accept().unwrap();
            stream.read_exact(&mut head).unwrap();
            assert_eq!(&head[..4], MAGIC);
            assert_ne!(&head[..4], MESSAGES);
            stream.write_all(&welcome(2)).unwrap();
            let mut bytes = Vec::new();
            let mut chunk = [0; 4096];
            // The sender waits for a confirmation after its end record.
            loop {
                let read = stream.read(&mut chunk).unwrap();
                bytes.extend_from_slice(&chunk[..read]);
                if bytes.len() >= 9 && bytes[bytes.len() - 9..bytes.len() - 4] == [END, 0, 0, 0, 4]
                {
                    break;
                }
                assert_ne!(read, 0);
            }
            stream.write_all(&welcome(2)).unwrap();
            bytes
        });
        let views = vec![("items".to_owned(), index.freeze().unwrap(), true)];
        send(&config, peer, 5, last, members, views).unwrap();
        reader.join().unwrap()
    }

    /// Feed bytes to `receive` as if a peer had sent them after the greeting.
    fn offered(dir: &Path, bytes: &[u8]) -> Option<Offer> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        client.write_all(bytes).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let (events, inbox) = mpsc::sync_channel(1);
        let result = receive(Box::new(server), 1, dir, &events, NONE);
        match inbox.try_recv() {
            Ok(Event::Snapshot(offer)) => {
                assert!(result.is_ok());
                Some(offer)
            }
            _ => {
                assert!(result.is_err());
                None
            }
        }
    }

    /// Hands out a complete stream and accepts nothing back.
    struct Gone(std::io::Cursor<Vec<u8>>);
    impl Read for Gone {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.0.read(buffer)
        }
    }
    impl Write for Gone {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }

    /// Building a large state outlasts the sender's patience. What arrived
    /// complete and intact still counts.
    #[test]
    fn a_complete_state_counts_without_its_sender() {
        let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let last = Position { term: 3, index: 8 };
        let mut bytes = recorded(&origin(from.path()), last);
        let (events, inbox) = mpsc::sync_channel(1);
        let stream = |bytes: &[u8]| Box::new(Gone(std::io::Cursor::new(bytes.to_vec())));
        receive(stream(&bytes), 1, to.path(), &events, NONE).unwrap();
        let Ok(Event::Snapshot(offer)) = inbox.try_recv() else {
            panic!("the state was thrown away");
        };
        assert_eq!((offer.last, offer.names), (last, vec!["items".to_owned()]));
        // A damaged one never does.
        *bytes.last_mut().unwrap() ^= 1;
        assert!(receive(stream(&bytes), 1, to.path(), &events, NONE).is_err());
        assert!(inbox.try_recv().is_err());
    }

    #[test]
    fn a_stream_is_adopted_whole_or_not_at_all() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        fs::create_dir(&source).unwrap();
        let index = origin(&source);
        let last = Position { term: 4, index: 31 };
        let bytes = recorded(&index, last);
        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        let offer = offered(&target, &bytes).expect("intact stream");
        assert_eq!((offer.from, offer.term, offer.last), (1, 5, last));
        assert_eq!(offer.names, ["items"]);
        assert_eq!(offer.roster, roster());
        // A state without valid members is refused like a damaged one.
        let mut nobody = roster();
        nobody.highest = 2;
        for members in [serde_json::to_vec(&nobody).unwrap(), b"{}".to_vec()] {
            let bad = recorded_with(&index, last, &members);
            let other = root.path().join(format!("refused-{}", members.len()));
            fs::create_dir(&other).unwrap();
            assert!(offered(&other, &bad).is_none());
            assert!(fs::read_dir(&other).unwrap().next().is_none());
        }
        let path = offer.staging.path().join("index-items");
        assert!(crate::block::Block::open(&path).unwrap().active());
        let copy = Index::open(path).unwrap();
        assert_eq!(copy.clock(), index.clock());
        for id in ["a", "b", "c"] {
            let strip = |row: Option<(serde_json::Value, Option<Revision>, u64)>| row;
            assert_eq!(
                strip(copy.get_revision(id).unwrap()),
                strip(index.get_revision(id).unwrap()),
                "{id}"
            );
        }
        assert_eq!(
            copy.freeze().unwrap().history,
            index.freeze().unwrap().history
        );
        drop((copy, offer));
        // Any single damaged byte and any cut refuse the whole stream.
        for at in (0..bytes.len()).step_by(7) {
            let mut damaged = bytes.clone();
            damaged[at] ^= 0x10;
            assert!(offered(&target, &damaged).is_none(), "byte {at}");
        }
        for cut in (0..bytes.len()).step_by(11) {
            assert!(offered(&target, &bytes[..cut]).is_none(), "cut {cut}");
        }
        // A refused stream leaves nothing behind.
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    }

    const NONE: Option<fn(&Path) -> Vec<Held>> = None;

    type Rows = std::collections::BTreeMap<String, (serde_json::Value, u64, u64)>;

    fn rows(index: &Index) -> Rows {
        let mut rows = Rows::new();
        let mut add = |id: &str, source: &[u8], version, seq_no| {
            let source = serde_json::from_slice(source).unwrap();
            rows.insert(id.to_owned(), (source, version, seq_no));
            Ok(())
        };
        index.freeze().unwrap().visit(&mut add).unwrap();
        rows
    }

    fn write(index: &Index, changes: &[(String, Option<serde_json::Value>)]) {
        index.bulk(changes.to_vec()).unwrap();
    }

    /// Move the state of `leader` to a member that holds `own`, over a real
    /// connection. Returns what it offers and how many bytes it was sent.
    fn moved(
        leader: &[(&str, &Index)],
        own: &[(&str, &Index, &Path)],
        dir: &Path,
    ) -> Result<(Offer, u64), Failure> {
        struct Counted(TcpStream, std::sync::Arc<std::sync::atomic::AtomicU64>);
        impl Read for Counted {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                let read = self.0.read(buffer)?;
                self.1
                    .fetch_add(read as u64, std::sync::atomic::Ordering::Relaxed);
                Ok(read)
            }
        }
        impl Write for Counted {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.write(bytes)
            }
            fn flush(&mut self) -> io::Result<()> {
                self.0.flush()
            }
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (config, peer) = config(listener.local_addr().unwrap());
        let greeting = hello(&config, 2, MAGIC_DELTA).len();
        let last = Position { term: 4, index: 31 };
        let views = leader
            .iter()
            .map(|(name, index)| (name.to_string(), index.freeze().unwrap(), false))
            .collect();
        let sender = std::thread::spawn(move || {
            let members = serde_json::to_vec(&roster()).unwrap();
            // The receiver decides what its result is worth.
            let _ = send(&config, peer, 5, last, &members, views);
        });
        let (mut stream, _) = listener.accept().unwrap();
        // A sender that tries again finds nobody.
        drop(listener);
        let mut head = vec![0; greeting];
        stream.read_exact(&mut head).unwrap();
        assert_eq!(&head[..4], MAGIC_DELTA);
        stream.write_all(&welcome(2)).unwrap();
        let read = std::sync::Arc::default();
        let (events, inbox) = mpsc::sync_channel(1);
        let held = |staging: &Path| {
            own.iter()
                .map(|(name, index, from)| Held {
                    name: name.to_string(),
                    clock: index
                        .branch(from, &staging.join(format!("index-{name}")))
                        .unwrap(),
                })
                .collect()
        };
        let stream = Box::new(Counted(stream, std::sync::Arc::clone(&read)));
        let result = receive(stream, 1, dir, &events, Some(held));
        sender.join().unwrap();
        result?;
        let Ok(Event::Snapshot(offer)) = inbox.try_recv() else {
            panic!("no offer");
        };
        Ok((offer, read.load(std::sync::atomic::Ordering::Relaxed)))
    }

    fn pair(root: &Path, name: &str, term: u64) -> (Index, PathBuf) {
        let types = [
            ("n".to_owned(), FieldType::Long),
            ("pad".to_owned(), FieldType::Keyword),
        ]
        .into();
        let path = root.join(name);
        (Index::create_with_term(&path, types, term).unwrap(), path)
    }

    fn some(n: u64) -> Option<serde_json::Value> {
        Some(json!({"n": n, "pad": "x".repeat(200)}))
    }

    #[test]
    fn a_member_takes_unchanged_documents_from_its_own_files() {
        let mut random = 11u64;
        let mut next = move |below: u64| {
            random = random
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (random >> 33) % below
        };
        for round in 0..5 {
            let root = tempfile::tempdir().unwrap();
            let (leader, _) = pair(root.path(), "leader", 9);
            let (own, path) = pair(root.path(), "own", 9);
            let ids = 40 + next(200);
            let mut batch = |size: u64| -> Vec<_> {
                (0..size)
                    .map(|_| (format!("d{}", next(ids)), next(4)))
                    .map(|(id, kind)| (id, (kind > 0).then(|| some(kind)).flatten()))
                    .collect()
            };
            for _ in 0..3 {
                let batch = batch(90);
                write(&leader, &batch);
                write(&own, &batch);
            }
            // The last round has nothing new for this member.
            for _ in 0..if round == 4 { 0 } else { 1 + round % 3 } {
                write(&leader, &batch(6));
            }
            let own_clock = own.clock().seq_no;
            let dir = root.path().join("dir");
            fs::create_dir(&dir).unwrap();
            let (offer, bytes) =
                moved(&[("items", &leader)], &[("items", &own, &path)], &dir).unwrap();
            let target = rows(&leader);
            let unchanged = target.values().filter(|row| row.2 < own_clock).count() as u64;
            assert!(unchanged > 0);
            assert_eq!(offer.reused, unchanged);
            let (full, everything) =
                moved(&[("items", &leader)], &[], &root.path().join("dir")).unwrap();
            assert_eq!(full.reused, 0);
            assert!(bytes < everything, "{bytes} of {everything}");
            for offer in [offer, full] {
                let copy = Index::open(offer.staging.path().join("index-items")).unwrap();
                assert_eq!(rows(&copy), target, "round {round}");
                assert_eq!(copy.clock(), leader.clock());
                assert_eq!(
                    copy.freeze().unwrap().history,
                    leader.freeze().unwrap().history
                );
            }
        }
    }

    #[test]
    fn only_a_matching_copy_is_continued() {
        let root = tempfile::tempdir().unwrap();
        let first: Vec<_> = (0..30).map(|n| (format!("d{n}"), some(n))).collect();
        let (leader, _) = pair(root.path(), "leader", 9);
        write(&leader, &first);
        write(&leader, &[("d1".into(), None), ("d2".into(), some(5))]);
        let try_with = |name: &str, own: &Index, path: &Path| {
            let dir = root.path().join(format!("dir-{name}"));
            fs::create_dir(&dir).unwrap();
            let result = moved(&[("items", &leader)], &[(name, own, path)], &dir);
            if result.is_err() {
                assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "leftovers");
            }
            result.map(|(offer, _)| {
                let entries = tree(offer.staging.path());
                assert_eq!(entries, ["index-items", "members"]);
                let copy = Index::open(offer.staging.path().join("index-items")).unwrap();
                assert_eq!(rows(&copy), rows(&leader));
                offer.reused
            })
        };
        // An index the group no longer has is dropped, and one that was
        // created again under the same name starts over.
        let (own, path) = pair(root.path(), "gone", 9);
        write(&own, &first);
        assert_eq!(try_with("gone", &own, &path).unwrap(), 0);
        let (own, path) = pair(root.path(), "again", 10);
        write(&own, &first);
        assert_eq!(try_with("items", &own, &path).unwrap(), 0);
        fs::remove_dir_all(root.path().join("dir-items")).unwrap();
        // Ahead of the sender: its state cannot be continued backwards.
        let (own, path) = pair(root.path(), "ahead", 9);
        write(&own, &first);
        write(&own, &first[..5]);
        assert_eq!(try_with("items", &own, &path).unwrap(), 0);
        fs::remove_dir_all(root.path().join("dir-items")).unwrap();
        // A copy that differs under the same numbers must never be used:
        // another value, another version, a document less.
        for wrong in 0..3 {
            let (own, path) = pair(root.path(), &format!("wrong-{wrong}"), 9);
            let mut other = first.clone();
            match wrong {
                0 => other[20].1 = some(777),
                1 => other[20].0 = "d10".into(),
                _ => other[20].1 = None,
            }
            write(&own, &other);
            assert_eq!(own.clock().seq_no, 30);
            assert!(try_with("items", &own, &path).is_err(), "case {wrong}");
            fs::remove_dir_all(root.path().join("dir-items")).unwrap();
        }
    }

    #[test]
    fn runs_hold_exactly_the_numbers_they_were_made_of() {
        let mut numbers = vec![9, 3, 4, 5, 0, 20];
        let bytes = runs(&mut numbers);
        assert_eq!(bytes.len(), 4 * 12);
        assert!(numbers.is_empty() && runs(&mut numbers).is_empty());
        let section = |bodies: &[&[u8]]| {
            let mut out = Summed(Vec::new(), crc32fast::Hasher::new());
            for body in bodies {
                out.record(KEPT, &[body]).unwrap();
                out.record(ROW, &[b"skipped"]).unwrap();
            }
            out.record(SUM, &[&[0; 16]]).unwrap();
            io::Cursor::new(out.0)
        };
        let mut input = section(&[&bytes[24..], &bytes[..24]]);
        let found = kept(&mut input, 21).unwrap();
        assert_eq!(input.position(), 0);
        let held: Vec<u64> = (0..30).filter(|n| contains(&found, *n)).collect();
        assert_eq!(held, [0, 3, 4, 5, 9, 20]);
        assert!(kept(&mut section(&[&bytes]), 20).is_err());
        assert!(kept(&mut section(&[&bytes, &bytes[..12]]), 21).is_err());
        assert!(kept(&mut section(&[&bytes[..11]]), 21).is_err());
        assert!(!contains(&[], 0));
    }

    fn tree(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn staged(dir: &Path, last: Position) -> PathBuf {
        for (name, text) in [("index-kept", "old kept"), ("index-gone", "old gone")] {
            fs::create_dir(dir.join(name)).unwrap();
            fs::write(dir.join(name).join("data"), text).unwrap();
        }
        write_cursor(dir, 3, true).unwrap();
        let staging = tempfile::Builder::new()
            .prefix(STAGING)
            .tempdir_in(dir)
            .unwrap();
        for name in ["index-kept", "index-new"] {
            fs::create_dir(staging.path().join(name)).unwrap();
            fs::write(staging.path().join(name).join("data"), "adopted").unwrap();
        }
        fs::write(
            staging.path().join(ROSTER),
            serde_json::to_vec(&roster()).unwrap(),
        )
        .unwrap();
        let offer = Offer {
            from: 1,
            term: 9,
            last,
            staging,
            names: vec!["kept".into(), "new".into()],
            roster: roster(),
            reused: 0,
        };
        intend(dir, offer).unwrap().0
    }

    #[test]
    fn an_interrupted_installation_is_finished_or_discarded_at_startup() {
        let last = Position { term: 2, index: 40 };
        let adopted = [
            ".cluster-applied",
            ".cluster-members",
            "index-kept",
            "index-new",
        ];
        let read =
            |dir: &Path, name: &str| fs::read_to_string(dir.join(name).join("data")).unwrap();
        // Stored log replacement, nothing moved yet.
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        staged(dir, last);
        fs::write(dir.join(".snapshot-stray"), "x").unwrap();
        fs::create_dir(dir.join(".installing-stray")).unwrap();
        recover(dir, last).unwrap();
        assert_eq!(tree(dir), adopted);
        assert_eq!(
            (read(dir, "index-kept"), read(dir, "index-new")),
            ("adopted".into(), "adopted".into())
        );
        assert_eq!(read_cursor(&dir.join(".cluster-applied")).unwrap(), 40);
        assert_eq!(crate::cluster::read_roster(dir).unwrap(), Some(roster()));
        recover(dir, last).unwrap();
        assert_eq!(tree(dir), adopted);
        // Interrupted after each step of the replacement.
        for step in 0..5 {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path();
            let staging = staged(dir, last);
            if step >= 1 {
                fs::remove_dir_all(dir.join("index-kept")).unwrap();
            }
            if step >= 2 {
                fs::rename(staging.join("index-kept"), dir.join("index-kept")).unwrap();
                fs::rename(staging.join("index-new"), dir.join("index-new")).unwrap();
            }
            if step >= 3 {
                fs::remove_dir_all(dir.join("index-gone")).unwrap();
                write_roster(dir, &roster()).unwrap();
                write_cursor(dir, 40, true).unwrap();
            }
            if step >= 4 {
                // Everything is installed. Only the marker is left.
                fs::remove_dir_all(&staging).unwrap();
            }
            recover(dir, last).unwrap();
            assert_eq!(tree(dir), adopted, "step {step}");
            assert_eq!(read(dir, "index-kept"), "adopted");
            assert_eq!(read_cursor(&dir.join(".cluster-applied")).unwrap(), 40);
            assert_eq!(crate::cluster::read_roster(dir).unwrap(), Some(roster()));
        }
        // Staged indexes that vanish before the position is recorded are a
        // loss, not a finished installation.
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let staging = staged(dir, last);
        fs::remove_dir_all(&staging).unwrap();
        assert!(recover(dir, last).is_err());
        assert_eq!(read_cursor(&dir.join(".cluster-applied")).unwrap(), 3);
        // The log replacement was never stored. The old state stands.
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        staged(dir, last);
        recover(dir, Position { term: 1, index: 3 }).unwrap();
        assert_eq!(tree(dir), [".cluster-applied", "index-gone", "index-kept"]);
        assert_eq!(read(dir, "index-kept"), "old kept");
        assert_eq!(read_cursor(&dir.join(".cluster-applied")).unwrap(), 3);
        // A marker that points outside the directory is refused untouched.
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        staged(dir, last);
        let text = fs::read_to_string(dir.join(MARKER)).unwrap();
        for bad in [
            text.replace(STAGING, "../.installing-"),
            text.replace("\"new\"", "\"../x\""),
        ] {
            assert_ne!(bad, text);
            fs::write(dir.join(MARKER), bad).unwrap();
            assert!(recover(dir, last).is_err());
            assert_eq!(read(dir, "index-kept"), "old kept");
        }
    }
}
