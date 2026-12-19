//! Deterministic replicated-log state machine in the style of Raft.
//! It performs no I/O and owns no clock, thread or entropy source.
//! No server mode uses it yet. Membership is fixed for the life of a group.
//!
//! The caller drives it with `tick`, `step` and `propose` and must make the
//! reported hard state and log durable before sending any returned message.
use std::collections::BTreeSet;

pub type NodeId = u8;

/// Ticks without a valid leader message before a member starts an election.
/// Each wait is drawn from this value up to twice this value.
pub const ELECTION_TICKS: u32 = 10;
pub const HEARTBEAT_TICKS: u32 = 2;
/// Largest group. A majority of five tolerates two unreachable members.
pub const MAX_MEMBERS: usize = 7;
// Tests split catch-up into small batches, where a follower confirms a
// prefix of earlier terms without the entry of the current term.
const MAX_BATCH: usize = if cfg!(test) { 2 } else { 64 };
const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;

/// An empty payload is the marker a new leader commits to learn its prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub term: u64,
    pub payload: Vec<u8>,
}

/// Ordered by term first, as required when comparing log tails.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    pub term: u64,
    pub index: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hard {
    pub term: u64,
    pub vote: Option<NodeId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    RequestVote {
        term: u64,
        last: Position,
    },
    Vote {
        term: u64,
        granted: bool,
    },
    Append {
        term: u64,
        previous: Position,
        entries: Vec<Entry>,
        commit: u64,
    },
    /// `matched` confirms a durable prefix. Otherwise `hint` bounds the retry.
    Appended {
        term: u64,
        matched: Option<u64>,
        hint: u64,
    },
}

/// Everything one call asks of its caller, in the order it must happen.
#[derive(Debug, Default)]
pub struct Ready {
    /// Persist `hard()` before sending.
    pub hard_changed: bool,
    /// Replace durable entries from this index on with `log()` before sending.
    pub log_from: Option<u64>,
    pub messages: Vec<(NodeId, Message)>,
    /// Newly committed entries in index order. Apply each exactly once.
    pub committed: Vec<(u64, Entry)>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NotLeader {
    /// Last member this one accepted entries from in the current term.
    pub leader: Option<NodeId>,
}

#[derive(Clone, Copy)]
struct Progress {
    peer: NodeId,
    next: u64,
    matched: u64,
}

enum Role {
    Follower,
    Candidate { votes: BTreeSet<NodeId> },
    Leader { peers: Vec<Progress>, idle: u32 },
}

pub struct Node {
    id: NodeId,
    peers: Vec<NodeId>,
    hard: Hard,
    log: Vec<Entry>,
    commit: u64,
    applied: u64,
    role: Role,
    leader: Option<NodeId>,
    elapsed: u32,
    timeout: u32,
    random: u64,
    ready: Ready,
}

impl Node {
    /// Start a member from durable state. `applied` is the last index its
    /// state machine has durably applied. `seed` varies election waits and
    /// should differ between members.
    pub fn restore(
        id: NodeId,
        members: &[NodeId],
        hard: Hard,
        log: Vec<Entry>,
        applied: u64,
        seed: u64,
    ) -> Option<Self> {
        let unique: BTreeSet<_> = members.iter().copied().collect();
        let mut term = 0;
        for entry in &log {
            if entry.term < term.max(1) {
                return None;
            }
            term = entry.term;
        }
        if unique.len() != members.len()
            || members.len() > MAX_MEMBERS
            || members.len().is_multiple_of(2)
            || !unique.contains(&id)
            || unique.contains(&0)
            || term > hard.term
            || applied > log.len() as u64
            || hard.vote.is_some_and(|vote| !unique.contains(&vote))
        {
            return None;
        }
        let mut node = Self {
            id,
            peers: unique.into_iter().filter(|peer| *peer != id).collect(),
            hard,
            log,
            commit: applied,
            applied,
            role: Role::Follower,
            leader: None,
            elapsed: 0,
            timeout: 0,
            random: seed ^ 0x9e37_79b9_7f4a_7c15 ^ (u64::from(id) << 56),
            ready: Ready::default(),
        };
        node.rearm();
        Some(node)
    }

    pub fn hard(&self) -> Hard {
        self.hard
    }

    pub fn log(&self) -> &[Entry] {
        &self.log
    }

    pub fn commit(&self) -> u64 {
        self.commit
    }

    /// The member whose entries this one last accepted in the current term.
    pub fn leader(&self) -> Option<NodeId> {
        self.leader
    }

    pub fn is_leader(&self) -> bool {
        matches!(self.role, Role::Leader { .. })
    }

    fn last(&self) -> Position {
        Position {
            term: self.log.last().map_or(0, |entry| entry.term),
            index: self.log.len() as u64,
        }
    }

