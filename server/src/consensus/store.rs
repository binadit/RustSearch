//! Durable term, vote and log for one member on a trusted local Unix
//! filesystem. One process owns the directory through an advisory lock.
//! A checksummed record of the log's end is synchronized after each append,
//! so damage inside the recorded extent is never mistaken for a torn tail.
use super::{Entry, Hard, Node, NodeId, Position, Ready};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const STATE: &str = "state";
const LOG: &str = "log";
const STATE_LEN: usize = 34;
// A log that never dropped a prefix has the short header and a zero base.
const LOG_HEADER: usize = 21;
// The long header adds the base index and term, the CRC that the first
// retained frame chains from and a CRC over the header.
const BASED_HEADER: usize = LOG_HEADER + 24;
// Two alternating records of the confirmed end of the log follow the header.
const SLOT: usize = 32;
// Magic, payload length, index, term and the CRC of the previous frame.
const FRAME_HEADER: usize = 28;
const FRAME_OVERHEAD: usize = FRAME_HEADER + 4;
pub const MAX_PAYLOAD: usize = 64 * 1024 * 1024;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid consensus state")
}

fn state(group: [u8; 16], id: NodeId, hard: Hard) -> [u8; STATE_LEN] {
    let mut bytes = [0; STATE_LEN];
    bytes[..4].copy_from_slice(b"RSH1");
    bytes[4..20].copy_from_slice(&group);
    bytes[20] = id;
    bytes[21..29].copy_from_slice(&hard.term.to_be_bytes());
    bytes[29] = hard.vote.unwrap_or(0);
    let checksum = crc32fast::hash(&bytes[..30]);
    bytes[30..].copy_from_slice(&checksum.to_be_bytes());
    bytes
}

fn header(group: [u8; 16], id: NodeId) -> [u8; LOG_HEADER] {
    let mut bytes = [0; LOG_HEADER];
    bytes[..4].copy_from_slice(b"RSL1");
    bytes[4..20].copy_from_slice(&group);
    bytes[20] = id;
    bytes
}

fn based_header(group: [u8; 16], id: NodeId, base: Position, chain: u32) -> [u8; BASED_HEADER] {
    let mut bytes = [0; BASED_HEADER];
    bytes[..LOG_HEADER].copy_from_slice(&header(group, id));
    bytes[..4].copy_from_slice(b"RSL2");
    bytes[21..29].copy_from_slice(&base.index.to_be_bytes());
    bytes[29..37].copy_from_slice(&base.term.to_be_bytes());
    bytes[37..41].copy_from_slice(&chain.to_be_bytes());
    let checksum = crc32fast::hash(&bytes[..41]);
    bytes[41..].copy_from_slice(&checksum.to_be_bytes());
    bytes
}

