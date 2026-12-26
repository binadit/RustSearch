//! Deterministic replicated-log state machine in the style of Raft.
//! It performs no I/O and owns no clock, thread or entropy source.
//! A member can drop an applied prefix of its log. A member that needs
//! dropped entries adopts a snapshot. Membership changes by one member at a
//! time through an entry of the log, and takes effect where it is appended.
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
/// A member that knows no voters cannot tell who voted before the entries
/// it is offered. It starts from a snapshot, which names them.
pub const NEEDS_STATE: u64 = u64::MAX;
/// Refusals in a row before a member counts as rolled back.
const SHORT: u32 = 16;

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
    /// The entries this member needs were dropped. `last` is a committed
    /// position the sender has applied. The transport delivers this message
    /// only together with the sender's state through exactly that position.
    Install {
        term: u64,
        last: Position,
        /// The voting members as of `last`.
        voters: Vec<NodeId>,
    },
    /// `matched` confirms a durable prefix. Otherwise `hint` bounds the retry,
    /// and `NEEDS_STATE` asks for the sender's state instead of entries.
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
    /// The member adopted a snapshot. Make the state machine equal to the
    /// delivered state through this position and replace the durable log by
    /// this base without entries, before sending.
    pub reset: Option<Position>,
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

/// Why a membership change was not appended.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    NotLeader(Option<NodeId>),
    /// An earlier change, or the first entry of this term, is not committed.
    Busy,
    /// Not exactly one member more or less, or the leader would leave.
    Invalid,
}

/// Reads the voting members out of a payload that changes them.
pub type Membership = fn(&[u8]) -> Option<Vec<NodeId>>;

#[derive(Clone, Copy)]
struct Progress {
    peer: NodeId,
    next: u64,
    matched: u64,
    // Refusals in a row by a member whose log ends before what it confirmed.
    short: u32,
}

enum Role {
    Follower,
    Candidate { votes: BTreeSet<NodeId> },
    Leader { peers: Vec<Progress>, idle: u32 },
}

pub struct Node {
    id: NodeId,
    // The voting members other than this one, per the latest entry that
    // names them, committed or not. Otherwise per `base_voters`.
    peers: Vec<NodeId>,
    voter: bool,
    // Never changes its members and hears only them.
    fixed: bool,
    membership: Membership,
    // Voting members as of the base, and the retained entry that last
    // changed them.
    base_voters: BTreeSet<NodeId>,
    changed_at: Option<u64>,
    hard: Hard,
    // Position of the last dropped entry. `log` holds what follows it.
    base: Position,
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
    /// Start a member of a group whose membership never changes.
    pub fn restore(
        id: NodeId,
        members: &[NodeId],
        hard: Hard,
        base: Position,
        log: Vec<Entry>,
        applied: u64,
        seed: u64,
    ) -> Option<Self> {
        if members.len().is_multiple_of(2)
            || !members.contains(&id)
            || hard.vote.is_some_and(|vote| !members.contains(&vote))
        {
            return None;
        }
        let mut node = Self::restore_with(id, members, hard, base, log, applied, seed, |_| None)?;
        node.fixed = true;
        Some(node)
    }