    fn term_at(&self, index: u64) -> Option<u64> {
        match index {
            0 => Some(0),
            _ => self.log.get(index as usize - 1).map(|entry| entry.term),
        }
    }

    fn majority(&self) -> usize {
        self.peers.len().div_ceil(2) + 1
    }

    fn rearm(&mut self) {
        // xorshift64*. Quality matters little, distinct waits matter.
        self.random ^= self.random >> 12;
        self.random ^= self.random << 25;
        self.random ^= self.random >> 27;
        let draw = self.random.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33;
        self.timeout = ELECTION_TICKS + (draw % u64::from(ELECTION_TICKS)) as u32;
        self.elapsed = 0;
    }

    fn touch_log(&mut self, index: u64) {
        self.ready.log_from = Some(self.ready.log_from.map_or(index, |from| from.min(index)));
    }

    fn observe(&mut self, term: u64) {
        if term > self.hard.term {
            self.hard = Hard { term, vote: None };
            self.ready.hard_changed = true;
            self.role = Role::Follower;
            self.leader = None;
        }
    }

    fn finish(&mut self) -> Ready {
        while self.applied < self.commit {
            self.applied += 1;
            let entry = self.log[self.applied as usize - 1].clone();
            self.ready.committed.push((self.applied, entry));
        }
        std::mem::take(&mut self.ready)
    }

    /// Advance the caller's logical clock by one unit.
    pub fn tick(&mut self) -> Ready {
        self.elapsed = self.elapsed.saturating_add(1);
        if let Role::Leader { idle, .. } = &mut self.role {
            *idle = idle.saturating_add(1);
            if *idle >= HEARTBEAT_TICKS {
                self.broadcast();
            }
        } else if self.elapsed >= self.timeout {
            self.campaign();
        }
        self.finish()
    }

    fn campaign(&mut self) {
        let Some(term) = self.hard.term.checked_add(1) else {
            return;
        };
        self.hard = Hard {
            term,
            vote: Some(self.id),
        };
        self.ready.hard_changed = true;
        self.leader = None;
        self.role = Role::Candidate {
            votes: BTreeSet::from([self.id]),
        };
        self.rearm();
        let last = self.last();
        for &peer in &self.peers {
            self.ready
                .messages
                .push((peer, Message::RequestVote { term, last }));
        }
        self.promote_on_majority();
    }

    fn promote_on_majority(&mut self) {
        let Role::Candidate { votes } = &self.role else {
            return;
        };
        if votes.len() < self.majority() {
            return;
        }
        let next = self.log.len() as u64 + 1;
        self.role = Role::Leader {
            peers: self
                .peers
                .iter()
                .map(|&peer| Progress {
                    peer,
                    next,
                    matched: 0,
                })
                .collect(),
            idle: 0,
        };
        self.leader = Some(self.id);
        // Entries of earlier terms commit only beneath one of this term.
        self.log.push(Entry {
            term: self.hard.term,
            payload: Vec::new(),
        });
        self.touch_log(next);
        self.broadcast();
        self.advance();
    }

    fn append_for(&self, progress: Progress) -> Message {
        let previous = progress.next - 1;
        let start = previous as usize;
        let mut end = self.log.len().min(start + MAX_BATCH);
        // Keep one message within the transport frame. Always send one entry.
        let mut bytes = 0;
        for (offset, entry) in self.log[start..end].iter().enumerate() {
            bytes += entry.payload.len();
            if bytes > MAX_BATCH_BYTES && offset > 0 {
                end = start + offset;
                break;
            }
        }
        Message::Append {
            term: self.hard.term,
            previous: Position {
                term: self.term_at(previous).unwrap_or(0),
                index: previous,
            },
            entries: self.log[start..end].to_vec(),
            commit: self.commit,
        }
    }

    fn broadcast(&mut self) {
        let Role::Leader { peers, idle } = &mut self.role else {
            return;
        };
        *idle = 0;
        let targets = peers.clone();
        for progress in targets {
            let message = self.append_for(progress);
            self.ready.messages.push((progress.peer, message));
        }
    }

    fn advance(&mut self) {
        let Role::Leader { peers, .. } = &self.role else {
            return;
        };
        let mut matched: Vec<u64> = peers.iter().map(|progress| progress.matched).collect();
        matched.push(self.log.len() as u64);
        matched.sort_unstable_by(|a, b| b.cmp(a));
        let agreed = matched[self.majority() - 1];
        // Counting replicas commits only an entry of the current term.
        if agreed > self.commit && self.term_at(agreed) == Some(self.hard.term) {
            self.commit = agreed;
        }
    }