fn frame(index: u64, entry: &Entry, previous: u32, out: &mut Vec<u8>) -> u32 {
    let start = out.len();
    out.extend_from_slice(b"RSE1");
    out.extend_from_slice(&(entry.payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&index.to_be_bytes());
    out.extend_from_slice(&entry.term.to_be_bytes());
    out.extend_from_slice(&previous.to_be_bytes());
    out.extend_from_slice(&entry.payload);
    let crc = crc32fast::hash(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
    crc
}

/// Parse one frame at the start of `bytes` that continues the given chain.
fn parse(bytes: &[u8], index: u64, previous: u32) -> Option<(Entry, usize, u32)> {
    if bytes.len() < FRAME_OVERHEAD || &bytes[..4] != b"RSE1" {
        return None;
    }
    let length = u32::from_be_bytes(bytes[4..8].try_into().ok()?) as usize;
    let end = FRAME_HEADER.checked_add(length)?;
    if length > MAX_PAYLOAD || bytes.len() < end + 4 {
        return None;
    }
    let crc = u32::from_be_bytes(bytes[end..end + 4].try_into().ok()?);
    if u64::from_be_bytes(bytes[8..16].try_into().ok()?) != index
        || u32::from_be_bytes(bytes[24..28].try_into().ok()?) != previous
        || crc32fast::hash(&bytes[..end]) != crc
    {
        return None;
    }
    let entry = Entry {
        term: u64::from_be_bytes(bytes[16..24].try_into().ok()?),
        payload: bytes[FRAME_HEADER..end].to_vec(),
    };
    Some((entry, end + 4, crc))
}

/// The confirmed extent of the log. Frames beyond it were never acknowledged.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Extent {
    sequence: u64,
    end: u64,
    count: u64,
    chain: u32,
}

impl Extent {
    fn encode(self) -> [u8; SLOT] {
        let mut bytes = [0; SLOT];
        bytes[..8].copy_from_slice(&self.sequence.to_be_bytes());
        bytes[8..16].copy_from_slice(&self.end.to_be_bytes());
        bytes[16..24].copy_from_slice(&self.count.to_be_bytes());
        bytes[24..28].copy_from_slice(&self.chain.to_be_bytes());
        let checksum = crc32fast::hash(&bytes[..28]);
        bytes[28..].copy_from_slice(&checksum.to_be_bytes());
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let extent = Self {
            sequence: u64::from_be_bytes(bytes[..8].try_into().ok()?),
            end: u64::from_be_bytes(bytes[8..16].try_into().ok()?),
            count: u64::from_be_bytes(bytes[16..24].try_into().ok()?),
            chain: u32::from_be_bytes(bytes[24..28].try_into().ok()?),
        };
        (extent.sequence > 0 && bytes == extent.encode()).then_some(extent)
    }
}

/// The advisory lock on the directory. Closing the file alone can leave
/// the lock held by a duplicate that a child process inherited between
/// fork and exec, so the process that took it releases it explicitly.
struct DirLock {
    file: File,
    owner: u32,
}

impl Drop for DirLock {
    fn drop(&mut self) {
        if self.owner == std::process::id() {
            // Closing the file still releases an unshared lock.
            let _ = self.file.unlock();
        }
    }
}

pub struct Store {
    dir: PathBuf,
    _lock: DirLock,
    group: [u8; 16],
    id: NodeId,
    hard: Hard,
    log: File,
    // Position of the last dropped entry and the length of the header.
    base: Position,
    header: usize,
    // Byte offset where each retained entry starts, then the end of the file.
    offsets: Vec<u64>,
    // CRC of each retained frame, preceded by the one they chain from.
    chain: Vec<u32>,
    sequence: u64,
    confirmed: bool,
}

impl Store {
    fn lock(path: &Path, group: [u8; 16], id: NodeId) -> io::Result<(PathBuf, DirLock)> {
        if group == [0; 16] || id == 0 || !path.symlink_metadata()?.is_dir() {
            return Err(invalid());
        }
        let dir = path.canonicalize()?;
        let lock = File::open(&dir)?;
        lock.try_lock().map_err(io::Error::from)?;
        Ok((
            dir,
            DirLock {
                file: lock,
                owner: std::process::id(),
            },
        ))
    }

    fn write_state(&self, hard: Hard, initial: bool) -> io::Result<()> {
        let mut file = tempfile::Builder::new()
            .prefix(".pending-")
            .tempfile_in(&self.dir)?;
        file.write_all(&state(self.group, self.id, hard))?;
        file.as_file().sync_all()?;
        let path = self.dir.join(STATE);
        if initial {
            file.persist_noclobber(path)?;
        } else {
            file.persist(path)?;
        }
        crate::publication::sync(&self.dir)
    }

    /// Bootstrap an empty directory. Never use this to replace a lost member.
    pub fn initialize(path: &Path, group: [u8; 16], id: NodeId) -> io::Result<Self> {
        let (dir, lock) = Self::lock(path, group, id)?;
        if dir.read_dir()?.next().is_some() {
            return Err(invalid());
        }
        let mut log = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.join(LOG))?;
        log.write_all(&header(group, id))?;
        log.write_all(&[0; 2 * SLOT])?;
        let mut store = Self {
            dir,
            _lock: lock,
            group,
            id,
            hard: Hard::default(),
            log,
            base: Position { term: 0, index: 0 },
            header: LOG_HEADER,
            offsets: vec![(LOG_HEADER + 2 * SLOT) as u64],
            chain: vec![0],
            sequence: 0,
            confirmed: true,
        };
        store.confirm()?;
        // The state file is written last and marks a complete bootstrap.
        store.write_state(store.hard, true)?;
        Ok(store)
    }

    /// Reopen and return the state to hand to `Node::restore`. Past the
    /// confirmed end, complete chained frames are kept and the remainder of
    /// an interrupted append is removed. Any other damage is an error.
    pub fn open(
        path: &Path,
        group: [u8; 16],
        id: NodeId,
    ) -> io::Result<(Self, Hard, Position, Vec<Entry>)> {
        let (dir, lock) = Self::lock(path, group, id)?;
        let file = dir.join(STATE);
        let meta = file.symlink_metadata()?;
        if !meta.is_file() || meta.len() != STATE_LEN as u64 {
            return Err(invalid());
        }
        let bytes = fs::read(file)?;
        let hard = Hard {
            term: u64::from_be_bytes(bytes[21..29].try_into().map_err(|_| invalid())?),
            vote: (bytes[29] != 0).then_some(bytes[29]),
        };
        if bytes != state(group, id, hard) {
            return Err(invalid());
        }
        let path = dir.join(LOG);
        if !path.symlink_metadata()?.is_file() {
            return Err(invalid());
        }
        let mut log = OpenOptions::new().read(true).write(true).open(path)?;
        let mut bytes = Vec::new();
        log.read_to_end(&mut bytes)?;
        let (base, first, header_len) = if bytes.starts_with(b"RSL2") {
            if bytes.len() < BASED_HEADER {
                return Err(invalid());
            }
            let number = |at: usize| -> io::Result<u64> {
                Ok(u64::from_be_bytes(
                    bytes[at..at + 8].try_into().map_err(|_| invalid())?,
                ))
            };
            let base = Position {
                index: number(21)?,
                term: number(29)?,
            };
            let first = u32::from_be_bytes(bytes[37..41].try_into().map_err(|_| invalid())?);
            if bytes[..BASED_HEADER] != based_header(group, id, base, first)
                || base.index == 0
                || base.term == 0
                || base.term > hard.term
            {
                return Err(invalid());
            }
            (base, first, BASED_HEADER)
        } else {
            (Position { term: 0, index: 0 }, 0, LOG_HEADER)
        };
        let data = header_len + 2 * SLOT;
        if bytes.len() < data
            || (header_len == LOG_HEADER && bytes[..LOG_HEADER] != header(group, id))
        {
            return Err(invalid());
        }
        // One record may be torn by an interrupted update. The other holds.
        let extent = [header_len, header_len + SLOT]
            .into_iter()
            .filter_map(|at| Extent::decode(&bytes[at..at + SLOT]))
            .max_by_key(|extent| extent.sequence)
            .ok_or_else(invalid)?;
        let end = usize::try_from(extent.end).map_err(|_| invalid())?;
        if end < data || end > bytes.len() {
            return Err(invalid());
        }
        let mut entries = Vec::new();
        let mut offsets = vec![data as u64];
        let mut chain = vec![first];
        let mut at = data;
        let mut term = base.term;
        // Every confirmed frame must be intact. Nothing here is optional.
        while at < end {
            let (entry, size, crc) = parse(
                &bytes[at..end],
                base.index + entries.len() as u64 + 1,
                chain[chain.len() - 1],
            )
            .ok_or_else(invalid)?;
            if entry.term < term.max(1) || entry.term > hard.term {
                return Err(invalid());
            }
            term = entry.term;
            at += size;
            entries.push(entry);
            offsets.push(at as u64);
            chain.push(crc);
        }
        if entries.len() as u64 != extent.count || chain[chain.len() - 1] != extent.chain {
            return Err(invalid());
        }
        // Complete frames that continue the chain were synchronized before
        // their record of the end. Keeping them is always safe, and it means
        // damage to the newer record alone loses nothing.
        while let Some((entry, size, crc)) = parse(
            &bytes[at..],
            base.index + entries.len() as u64 + 1,
            chain[chain.len() - 1],
        ) {
            if entry.term < term.max(1) || entry.term > hard.term {
                return Err(invalid());
            }
            term = entry.term;
            at += size;
            entries.push(entry);
            offsets.push(at as u64);
            chain.push(crc);
        }
        if at < bytes.len() {
            // The rest of an interrupted append. No reply depended on it.
            log.set_len(at as u64)?;
            log.sync_all()?;
        }
        let unrecorded = entries.len() as u64 != extent.count;
        crate::publication::sync(&dir)?;
        let mut store = Self {
            dir,
            _lock: lock,
            group,
            id,
            hard,
            log,
            base,
            header: header_len,
            offsets,
            chain,
            sequence: extent.sequence,
            confirmed: true,
        };
        if unrecorded {
            store.confirm()?;
        }
        Ok((store, hard, base, entries))
    }

    /// Record the current end of the log in the older of the two records.
    fn confirm(&mut self) -> io::Result<()> {
        let extent = Extent {
            sequence: self.sequence + 1,
            end: self.offsets[self.offsets.len() - 1],
            count: self.offsets.len() as u64 - 1,
            chain: self.chain[self.chain.len() - 1],
        };
        let at = self.header + SLOT * (extent.sequence % 2) as usize;
        self.log.seek(SeekFrom::Start(at as u64))?;
        self.log.write_all(&extent.encode())?;
        self.log.sync_all()?;
        self.sequence = extent.sequence;
        Ok(())
    }

    /// Make one `Ready` durable. Call before sending its messages.
    /// After an error, drop the node and this handle and reopen both.
    pub fn persist(&mut self, node: &Node, ready: &Ready) -> io::Result<()> {
        if !self.confirmed {
            return Err(invalid());
        }
        self.confirmed = false;
        // A log entry may carry the new term, so the term goes first.
        if ready.hard_changed {
            let hard = node.hard();
            if hard.term < self.hard.term {
                return Err(invalid());
            }
            self.write_state(hard, false)?;
            self.hard = hard;
        }
        if let Some(base) = ready.reset {
            if base != node.base() || base.index <= self.base.index || !node.log().is_empty() {
                return Err(invalid());
            }
            // The CRC of the adopted entry is unknown. The chain restarts.
            self.replace(base, 0, &[])?;
        }
        if let Some(from) = ready.log_from {
            let keep = from
                .checked_sub(self.base.index)
                .and_then(|from| usize::try_from(from).ok())
                .and_then(|from| from.checked_sub(1))
                .filter(|keep| *keep < self.offsets.len() && *keep <= node.log().len())
                .ok_or_else(invalid)?;
            if keep + 1 < self.offsets.len() {
                // Withdraw the replaced suffix before its bytes change.
                self.offsets.truncate(keep + 1);
                self.chain.truncate(keep + 1);
                self.confirm()?;
            }
            let mut bytes = Vec::new();
            for (offset, entry) in node.log()[keep..].iter().enumerate() {
                if entry.payload.len() > MAX_PAYLOAD {
                    return Err(invalid());
                }
                let crc = frame(
                    self.base.index + (keep + offset) as u64 + 1,
                    entry,
                    self.chain[self.chain.len() - 1],
                    &mut bytes,
                );
                self.offsets.push(self.offsets[keep] + bytes.len() as u64);
                self.chain.push(crc);
            }
            self.log.set_len(self.offsets[keep])?;
            self.log.seek(SeekFrom::Start(self.offsets[keep]))?;
            self.log.write_all(&bytes)?;
            self.log.sync_all()?;
            self.confirm()?;
        }
        self.confirmed = true;
        Ok(())
    }

    /// Drop the durable prefix that `Node::compact` dropped. Call when no
    /// `Ready` is outstanding and the state machine is durable through the
    /// node's base. After an error, drop the node and this handle.
    pub fn compact(&mut self, node: &Node) -> io::Result<()> {
        let base = node.base();
        let dropped = base
            .index
            .checked_sub(self.base.index)
            .and_then(|count| usize::try_from(count).ok())
            .filter(|count| *count < self.offsets.len())
            .ok_or_else(invalid)?;
        if !self.confirmed || node.log().len() != self.offsets.len() - 1 - dropped {
            return Err(invalid());
        }
        if dropped == 0 {
            return Ok(());
        }
        self.confirmed = false;
        self.replace(base, self.chain[dropped], node.log())?;
        self.confirmed = true;
        Ok(())
    }

    /// Publish a new log file holding these entries after this base.
    fn replace(&mut self, base: Position, first: u32, entries: &[Entry]) -> io::Result<()> {
        let data = BASED_HEADER + 2 * SLOT;
        let mut bytes = based_header(self.group, self.id, base, first).to_vec();
        bytes.resize(data, 0);
        let mut offsets = vec![data as u64];
        let mut chain = vec![first];
        for (offset, entry) in entries.iter().enumerate() {
            let crc = frame(
                base.index + offset as u64 + 1,
                entry,
                chain[chain.len() - 1],
                &mut bytes,
            );
            offsets.push(bytes.len() as u64);
            chain.push(crc);
        }
        let extent = Extent {
            sequence: 1,
            end: bytes.len() as u64,
            count: entries.len() as u64,
            chain: chain[chain.len() - 1],
        };
        let slot = BASED_HEADER + SLOT;
        bytes[slot..slot + SLOT].copy_from_slice(&extent.encode());
        let mut file = tempfile::Builder::new()
            .prefix(".pending-")
            .tempfile_in(&self.dir)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        let log = file
            .persist(self.dir.join(LOG))
            .map_err(|error| error.error)?;
        crate::publication::sync(&self.dir)?;
        self.log = log;
        self.base = base;
        self.header = BASED_HEADER;
        self.offsets = offsets;
        self.chain = chain;
        self.sequence = 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
