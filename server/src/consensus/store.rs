//! Durable term, vote and log for one member on a trusted local Unix
//! filesystem. One process owns the directory through an advisory lock.
//! A checksummed record of the log's end is synchronized after each append,
//! so damage inside the recorded extent is never mistaken for a torn tail.
use super::{Entry, Hard, Node, NodeId, Ready};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const STATE: &str = "state";
const LOG: &str = "log";
const STATE_LEN: usize = 34;
const LOG_HEADER: usize = 21;
// Two alternating records of the confirmed end of the log follow the header.
const SLOT: usize = 32;
const DATA: usize = LOG_HEADER + 2 * SLOT;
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

pub struct Store {
    dir: PathBuf,
    _lock: File,
    group: [u8; 16],
    id: NodeId,
    hard: Hard,
    log: File,
    // Byte offset where each entry starts, then the end of the file.
    offsets: Vec<u64>,
    // CRC of each frame, preceded by zero for the empty log.
    chain: Vec<u32>,
    sequence: u64,
    confirmed: bool,
}

impl Store {
    fn lock(path: &Path, group: [u8; 16], id: NodeId) -> io::Result<(PathBuf, File)> {
        if group == [0; 16] || id == 0 || !path.symlink_metadata()?.is_dir() {
            return Err(invalid());
        }
        let dir = path.canonicalize()?;
        let lock = File::open(&dir)?;
        lock.try_lock().map_err(io::Error::from)?;
        Ok((dir, lock))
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
            offsets: vec![DATA as u64],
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
    pub fn open(path: &Path, group: [u8; 16], id: NodeId) -> io::Result<(Self, Hard, Vec<Entry>)> {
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
        if bytes.len() < DATA || bytes[..LOG_HEADER] != header(group, id) {
            return Err(invalid());
        }
        // One record may be torn by an interrupted update. The other holds.
        let extent = [LOG_HEADER, LOG_HEADER + SLOT]
            .into_iter()
            .filter_map(|at| Extent::decode(&bytes[at..at + SLOT]))
            .max_by_key(|extent| extent.sequence)
            .ok_or_else(invalid)?;
        let end = usize::try_from(extent.end).map_err(|_| invalid())?;
        if end < DATA || end > bytes.len() {
            return Err(invalid());
        }
        let mut entries = Vec::new();
        let mut offsets = vec![DATA as u64];
        let mut chain = vec![0];
        let mut at = DATA;
        let mut term = 0;
        // Every confirmed frame must be intact. Nothing here is optional.
        while at < end {
            let (entry, size, crc) = parse(
                &bytes[at..end],
                entries.len() as u64 + 1,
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
            entries.len() as u64 + 1,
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
            offsets,
            chain,
            sequence: extent.sequence,
            confirmed: true,
        };
        if unrecorded {
            store.confirm()?;
        }
        Ok((store, hard, entries))
    }

    /// Record the current end of the log in the older of the two records.
    fn confirm(&mut self) -> io::Result<()> {
        let extent = Extent {
            sequence: self.sequence + 1,
            end: self.offsets[self.offsets.len() - 1],
            count: self.offsets.len() as u64 - 1,
            chain: self.chain[self.chain.len() - 1],
        };
        let at = LOG_HEADER + SLOT * (extent.sequence % 2) as usize;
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
        if let Some(from) = ready.log_from {
            let keep = usize::try_from(from)
                .ok()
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
                    (keep + offset) as u64 + 1,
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
}

#[cfg(test)]
mod tests;
