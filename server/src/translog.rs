//! Live per-index intent log for one standalone Unix writer.
//! A batch is durable here before the index commit and confirmed after it.
//! The catalog lock and the per-index write guard serialize every caller.
use crate::journal::{Checkpoint, HEADER, OVERHEAD, frame};
use rustsearch_core::Revision;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(crate) const DIR: &str = "translog";
pub(crate) const MAX_PAYLOAD: usize = 64 * 1024 * 1024;
const STATE: &str = "applied";
const STATE_LEN: usize = 60;
// Reserved for a later election term. A local writer never changes it.
const TERM: u64 = 1;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid transaction log")
}

fn name(index: u64) -> String {
    format!("{index:020}.rsj")
}

fn number(bytes: &[u8]) -> io::Result<u64> {
    Ok(u64::from_be_bytes(bytes.try_into().map_err(|_| invalid())?))
}

fn encode(applied: Checkpoint, clock: Revision) -> [u8; STATE_LEN] {
    let mut bytes = [0; STATE_LEN];
    bytes[..4].copy_from_slice(b"RSA1");
    bytes[4..20].copy_from_slice(&applied.group);
    bytes[20..28].copy_from_slice(&applied.index.to_be_bytes());
    bytes[28..36].copy_from_slice(&applied.term.to_be_bytes());
    bytes[36..40].copy_from_slice(&applied.crc.to_be_bytes());
    bytes[40..48].copy_from_slice(&clock.seq_no.to_be_bytes());
    bytes[48..56].copy_from_slice(&clock.primary_term.to_be_bytes());
    let checksum = crc32fast::hash(&bytes[..56]);
    bytes[56..].copy_from_slice(&checksum.to_be_bytes());
    bytes
}

fn persist(dir: &Path, applied: Checkpoint, clock: Revision) -> io::Result<()> {
    let mut file = tempfile::Builder::new()
        .prefix(".pending-")
        .tempfile_in(dir)?;
    file.write_all(&encode(applied, clock))?;
    file.as_file().sync_all()?;
    file.persist(dir.join(STATE))?;
    crate::publication::sync(dir)
}

/// Bound the encoded batch while serializing it.
#[derive(Default)]
pub(crate) struct Limited(pub Vec<u8>);
impl Write for Limited {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_PAYLOAD - self.0.len() {
            return Err(invalid());
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The one batch that reached the log without a confirmed index position.
pub(crate) struct Tail {
    pub record: Checkpoint,
    pub payload: Vec<u8>,
    /// Sequence numbers the index allocated beyond the saved position.
    pub advanced: u64,
}

pub(crate) struct Translog {
    dir: PathBuf,
    applied: Checkpoint,
    clock: Revision,
    pending: Option<Checkpoint>,
    confirmed: bool,
}

impl Translog {
    /// Open the log beside an index whose committed clock is supplied, or
    /// start one at that clock. Only a missing directory is ever adopted.
    pub(crate) fn open(root: &Path, clock: Revision) -> io::Result<(Self, Option<Tail>)> {
        let dir = root.join(DIR);
        match dir.symlink_metadata() {
            Ok(meta) if meta.is_dir() => Self::load(dir, clock),
            Ok(_) => Err(invalid()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Ok((Self::adopt(root, dir, clock)?, None))
            }
            Err(error) => Err(error),
        }
    }

    fn adopt(root: &Path, dir: PathBuf, clock: Revision) -> io::Result<Self> {
        let mut group = [0; 16];
        getrandom::fill(&mut group).map_err(|_| io::Error::other("entropy unavailable"))?;
        if group == [0; 16] {
            return Err(invalid());
        }
        let applied = Checkpoint::genesis(group);
        let staging = tempfile::Builder::new()
            .prefix(".translog-")
            .tempdir_in(root)?;
        persist(staging.path(), applied, clock)?;
        fs::rename(staging.path(), &dir)?;
        // The staging name no longer exists. Nothing is left to clean up.
        drop(staging.keep());
        crate::publication::sync(root)?;
        Ok(Self {
            dir,
            applied,
            clock,
            pending: None,
            confirmed: true,
        })
    }