    /// Start a member from durable state. `base` is the position of the
    /// last dropped entry and `log` what follows it. `applied` is the last
    /// index its state machine has durably applied. `seed` varies election
    /// waits and should differ between members.
    ///
    /// `voters` are the voting members named by the last applied entry that
    /// changed them, or the founding members. A member that is not among
    /// them, such as one that joins with nothing, follows and never starts
    /// an election until an entry or a snapshot names it.
    #[allow(clippy::too_many_arguments)]
    pub fn restore_with(
        id: NodeId,
        voters: &[NodeId],
        hard: Hard,
        base: Position,
        log: Vec<Entry>,
        applied: u64,
        seed: u64,
        membership: Membership,
    ) -> Option<Self> {
        let unique: BTreeSet<_> = voters.iter().copied().collect();
        let mut term = base.term;
        for entry in &log {
            if entry.term < term.max(1) {
                return None;
            }
            term = entry.term;
        }
        if unique.len() != voters.len()
            || voters.len() > MAX_MEMBERS
            || id == 0
            || unique.contains(&0)
            || term > hard.term
            || (base.index == 0) != (base.term == 0)
            || applied < base.index
            || applied - base.index > log.len() as u64
            || hard.vote == Some(0)
        {
            return None;
        }
        let mut node = Self {
            id,
            peers: Vec::new(),
            voter: false,
            fixed: false,
            membership,
            base_voters: unique,
            changed_at: None,
            hard,
            base,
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
        node.recount();
        node.rearm();
        Some(node)
    }

    /// The voting members as this member knows them now.
    pub fn voters(&self) -> Vec<NodeId> {
        let mut voters = self.peers.clone();
        if self.voter {
            voters.push(self.id);
        }
        voters.sort_unstable();
        voters
    }

    /// Index of the retained entry that names the current voters, if any.
    pub fn membership_index(&self) -> Option<u64> {
        self.changed_at
    }

    fn voters_in(&self, index: u64) -> Option<BTreeSet<NodeId>> {
        let offset = index.checked_sub(self.base.index + 1)?;
        let members = (self.membership)(&self.log.get(offset as usize)?.payload)?;
        Some(members.into_iter().collect())
    }

    /// Voting members as of this index, which must not lie below the base.
    fn voters_as_of(&self, index: u64) -> BTreeSet<NodeId> {
        (self.base.index + 1..=index.min(self.last_index()))
            .rev()
            .find_map(|at| self.voters_in(at))
            .unwrap_or_else(|| self.base_voters.clone())
    }

    /// Recompute who votes after the log changed in any way.
    fn recount(&mut self) {
        self.changed_at = (self.base.index + 1..=self.last_index())
            .rev()
            .find(|at| self.voters_in(*at).is_some());
        let voters = match self.changed_at {
            Some(at) => self.voters_in(at).unwrap_or_default(),
            None => self.base_voters.clone(),
        };
        self.voter = voters.contains(&self.id);
        self.peers = voters.into_iter().filter(|peer| *peer != self.id).collect();
    }

    pub fn hard(&self) -> Hard {
        self.hard
    }

    /// Position of the last dropped entry, or zero.
    pub fn base(&self) -> Position {
        self.base
    }

    /// The entries after `base()`.
    pub fn log(&self) -> &[Entry] {
        &self.log
    }

    pub fn last_index(&self) -> u64 {
        self.base.index + self.log.len() as u64
    }

    /// Retained entries after this index. Empty if it lies outside the log.
    pub fn entries_after(&self, index: u64) -> &[Entry] {
        index
            .checked_sub(self.base.index)
            .and_then(|offset| self.log.get(offset as usize..))
            .unwrap_or(&[])
    }

    /// Drop the entries through this applied index. Make the state machine
    /// durable through it first, then store the result with `Store::compact`
    /// before the next call. Returns false if nothing changed.
    pub fn compact(&mut self, through: u64) -> bool {
        let Some(term) = self.term_at(through) else {
            return false;
        };
        if through <= self.base.index || through > self.applied {
            return false;
        }
        // The base remembers who voted where the log now begins.
        self.base_voters = self.voters_as_of(through);
        if self.changed_at.is_some_and(|at| at <= through) {
            self.changed_at = None;
        }
        self.log.drain(..(through - self.base.index) as usize);
        self.base = Position {
            term,
            index: through,
        };
        true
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

    pub fn last(&self) -> Position {
        Position {
            term: self.log.last().map_or(self.base.term, |entry| entry.term),
            index: self.last_index(),
        }
    }

    /// Term of a retained entry or of the base. None outside the log.
    pub fn term_at(&self, index: u64) -> Option<u64> {
        if index == self.base.index {
            return Some(self.base.term);
        }
        let offset = index.checked_sub(self.base.index + 1)?;
        self.log.get(offset as usize).map(|entry| entry.term)
    }

    fn majority(&self) -> usize {
        (self.peers.len() + usize::from(self.voter)) / 2 + 1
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
            let entry = self.log[(self.applied - self.base.index) as usize - 1].clone();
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
            if self.voter {
                self.campaign();
            } else {
                // Only a voting member may ask for votes.
                self.rearm();
            }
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
        let counted = votes
            .iter()
            .filter(|vote| **vote == self.id || self.peers.contains(vote))
            .count();
        if !self.voter || counted < self.majority() {
            return;
        }
        let next = self.last_index() + 1;
        self.role = Role::Leader {
            peers: self
                .peers
                .iter()
                .map(|&peer| Progress {
                    peer,
                    next,
                    matched: 0,
                    short: 0,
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
        let previous = progress.next.saturating_sub(1);
        if progress.next == 0 || previous < self.base.index {
            // What this member needs is gone. Offer the applied state.
            return Message::Install {
                term: self.hard.term,
                last: Position {
                    term: self.term_at(self.applied).unwrap_or(self.base.term),
                    index: self.applied,
                },
                voters: self.voters_as_of(self.applied).into_iter().collect(),
            };
        }
        let start = (previous - self.base.index) as usize;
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
            if matches!(message, Message::Install { .. }) {
                // The state can take long to arrive, and until then nothing
                // else would tell this member that it has a leader. It would
                // ask for votes and depose the leader that is helping it.
                let heartbeat = Message::Append {
                    term: self.hard.term,
                    previous: self.base,
                    entries: Vec::new(),
                    commit: self.commit,
                };
                self.ready.messages.push((progress.peer, heartbeat));
            }
            self.ready.messages.push((progress.peer, message));
        }
    }

    fn advance(&mut self) {
        let Role::Leader { peers, .. } = &self.role else {
            return;
        };
        let mut matched: Vec<u64> = peers.iter().map(|progress| progress.matched).collect();
        if self.voter {
            matched.push(self.last_index());
        }
        matched.sort_unstable_by(|a, b| b.cmp(a));
        let Some(&agreed) = matched.get(self.majority() - 1) else {
            return;
        };
        // Counting replicas commits only an entry of the current term.
        if agreed > self.commit && self.term_at(agreed) == Some(self.hard.term) {
            self.commit = agreed;
        }
    }

    /// Offer one non-empty payload. The returned position is committed only
    /// when `Ready::committed` later reports that index with that term.
    /// A different term at that index means this payload was lost.
    /// A payload that names voting members is refused here. Use `reconfigure`.
    pub fn propose(&mut self, payload: Vec<u8>) -> Result<(Position, Ready), NotLeader> {
        if !self.is_leader() || payload.is_empty() || (self.membership)(&payload).is_some() {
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

    /// Offer a payload that adds or removes exactly one voting member. It
    /// takes effect here at once and elsewhere where it is appended. The
    /// leader itself stays. One change must be committed before the next,
    /// and so must an entry of the leader's own term.
    pub fn reconfigure(&mut self, payload: Vec<u8>) -> Result<(Position, Ready), Refused> {
        if !self.is_leader() {
            return Err(Refused::NotLeader(
                self.leader.filter(|leader| *leader != self.id),
            ));
        }
        let Some(wanted) = (self.membership)(&payload) else {
            return Err(Refused::Invalid);
        };
        let wanted: BTreeSet<NodeId> = wanted.into_iter().collect();
        let current: BTreeSet<NodeId> = self.voters().into_iter().collect();
        if wanted.symmetric_difference(&current).count() != 1
            || !wanted.contains(&self.id)
            || wanted.contains(&0)
            || wanted.len() > MAX_MEMBERS
        {
            return Err(Refused::Invalid);
        }
        if self.changed_at.is_some_and(|at| at > self.commit)
            || self.term_at(self.commit) != Some(self.hard.term)
        {
            return Err(Refused::Busy);
        }
        self.log.push(Entry {
            term: self.hard.term,
            payload,
        });
        let position = self.last();
        self.touch_log(position.index);
        self.recount();
        let Role::Leader { peers, .. } = &mut self.role else {
            return Err(Refused::NotLeader(None));
        };
        peers.retain(|progress| self.peers.contains(&progress.peer));
        for &peer in &self.peers {
            if !peers.iter().any(|progress| progress.peer == peer) {
                peers.push(Progress {
                    peer,
                    next: position.index,
                    matched: 0,
                    short: 0,
                });
            }
        }
        self.broadcast();
        self.advance();
        Ok((position, self.finish()))
    }

    /// Members that miss entries they confirmed to this leader, as happens
    /// when a directory is put back from an older copy. Only the leader that
    /// heard the confirmation can tell.
    pub fn rolled_back(&self) -> Vec<NodeId> {
        match &self.role {
            Role::Leader { peers, .. } => peers
                .iter()
                .filter(|progress| progress.short >= SHORT)
                .map(|progress| progress.peer)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Handle one message from another member of the group.
    pub fn step(&mut self, from: NodeId, message: Message) -> Ready {
        if from == self.id || from == 0 || (self.fixed && !self.peers.contains(&from)) {
            return Ready::default();
        }
        // A member that was removed, or added by an entry that was later
        // overwritten, may never learn it and keeps asking for votes. Such a
        // request must not raise the term and depose a working leader. One
        // from a real new member is heard once the leader goes quiet.
        if let Message::RequestVote { last, .. } = &message
            && !self.peers.contains(&from)
            && !(self.peers.is_empty() && !self.voter)
        {
            let named = self.changed_at.unwrap_or(self.base.index);
            let position = Position {
                term: self.term_at(named).unwrap_or(self.base.term),
                index: named,
            };
            let led = self.is_leader() || (self.leader.is_some() && self.elapsed < ELECTION_TICKS);
            if *last < position || led {
                return Ready::default();
            }
        }
        let term = match &message {
            Message::RequestVote { term, .. }
            | Message::Vote { term, .. }
            | Message::Append { term, .. }
            | Message::Install { term, .. }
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
                    && self.peers.contains(&from)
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
            Message::Install { last, voters, .. } => self.install(from, term, last, voters),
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
        if self.peers.is_empty() && !self.voter {
            self.ready.messages.push((from, refuse(NEEDS_STATE)));
            return;
        }
        // Entries at or below the base are committed and equal everywhere.
        let (previous, mut entries) = (previous, entries);
        let previous = if previous.index < self.base.index {
            let skip = (self.base.index - previous.index) as usize;
            if entries.len() < skip {
                let matched = Some(previous.index + entries.len() as u64);
                self.ready.messages.push((
                    from,
                    Message::Appended {
                        term: current,
                        matched,
                        hint: 0,
                    },
                ));
                return;
            }
            entries.drain(..skip);
            self.base
        } else {
            previous
        };
        if self.term_at(previous.index) != Some(previous.term) {
            let hint = self.last_index().min(previous.index.saturating_sub(1));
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
                    self.log.truncate((index - self.base.index) as usize - 1);
                }
                None => (),
            }
            self.log.push(entry);
            self.touch_log(index);
        }
        if self.ready.log_from.is_some() {
            self.recount();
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

    /// Adopt the sender's applied state unless this log already holds it.
    fn install(&mut self, from: NodeId, term: u64, last: Position, voters: Vec<NodeId>) {
        let current = self.hard.term;
        let reply = |ready: &mut Ready, matched| {
            ready.messages.push((
                from,
                Message::Appended {
                    term: current,
                    matched,
                    hint: 0,
                },
            ));
        };
        let unique: BTreeSet<NodeId> = voters.iter().copied().collect();
        if term < current
            || self.is_leader()
            || last.term == 0
            || last.term > term
            || unique.is_empty()
            || unique.len() != voters.len()
            || unique.len() > MAX_MEMBERS
            || unique.contains(&0)
        {
            reply(&mut self.ready, None);
            return;
        }
        self.role = Role::Follower;
        self.leader = Some(from);
        self.rearm();
        if last.index <= self.commit {
            // Committed entries are equal everywhere. Nothing to adopt.
            reply(&mut self.ready, Some(self.commit));
            return;
        }
        if self.term_at(last.index) == Some(last.term) {
            // The same entry here means the same prefix, and it is committed.
            self.commit = last.index;
            reply(&mut self.ready, Some(last.index));
            return;
        }
        self.log.clear();
        self.base = last;
        self.base_voters = unique;
        self.recount();
        self.commit = last.index;
        self.applied = last.index;
        self.ready.log_from = None;
        self.ready.reset = Some(last);
        reply(&mut self.ready, Some(last.index));
    }

    fn acknowledge(&mut self, from: NodeId, matched: Option<u64>, hint: u64) {
        let last = self.last_index();
        let Role::Leader { peers, .. } = &mut self.role else {
            return;
        };
        let Some(progress) = peers.iter_mut().find(|progress| progress.peer == from) else {
            return;
        };
        let behind = match matched {
            Some(index) if index <= last => {
                progress.matched = progress.matched.max(index);
                progress.short = 0;
                progress.next = progress.next.max(index + 1);
                progress.next <= last
            }
            Some(_) => return,
            None if hint == NEEDS_STATE || progress.next == 0 => {
                // Offer the applied state until the member confirms it.
                progress.next = 0;
                true
            }
            None => {
                let retry = (progress.next - 1).min(hint + 1);
                progress.next = retry.max(progress.matched + 1);
                // A late refusal from before the confirmation looks the
                // same once, but not many times in a row.
                if hint < progress.matched {
                    progress.short = progress.short.saturating_add(1);
                }
                // From then on only heartbeats ask again.
                progress.short < SHORT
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
