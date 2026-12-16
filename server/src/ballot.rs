//! Local three-voter model. No network, replicated log, leases or write authority.
//! Each voter owns a trusted private directory on a local Unix filesystem.
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const FILE: &str = "vote.v1";
const LENGTH: usize = 34;
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid voter state")
}

fn member(id: u8) -> io::Result<()> {
    if !(1..=3).contains(&id) {
        return Err(invalid());
    }
    Ok(())
}

/// Last durable log entry in a synthetic election. Empty is (0, 0).
/// The derived ordering intentionally compares the term before the index.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LogPosition {
    term: u64,
    index: u64,
}

impl LogPosition {
    pub fn new(term: u64, index: u64) -> io::Result<Self> {
        if (term == 0) != (index == 0) {
            return Err(invalid());
        }
        Ok(Self { term, index })
    }
}

/// The directory must already exist and stay at the same path for the handle's lifetime.
pub struct Voter {
    dir: PathBuf,
    _lock: File,
    group: [u8; 16],
    id: u8,
    term: u64,
    candidate: u8,
    confirmed: bool,
}

impl Voter {
    fn lock(path: &Path, group: [u8; 16], id: u8) -> io::Result<Self> {
        member(id)?;
        if group == [0; 16] || !path.symlink_metadata()?.is_dir() {
            return Err(invalid());
        }
        let dir = path.canonicalize()?;
        let lock = File::open(&dir)?;
        lock.try_lock().map_err(io::Error::from)?;
        Ok(Self {
            dir,
            _lock: lock,
            group,
            id,
            term: 0,
            candidate: 0,
            confirmed: false,
        })
    }

    /// Bootstrap only. Never initialize a missing or lost member during recovery.
    pub fn initialize(path: &Path, group: [u8; 16], id: u8) -> io::Result<Self> {
        let mut node = Self::lock(path, group, id)?;
        if node.dir.read_dir()?.next().is_some() {
            return Err(invalid());
        }
        node.persist(true)?;
        Ok(node)
    }

    /// Reopen existing state only, verifying the pinned group and voter ID.
    pub fn open(path: &Path, group: [u8; 16], id: u8) -> io::Result<Self> {
        let mut node = Self::lock(path, group, id)?;
        let file = node.dir.join(FILE);
        let meta = file.symlink_metadata()?;
        if !meta.is_file() || meta.len() != LENGTH as u64 {
            return Err(invalid());
        }
        let mut bytes = [0; LENGTH];
        File::open(file)?.read_exact(&mut bytes)?;
        node.term = u64::from_be_bytes(bytes[21..29].try_into().map_err(|_| invalid())?);
        node.candidate = bytes[29];
        if node.term > 0 && node.candidate != 0 {
            member(node.candidate)?;
        } else if node.candidate != 0 {
            return Err(invalid());
        }
        if bytes != node.encode() {
            return Err(invalid());
        }
        crate::publication::sync(&node.dir)?;
        node.confirmed = true;
        Ok(node)
    }

    fn encode(&self) -> [u8; LENGTH] {
        let mut bytes = [0; LENGTH];
        bytes[..4].copy_from_slice(b"RSV1");
        bytes[4..20].copy_from_slice(&self.group);
        bytes[20] = self.id;
        bytes[21..29].copy_from_slice(&self.term.to_be_bytes());
        bytes[29] = self.candidate;
        let checksum = crc32fast::hash(&bytes[..30]);
        bytes[30..].copy_from_slice(&checksum.to_be_bytes());
        bytes
    }

    fn persist(&mut self, initial: bool) -> io::Result<()> {
        self.confirmed = false;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
        tmp.write_all(&self.encode())?;
        tmp.as_file().sync_all()?;
        let path = self.dir.join(FILE);
        if initial {
            tmp.persist_noclobber(path)?;
        } else {
            tmp.persist(path)?;
        }
        crate::publication::sync(&self.dir)?;
        self.confirmed = true;
        Ok(())
    }

    /// Record a newer term without granting its sender a vote.
    pub fn observe(&mut self, term: u64) -> io::Result<()> {
        if !self.confirmed || term == 0 {
            return Err(invalid());
        }
        if term > self.term {
            self.term = term;
            self.candidate = 0;
            self.persist(false)?;
        }
        Ok(())
    }

    /// The caller must supply trusted tail positions while its local log is stable.
    /// A valid newer election term is durable even when the candidate falls behind.
    pub fn request_vote(
        &mut self,
        term: u64,
        candidate: u8,
        local: LogPosition,
        proposed: LogPosition,
    ) -> io::Result<bool> {
        member(candidate)?;
        if !self.confirmed || term == 0 || local.term > self.term || proposed.term >= term {
            return Err(invalid());
        }
        if term < self.term {
            return Ok(false);
        }
        if proposed < local {
            self.observe(term)?;
            return Ok(false);
        }
        self.vote(term, candidate)
    }

    /// This primitive checks only the choice. Use request_vote for log eligibility.
    /// Candidates are fixed members 1 through 3. Any storage error requires reopening.
    pub fn vote(&mut self, term: u64, candidate: u8) -> io::Result<bool> {
        member(candidate)?;
        if !self.confirmed || term == 0 {
            return Err(invalid());
        }
        if term < self.term || (term == self.term && self.candidate != 0) {
            return Ok(term == self.term && candidate == self.candidate);
        }
        self.term = term;
        self.candidate = candidate;
        self.persist(false)?;
        Ok(true)
    }
}

/// Check the currently reachable handles. Never cache the result as a lease.
pub fn majority(
    group: [u8; 16],
    term: u64,
    candidate: u8,
    reachable: &[&Voter],
) -> io::Result<bool> {
    member(candidate)?;
    if group == [0; 16] || term == 0 || reachable.len() > 3 {
        return Err(invalid());
    }
    let mut seen = [false; 3];
    let mut votes = 0;
    let mut newer = false;
    for node in reachable {
        let slot = usize::from(node.id - 1);
        if seen[slot] || !node.confirmed || node.group != group {
            return Err(invalid());
        }
        seen[slot] = true;
        newer |= node.term > term;
        if node.term == term && node.candidate == candidate {
            votes += 1;
        }
    }
    Ok(!newer && votes >= 2)
}

/// Observe agreement across a trusted, fixed local assignment of voters to journals.
/// All supplied pairs must agree, including the candidate. Never authorizes writes.
pub fn matching_majority(
    group: [u8; 16],
    term: u64,
    candidate: u8,
    pairs: &[(&Voter, &crate::journal::Journal)],
) -> io::Result<bool> {
    if pairs.len() > 3 {
        return Err(invalid());
    }
    let voters: Vec<_> = pairs.iter().map(|(v, _)| *v).collect();
    let mut agrees = majority(group, term, candidate, &voters)?;
    for (i, &(voter, journal)) in pairs.iter().enumerate() {
        if pairs[..i]
            .iter()
            .any(|(_, seen)| std::ptr::eq(*seen, journal))
        {
            return Err(invalid());
        }
        agrees &= journal.matches(pairs[0].1, group, term)?;
        agrees &= voter.term == term && voter.candidate == candidate;
    }
    Ok(agrees && voters.iter().any(|v| v.id == candidate))
}

#[cfg(test)]
mod tests;