    fn load(dir: PathBuf, clock: Revision) -> io::Result<(Self, Option<Tail>)> {
        let state = dir.join(STATE);
        let meta = state.symlink_metadata()?;
        if !meta.is_file() || meta.len() != STATE_LEN as u64 {
            return Err(invalid());
        }
        let bytes = fs::read(state)?;
        let applied = Checkpoint {
            group: bytes[4..20].try_into().map_err(|_| invalid())?,
            index: number(&bytes[20..28])?,
            term: number(&bytes[28..36])?,
            crc: u32::from_be_bytes(bytes[36..40].try_into().map_err(|_| invalid())?),
        };
        let saved = Revision {
            seq_no: number(&bytes[40..48])?,
            primary_term: number(&bytes[48..56])?,
        };
        if bytes != encode(applied, saved)
            || applied.group == [0; 16]
            || (applied.index == 0) != (applied.term == 0)
            || (applied.index == 0 && applied != Checkpoint::genesis(applied.group))
            || saved.seq_no > clock.seq_no
        {
            return Err(invalid());
        }
        if saved.primary_term != clock.primary_term {
            // An index without a commit draws a new term each time it opens.
            if saved.seq_no != 0 || clock.seq_no != 0 {
                return Err(invalid());
            }
            persist(&dir, applied, clock)?;
        }
        let mut stale = Vec::new();
        let mut unconfirmed = None;
        for entry in dir.read_dir()? {
            let entry = entry?;
            let label = entry.file_name();
            let label = label.to_str().ok_or_else(invalid)?;
            if label == STATE {
                continue;
            }
            if !entry.file_type()?.is_file() {
                return Err(invalid());
            }
            if label.starts_with(".pending-") {
                stale.push(entry.path());
                continue;
            }
            let index = label
                .strip_suffix(".rsj")
                .filter(|digits| digits.len() == 20 && digits.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|digits| digits.parse::<u64>().ok())
                .ok_or_else(invalid)?;
            if index <= applied.index {
                stale.push(entry.path());
            } else if applied.index.checked_add(1) != Some(index) || unconfirmed.is_some() {
                return Err(invalid());
            } else {
                unconfirmed = Some((index, entry.path()));
            }
        }
        let advanced = clock.seq_no - saved.seq_no;
        let tail = if let Some((index, path)) = unconfirmed {
            let size = path.symlink_metadata()?.len();
            if size <= OVERHEAD as u64 || size > (OVERHEAD + MAX_PAYLOAD) as u64 {
                return Err(invalid());
            }
            let bytes = fs::read(path)?;
            if bytes.len() <= OVERHEAD {
                return Err(invalid());
            }
            let term = number(&bytes[28..36])?;
            let payload = &bytes[HEADER..bytes.len() - 4];
            let (expected, record) = frame(applied.group, index, term, applied.crc, payload);
            if bytes != expected || term == 0 || term < applied.term {
                return Err(invalid());
            }
            Some(Tail {
                record,
                payload: payload.to_vec(),
                advanced,
            })
        } else if advanced != 0 {
            // The index changed without this log, or either side was replaced.
            return Err(invalid());
        } else {
            None
        };
        // Confirmed positions supersede these files. Removal is only cleanup.
        for path in stale {
            fs::remove_file(path)?;
        }
        crate::publication::sync(&dir)?;
        Ok((
            Self {
                dir,
                applied,
                clock,
                pending: tail.as_ref().map(|tail| tail.record),
                confirmed: true,
            },
            tail,
        ))
    }

    #[cfg(test)]
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// The batch awaiting an index position, with the last confirmed clock.
    pub(crate) fn pending(&self) -> Option<(Checkpoint, Revision)> {
        self.pending.map(|record| (record, self.clock))
    }

    /// Publish one batch durably before the index sees it.
    /// After an error the outcome is unknown until the catalog reopens.
    pub(crate) fn append(&mut self, payload: &[u8]) -> io::Result<Checkpoint> {
        if !self.confirmed
            || self.pending.is_some()
            || payload.is_empty()
            || payload.len() > MAX_PAYLOAD
        {
            return Err(invalid());
        }
        let index = self.applied.index.checked_add(1).ok_or_else(invalid)?;
        let term = self.applied.term.max(TERM);
        let (bytes, record) = frame(self.applied.group, index, term, self.applied.crc, payload);
        self.confirmed = false;
        let mut file = tempfile::Builder::new()
            .prefix(".pending-")
            .tempfile_in(&self.dir)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(self.dir.join(name(index)))?;
        self.pending = Some(record);
        crate::publication::sync(&self.dir)?;
        self.confirmed = true;
        Ok(record)
    }

    /// Record that the index committed the pending batch at this clock.
    pub(crate) fn commit(&mut self, record: Checkpoint, clock: Revision) -> io::Result<()> {
        if !self.confirmed
            || self.pending != Some(record)
            || clock.primary_term != self.clock.primary_term
            || clock.seq_no < self.clock.seq_no
        {
            return Err(invalid());
        }
        self.confirmed = false;
        persist(&self.dir, record, clock)?;
        self.applied = record;
        self.clock = clock;
        self.pending = None;
        self.confirmed = true;
        // The saved position supersedes the record. Reopening removes leftovers.
        let _ = fs::remove_file(self.dir.join(name(record.index)));
        Ok(())
    }

    /// Withdraw a batch the index is known to have rejected before publication.
    pub(crate) fn abort(&mut self, record: Checkpoint) -> io::Result<()> {
        if !self.confirmed || self.pending != Some(record) {
            return Err(invalid());
        }
        self.confirmed = false;
        fs::remove_file(self.dir.join(name(record.index)))?;
        crate::publication::sync(&self.dir)?;
        self.pending = None;
        self.confirmed = true;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;