    /// Offer one non-empty payload. The returned position is committed only
    /// when `Ready::committed` later reports that index with that term.
    /// A different term at that index means this payload was lost.
    pub fn propose(&mut self, payload: Vec<u8>) -> Result<(Position, Ready), NotLeader> {
        if !self.is_leader() || payload.is_empty() {
            return Err(NotLeader {
                leader: self.leader.filter(|leader| *leader != self.id),
            });
        }
        self.log.push(Entry {
            term: self.hard.term,
            payload,
        });
        let position = self.last();
        self.touch_log(position.index);
        self.broadcast();
        self.advance();
        Ok((position, self.finish()))
    }

    /// Handle one message from a member. Others are ignored.
    pub fn step(&mut self, from: NodeId, message: Message) -> Ready {
        if !self.peers.contains(&from) {
            return Ready::default();
        }
        let term = match &message {
            Message::RequestVote { term, .. }
            | Message::Vote { term, .. }
            | Message::Append { term, .. }
            | Message::Appended { term, .. } => *term,
        };
        self.observe(term);
        let current = self.hard.term;
        match message {
            Message::RequestVote { last, .. } => {
                let granted = term == current
                    && self.hard.vote.is_none_or(|vote| vote == from)
                    && last >= self.last();
                if granted {
                    if self.hard.vote.is_none() {
                        self.hard.vote = Some(from);
                        self.ready.hard_changed = true;
                    }
                    self.rearm();
                }
                let reply = Message::Vote {
                    term: current,
                    granted,
                };
                self.ready.messages.push((from, reply));
            }
            Message::Vote { granted, .. } => {
                if let Role::Candidate { votes } = &mut self.role
                    && term == current
                    && granted
                {
                    votes.insert(from);
                    self.promote_on_majority();
                }
            }
            Message::Append {
                previous,
                entries,
                commit,
                ..
            } => self.accept(from, term, previous, entries, commit),
            Message::Appended { matched, hint, .. } => {
                if term == current {
                    self.acknowledge(from, matched, hint);
                }
            }
        }
        self.finish()
    }

    fn accept(
        &mut self,
        from: NodeId,
        term: u64,
        previous: Position,
        entries: Vec<Entry>,
        commit: u64,
    ) {
        let current = self.hard.term;
        let refuse = |hint| Message::Appended {
            term: current,
            matched: None,
            hint,
        };
        // Two leaders cannot share a term. Never yield to a same-term claim.
        if term < current || self.is_leader() {
            self.ready.messages.push((from, refuse(0)));
            return;
        }
        self.role = Role::Follower;
        self.leader = Some(from);
        self.rearm();
        if self.term_at(previous.index) != Some(previous.term) {
            let hint = (self.log.len() as u64).min(previous.index.saturating_sub(1));
            self.ready.messages.push((from, refuse(hint)));
            return;
        }
        let matched = previous.index + entries.len() as u64;
        for (offset, entry) in entries.into_iter().enumerate() {
            let index = previous.index + 1 + offset as u64;
            // Terms never decrease along a log and never exceed the sender's.
            if entry.term > term || entry.term < self.term_at(index - 1).unwrap_or(0).max(1) {
                self.ready.messages.push((from, refuse(index - 1)));
                return;
            }
            match self.term_at(index) {
                Some(existing) if existing == entry.term => continue,
                Some(_) => {
                    if index <= self.commit {
                        // A committed entry never changes. Drop the claim.
                        self.ready.messages.push((from, refuse(self.commit)));
                        return;
                    }
                    self.log.truncate(index as usize - 1);
                }
                None => (),
            }
            self.log.push(entry);
            self.touch_log(index);
        }
        self.commit = self.commit.max(commit.min(matched));
        self.ready.messages.push((
            from,
            Message::Appended {
                term: current,
                matched: Some(matched),
                hint: 0,
            },
        ));
    }

    fn acknowledge(&mut self, from: NodeId, matched: Option<u64>, hint: u64) {
        let last = self.log.len() as u64;
        let Role::Leader { peers, .. } = &mut self.role else {
            return;
        };
        let Some(progress) = peers.iter_mut().find(|progress| progress.peer == from) else {
            return;
        };
        let behind = match matched {
            Some(index) if index <= last => {
                progress.matched = progress.matched.max(index);
                progress.next = progress.next.max(index + 1);
                progress.next <= last
            }
            Some(_) => return,
            None => {
                let retry = (progress.next - 1).min(hint + 1);
                progress.next = retry.max(progress.matched + 1);
                true
            }
        };
        let progress = *progress;
        self.advance();
        if behind {
            let message = self.append_for(progress);
            self.ready.messages.push((from, message));
        }
    }
}

#[cfg(unix)]
pub mod store;

#[cfg(test)]
mod tests;
