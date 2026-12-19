//! Experimental standalone local journal. No catalog or network hooks.
use crate::ballot::LogPosition;
use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};

const MAX_RECORDS: u64 = 256;
const MAX_PAYLOAD: usize = 64 * 1024;
pub(crate) const HEADER: usize = 40;
pub(crate) const OVERHEAD: usize = HEADER + 4;
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid journal state")
}
fn name(index: u64) -> String {
    format!("{index:04}.rsj")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub(crate) group: [u8; 16],
    pub(crate) index: u64,
    pub(crate) term: u64,
    pub(crate) crc: u32,
}

impl Checkpoint {
    /// Bootstrap only. This proves no acknowledged prefix beyond genesis.
    pub fn genesis(group: [u8; 16]) -> Self {
        frame(group, 0, 0, 0, &[]).1
    }

    pub fn position(self) -> io::Result<LogPosition> {
        LogPosition::new(self.term, self.index)
    }
}

/// Use a private, pre-existing, durable Unix directory per journal.
pub struct Journal {
    dir: PathBuf,
    _lock: File,
    tip: Option<Checkpoint>,
    chain: Vec<Checkpoint>,
    entries: Vec<Vec<u8>>,
}

impl Journal {
    fn lock(path: &Path, group: [u8; 16]) -> io::Result<Self> {
        if group == [0; 16] || !path.symlink_metadata()?.is_dir() {
            return Err(invalid());
        }
        let dir = path.canonicalize()?;
        let lock = File::open(&dir)?;
        lock.try_lock().map_err(io::Error::from)?;
        Ok(Self {
            dir,
            _lock: lock,
            tip: None,
            chain: Vec::new(),
            entries: Vec::new(),
        })
    }

    pub fn initialize(path: &Path, group: [u8; 16]) -> io::Result<Self> {
        let mut journal = Self::lock(path, group)?;
        if journal.dir.read_dir()?.next().is_some() {
            return Err(invalid());
        }
        journal.publish(group, 0, 0, 0, &[])?;
        Ok(journal)
    }

    /// Require the last externally recorded acknowledgement as a prefix.
    pub fn open(path: &Path, group: [u8; 16], minimum: Checkpoint) -> io::Result<Self> {
        let mut journal = Self::lock(path, group)?;
        let mut count = 0;
        for entry in journal.dir.read_dir()? {
            let entry = entry?;
            let label = entry.file_name();
            if label.as_encoded_bytes().starts_with(b".pending-") && entry.file_type()?.is_file() {
                continue;
            }
            count += 1;
            if count > MAX_RECORDS + 1 {
                return Err(invalid());
            }
        }
        if minimum.group != group || count <= minimum.index {
            return Err(invalid());
        }
        let mut previous = 0;
        let mut term = 0;
        for index in 0..count {
            let file = journal.dir.join(name(index));
            let metadata = file.symlink_metadata()?;
            if !metadata.is_file() || metadata.len() > (OVERHEAD + MAX_PAYLOAD) as u64 {
                return Err(invalid());
            }
            let bytes = std::fs::read(file)?;
            if bytes.len() < OVERHEAD || (index == 0) != (bytes.len() == OVERHEAD) {
                return Err(invalid());
            }
            let current = u64::from_be_bytes(bytes[28..36].try_into().map_err(|_| invalid())?);
            if current < term || (index == 0) != (current == 0) {
                return Err(invalid());
            }
            let payload = &bytes[HEADER..bytes.len() - 4];
            let (expected, tip) = frame(group, index, current, previous, payload);
            if bytes != expected || (index == minimum.index && tip != minimum) {
                return Err(invalid());
            }
            if index > 0 {
                journal.entries.push(payload.to_vec());
            }
            previous = tip.crc;
            term = current;
            journal.chain.push(tip);
            journal.tip = Some(tip);
        }
        crate::publication::sync(&journal.dir)?;
        Ok(journal)
    }

    pub(crate) fn matches(&self, other: &Self, group: [u8; 16], term: u64) -> io::Result<bool> {
        if self.tip()?.group != group || other.tip()?.group != group {
            return Err(invalid());
        }
        Ok(self.tip()?.term == term && self.chain == other.chain && self.entries == other.entries)
    }

    pub fn tip(&self) -> io::Result<Checkpoint> {
        self.tip.ok_or_else(invalid)
    }

    /// Select only the prefix through an independently retained checkpoint.
    pub fn records_through(&self, through: Checkpoint) -> io::Result<impl Iterator<Item = &[u8]>> {
        self.tip()?;
        let len = usize::try_from(through.index).map_err(|_| invalid())?;
        if self.chain.get(len) != Some(&through) {
            return Err(invalid());
        }
        Ok(self.entries[..len].iter().map(Vec::as_slice))
    }

    /// All visible records for reconciliation, including any unacknowledged suffix.
    pub fn records(&self) -> io::Result<impl Iterator<Item = &[u8]>> {
        self.tip()?;
        Ok(self.entries.iter().map(Vec::as_slice))
    }

    /// A failed publication requires reopening. Reconcile any visible suffix first.
    pub fn append(
        &mut self,
        expected: Checkpoint,
        term: u64,
        payload: &[u8],
    ) -> io::Result<Checkpoint> {
        let tip = self.tip()?;
        if expected != tip
            || tip.index >= MAX_RECORDS
            || term == 0
            || term < tip.term
            || payload.is_empty()
            || payload.len() > MAX_PAYLOAD
        {
            return Err(invalid());
        }
        self.publish(tip.group, tip.index + 1, term, tip.crc, payload)
    }

    fn publish(
        &mut self,
        group: [u8; 16],
        index: u64,
        term: u64,
        previous: u32,
        payload: &[u8],
    ) -> io::Result<Checkpoint> {
        let (bytes, tip) = frame(group, index, term, previous, payload);
        self.tip = None;
        let mut file = tempfile::Builder::new()
            .prefix(".pending-")
            .tempfile_in(&self.dir)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(self.dir.join(name(index)))?;
        crate::publication::sync(&self.dir)?;
        if index > 0 {
            self.entries.push(payload.to_vec());
        }
        self.chain.push(tip);
        self.tip = Some(tip);
        Ok(tip)
    }
}

pub(crate) fn frame(
    group: [u8; 16],
    index: u64,
    term: u64,
    previous: u32,
    payload: &[u8],
) -> (Vec<u8>, Checkpoint) {
    let mut bytes = Vec::with_capacity(payload.len() + OVERHEAD);
    bytes.extend_from_slice(b"RSJ1");
    bytes.extend_from_slice(&group);
    bytes.extend_from_slice(&index.to_be_bytes());
    bytes.extend_from_slice(&term.to_be_bytes());
    bytes.extend_from_slice(&previous.to_be_bytes());
    bytes.extend_from_slice(payload);
    let crc = crc32fast::hash(&bytes);
    bytes.extend_from_slice(&crc.to_be_bytes());
    (
        bytes,
        Checkpoint {
            group,
            index,
            term,
            crc,
        },
    )
}

#[cfg(test)]
mod tests;
