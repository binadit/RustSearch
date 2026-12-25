use super::*;
use std::collections::{BTreeMap, VecDeque};

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }
}

/// What survives losing a process: only what `Ready` said to persist.
#[derive(Clone, Default)]
struct Disk {
    hard: Hard,
    base: Position,
    log: Vec<Entry>,
    applied: u64,
    // The voting members named by the last applied change, or the founders.
    voters: Vec<NodeId>,
}

/// A payload of this form changes the voting members.
fn membership(payload: &[u8]) -> Option<Vec<NodeId>> {
    payload.strip_prefix(b"members:").map(<[u8]>::to_vec)
}

fn members(voters: &[NodeId]) -> Vec<u8> {
    [b"members:", voters].concat()
}

impl Default for Position {
    fn default() -> Self {
        ZERO
    }
}

const ZERO: Position = Position { term: 0, index: 0 };

struct Cluster {
    // Every member that was ever started, voting or not.
    members: Vec<NodeId>,
    founders: Vec<NodeId>,
    changes: u64,
    joined: u64,
    nodes: Vec<Node>,
    disks: Vec<Disk>,
    wire: VecDeque<(NodeId, NodeId, Message)>,
    cut: BTreeSet<(NodeId, NodeId)>,
    random: Random,
    // Safety evidence gathered across every member and restart.
    leaders: BTreeMap<u64, NodeId>,
    canon: Vec<Entry>,
    offered: BTreeMap<Position, Vec<u8>>,
    acknowledged: BTreeSet<Vec<u8>>,
    serial: u64,
    restarts: u64,
    compactions: u64,
    resets: u64,
    // Optional real storage, checked against the model at every restart.
    #[cfg(unix)]
    stores: Vec<(tempfile::TempDir, Option<store::Store>)>,
}

#[cfg(unix)]
const GROUP: [u8; 16] = [4; 16];

impl Cluster {
    fn new(size: u8, seed: u64) -> Self {
        let members: Vec<NodeId> = (1..=size).collect();
        let nodes = members
            .iter()
            .map(|&id| {
                Node::restore_with(
                    id,
                    &members,
                    Hard::default(),
                    ZERO,
                    Vec::new(),
                    0,
                    seed,
                    membership,
                )
                .unwrap()
            })
            .collect();
        Self {
            disks: vec![
                Disk {
                    voters: members.clone(),
                    ..Disk::default()
                };
                members.len()
            ],
            founders: members.clone(),
            changes: 0,
            joined: 0,
            members,
            nodes,
            wire: VecDeque::new(),
            cut: BTreeSet::new(),
            random: Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1),
            leaders: BTreeMap::new(),
            canon: Vec::new(),
            offered: BTreeMap::new(),
            acknowledged: BTreeSet::new(),
            serial: 0,
            restarts: 0,
            compactions: 0,
            resets: 0,
            #[cfg(unix)]
            stores: Vec::new(),
        }
    }

    #[cfg(unix)]
    fn on_disk(size: u8, seed: u64) -> Self {
        let mut cluster = Self::new(size, seed);
        cluster.stores = (1..=size)
            .map(|id| {
                let dir = tempfile::tempdir().unwrap();
                let store = store::Store::initialize(dir.path(), GROUP, id).unwrap();
                (dir, Some(store))
            })
            .collect();
        cluster
    }

    fn slot(id: NodeId) -> usize {
        usize::from(id - 1)
    }

    fn absorb(&mut self, id: NodeId, ready: Ready) {
        let at = Self::slot(id);
        let node = &self.nodes[at];
        // Persist first, exactly as the contract demands.
        if ready.hard_changed {
            assert!(node.hard().term >= self.disks[at].hard.term);
            self.disks[at].hard = node.hard();
        }
        if let Some(last) = ready.reset {
            // The state a member adopts must be a committed prefix it lacks.
            assert!(last.index > self.disks[at].applied, "member {id} went back");
            assert_eq!(
                self.canon.get(last.index as usize - 1).map(|e| e.term),
                Some(last.term),
                "member {id} adopted state that was never committed"
            );
            self.disks[at].base = last;
            self.disks[at].log.clear();
            self.disks[at].applied = last.index;
            // The adopted state names the voters of exactly that position.
            assert_eq!(node.voters(), self.voters_as_of(last.index));
            self.disks[at].voters = node.voters();
            self.resets += 1;
        }
        if let Some(from) = ready.log_from {
            assert!(
                from > self.disks[at].applied,
                "member {id} rewrote an applied entry"
            );
            let keep = (from - self.disks[at].base.index) as usize - 1;
            self.disks[at].log.truncate(keep);
            self.disks[at].log.extend_from_slice(&node.log()[keep..]);
        }
        #[cfg(unix)]
        if let Some((_, store)) = self.stores.get_mut(at) {
            store.as_mut().unwrap().persist(node, &ready).unwrap();
        }
        assert_eq!(
            (self.disks[at].base, &self.disks[at].log[..]),
            (node.base(), node.log()),
            "member {id} hid a log change"
        );
        assert_eq!(
            self.disks[at].hard,
            node.hard(),
            "member {id} hid a term or vote"
        );
        if node.is_leader() {
            let term = node.hard().term;
            assert_eq!(
                *self.leaders.entry(term).or_insert(id),
                id,
                "two leaders in term {term}"
            );
        }
        // Messages leave before the entries of the same call are applied.
        let sent_at = self.disks[at].applied;
        for (index, entry) in ready.committed {
            assert_eq!(
                index,
                self.disks[at].applied + 1,
                "member {id} skipped an entry"
            );
            self.disks[at].applied = index;
            if let Some(voters) = membership(&entry.payload) {
                self.disks[at].voters = voters;
            }
            match self.canon.get(index as usize - 1) {
                Some(known) => assert_eq!(known, &entry, "members disagree at index {index}"),
                None => {
                    assert_eq!(index as usize, self.canon.len() + 1);
                    self.canon.push(entry.clone());
                }
            }
            let position = Position {
                term: entry.term,
                index,
            };
            // A client is told success only for its own term at that index.
            if let Some(payload) = self.offered.get(&position) {
                assert_eq!(payload, &entry.payload);
                self.acknowledged.insert(payload.clone());
            }
        }
        for (to, message) in ready.messages {
            if let Message::Install { last, voters, .. } = &message {
                // The transport ships the sender's own applied state.
                assert_eq!(last.index, sent_at);
                assert_eq!(self.canon[last.index as usize - 1].term, last.term);
                assert_eq!(voters, &self.voters_as_of(last.index));
            }
            self.wire.push_back((id, to, message));
        }
    }

    /// The voting members after the committed entry at this index.
    fn voters_as_of(&self, index: u64) -> Vec<NodeId> {
        let mut voters = self.canon[..index as usize]
            .iter()
            .rev()
            .find_map(|entry| membership(&entry.payload))
            .unwrap_or_else(|| self.founders.clone());
        voters.sort_unstable();
        voters
    }

    /// Start a member that knows nothing, not even who votes.
    fn join(&mut self) -> NodeId {
        let id = self.members.len() as NodeId + 1;
        let seed = self.random.next();
        self.nodes.push(
            Node::restore_with(
                id,
                &[],
                Hard::default(),
                ZERO,
                Vec::new(),
                0,
                seed,
                membership,
            )
            .unwrap(),
        );
        self.disks.push(Disk::default());
        self.members.push(id);
        self.joined += 1;
        id
    }

    /// Ask this member to add a new member or to remove another one.
    fn reconfigure(&mut self, id: NodeId) {
        let at = Self::slot(id);
        let mut voters = self.nodes[at].voters();
        let others: Vec<NodeId> = voters.iter().copied().filter(|v| *v != id).collect();
        let grow = voters.len() < 3 || (voters.len() < 5 && self.random.below(2) == 0);
        if grow && self.members.len() < 24 {
            // The identity is new. A removed member never returns.
            voters.push(self.members.len() as NodeId + 1);
        } else if !others.is_empty() && voters.len() > 2 {
            let gone = others[self.random.below(others.len())];
            voters.retain(|v| *v != gone);
        } else {
            return;
        }
        let payload = members(&voters);
        if let Ok((position, ready)) = self.nodes[at].reconfigure(payload.clone()) {
            if voters.contains(&(self.members.len() as NodeId + 1)) {
                self.join();
            }
            self.offered.insert(position, payload);
            self.changes += 1;
            self.absorb(id, ready);
        }
    }

    /// Drop a random applied prefix, as after a state machine checkpoint.
    fn compact(&mut self, id: NodeId) {
        let at = Self::slot(id);
        let (base, applied) = (self.disks[at].base.index, self.disks[at].applied);
        if applied == base {
            assert!(!self.nodes[at].compact(applied));
            return;
        }
        let through = base + 1 + self.random.below((applied - base) as usize) as u64;
        assert!(!self.nodes[at].compact(applied + 1));
        assert!(self.nodes[at].compact(through));
        let node = &self.nodes[at];
        self.disks[at].log.drain(..(through - base) as usize);
        self.disks[at].base = node.base();
        assert_eq!(node.base().term, self.canon[through as usize - 1].term);
        #[cfg(unix)]
        if let Some((_, store)) = self.stores.get_mut(at) {
            store.as_mut().unwrap().compact(node).unwrap();
        }
        self.compactions += 1;
    }

    fn tick(&mut self, id: NodeId) {
        let ready = self.nodes[Self::slot(id)].tick();
        self.absorb(id, ready);
    }

    fn propose(&mut self, id: NodeId) {
        self.serial += 1;
        let payload = format!("write-{}", self.serial).into_bytes();
        if let Ok((position, ready)) = self.nodes[Self::slot(id)].propose(payload.clone()) {
            assert!(self.offered.insert(position, payload).is_none());
            self.absorb(id, ready);
        }
    }

    fn deliver(&mut self, at: usize) {
        let Some((from, to, message)) = self.wire.remove(at) else {
            return;
        };
        if self.cut.contains(&(from, to)) {
            return;
        }
        let ready = self.nodes[Self::slot(to)].step(from, message);
        self.absorb(to, ready);
    }

    fn drain(&mut self) {
        while !self.wire.is_empty() {
            self.deliver(0);
        }
    }

    /// Let time pass for everybody with every message delivered.
    fn idle(&mut self, ticks: u32) {
        for _ in 0..ticks {
            for &member in &self.members.clone() {
                self.tick(member);
            }
            self.drain();
        }
    }

    /// Deliver the oldest queued message between two members, if any.
    fn pass(&mut self, a: NodeId, b: NodeId) -> bool {
        let found = self
            .wire
            .iter()
            .position(|(from, to, _)| (*from, *to) == (a, b) || (*from, *to) == (b, a));
        found.map(|at| self.deliver(at)).is_some()
    }

    /// Let only this member time out, and exchange nothing but votes.
    fn elect(&mut self, id: NodeId) {
        for _ in 0..20 * ELECTION_TICKS {
            if self.nodes[Self::slot(id)].is_leader() {
                return;
            }
            self.tick(id);
            while let Some(at) = self.wire.iter().position(|(_, _, message)| {
                matches!(message, Message::RequestVote { .. } | Message::Vote { .. })
            }) {
                self.deliver(at);
            }
        }
        panic!("member {id} was not elected");
    }

    fn restart(&mut self, id: NodeId) {
        let at = Self::slot(id);
        let disk = self.disks[at].clone();
        self.restarts += 1;
        #[cfg(unix)]
        if let Some((dir, store)) = self.stores.get_mut(at) {
            // Release the directory lock before the next owner opens it.
            drop(store.take());
            let (opened, hard, base, log) = store::Store::open(dir.path(), GROUP, id).unwrap();
            assert_eq!(
                (hard, base, &log),
                (disk.hard, disk.base, &disk.log),
                "member {id} storage drifted"
            );
            *store = Some(opened);
        }
        self.nodes[at] = Node::restore_with(
            id,
            &disk.voters,
            disk.hard,
            disk.base,
            disk.log,
            disk.applied,
            self.random.next(),
            membership,
        )
        .unwrap();
    }

    fn isolate(&mut self, group: &[NodeId]) {
        self.cut.clear();
        for &a in &self.members {
            for &b in &self.members {
                if group.contains(&a) != group.contains(&b) {
                    self.cut.insert((a, b));
                }
            }
        }
    }

    fn chaos(&mut self, steps: usize) {
        self.disorder(steps, false);
    }

    fn disorder(&mut self, steps: usize, changing: bool) {
        for _ in 0..steps {
            let member = self.members[self.random.below(self.members.len())];
            match self.random.below(100) {
                85..=86 if changing => self.reconfigure(member),
                0..=44 if !self.wire.is_empty() => {
                    let at = self.random.below(self.wire.len());
                    self.deliver(at);
                }
                45..=49 if !self.wire.is_empty() => {
                    // Lose or repeat a message.
                    let at = self.random.below(self.wire.len());
                    if self.random.below(2) == 0 {
                        self.wire.remove(at);
                    } else {
                        let copy = self.wire[at].clone();
                        self.wire.push_back(copy);
                    }
                }
                50..=81 => self.tick(member),
                82..=84 => self.compact(member),
                85..=93 => self.propose(member),
                94..=95 => self.restart(member),
                96..=97 => {
                    let size = 1 + self.random.below(self.members.len() - 1);
                    let start = self.random.below(self.members.len());
                    let group: Vec<_> = (0..size)
                        .map(|i| self.members[(start + i) % self.members.len()])
                        .collect();
                    self.isolate(&group);
                }
                98 => self.cut.clear(),
                _ => self.tick(member),
            }
            if self.wire.len() > 4096 {
                self.wire.drain(..2048);
            }
        }
    }

    /// The leader of the highest term, if any member leads.
    fn lead(&self) -> Option<&Node> {
        self.nodes
            .iter()
            .filter(|node| node.is_leader())
            .max_by_key(|node| node.hard().term)
    }

    /// With every link restored the voting members must converge on one
    /// history. Members that were removed may stay behind for good.
    fn settle(&mut self) {
        self.cut.clear();
        let mut delivered = 0_u64;
        let mut voters = Vec::new();
        for round in 0..4000 {
            while !self.wire.is_empty() {
                self.deliver(0);
                delivered += 1;
                assert!(delivered < 4_000_000, "members keep talking in circles");
            }
            let done = self.lead().is_some_and(|lead| {
                voters = lead.voters();
                lead.commit() == lead.last_index()
                    && self.voters_as_of(lead.commit()) == voters
                    && voters.iter().all(|id| {
                        let node = &self.nodes[Self::slot(*id)];
                        node.commit() == lead.commit() && node.last_index() == lead.last_index()
                    })
                    && self
                        .nodes
                        .iter()
                        .filter(|node| voters.contains(&node.id) && node.is_leader())
                        .count()
                        == 1
            });
            if done && round > 0 {
                break;
            }
            assert!(round < 3999, "the voting members did not converge");
            for &member in &self.members.clone() {
                self.tick(member);
            }
        }
        for id in &voters {
            let (node, disk) = (&self.nodes[Self::slot(*id)], &self.disks[Self::slot(*id)]);
            assert_eq!(
                node.log(),
                &self.canon[node.base().index as usize..],
                "member {} lacks a committed entry",
                node.id
            );
            assert_eq!(disk.applied, self.canon.len() as u64);
            assert_eq!(node.voters(), voters);
        }
        let mut seen = BTreeSet::new();
        for entry in &self.canon {
            assert!(
                entry.payload.is_empty()
                    || membership(&entry.payload).is_some()
                    || seen.insert(entry.payload.clone())
            );
        }
        for payload in &self.acknowledged {
            assert!(
                membership(payload).is_some() || seen.contains(payload),
                "an acknowledged write was lost"
            );
        }
    }
}

#[test]
fn random_faults_never_break_agreement() {
    let (mut acknowledged, mut restarts, mut terms) = (0, 0, 0);
    let (mut compactions, mut resets) = (0, 0);
    for size in [3, 5] {
        for seed in 1..=300 {
            let mut cluster = Cluster::new(size, seed);
            cluster.chaos(4000);
            cluster.settle();
            acknowledged += cluster.acknowledged.len();
            restarts += cluster.restarts;
            terms += cluster.leaders.len();
            compactions += cluster.compactions;
            resets += cluster.resets;
        }
    }
    // The schedule must really exercise elections, restarts and commits.
    assert!(
        acknowledged > 6000 && restarts > 10_000 && terms > 3000,
        "{acknowledged} {restarts} {terms}"
    );
    // And members that adopt a snapshot because the entries are gone.
    assert!(
        compactions > 10_000 && resets > 300,
        "{compactions} {resets}"
    );
}

#[cfg(unix)]
#[test]
fn real_storage_matches_the_model_across_random_restarts() {
    let mut restarts = 0;
    for seed in 1..=4 {
        let mut cluster = Cluster::on_disk(3, seed);
        cluster.chaos(700);
        cluster.settle();
        for id in cluster.members.clone() {
            cluster.restart(id);
        }
        restarts += cluster.restarts;
        assert!(cluster.canon.len() > 3 && cluster.compactions > 5);
    }
    assert!(restarts > 40);
}

#[test]
fn a_minority_cannot_commit_and_rejoins_the_majority_history() {
    let mut cluster = Cluster::new(3, 7);
    cluster.settle();
    let old = cluster.nodes.iter().find(|n| n.is_leader()).unwrap().id;
    cluster.propose(old);
    cluster.settle();
    let before = cluster.canon.len();
    assert_eq!(cluster.acknowledged.len(), 1);
    // The old leader keeps its role alone and accepts writes it cannot commit.
    cluster.isolate(&[old]);
    for _ in 0..3 {
        cluster.propose(old);
    }
    for _ in 0..200 {
        for &member in &cluster.members.clone() {
            cluster.tick(member);
        }
        while !cluster.wire.is_empty() {
            cluster.deliver(0);
        }
    }
    let stale = &cluster.nodes[Cluster::slot(old)];
    assert!(stale.is_leader() && stale.commit() == before as u64);
    assert_eq!(stale.log().len(), before + 3);
    let new = cluster
        .nodes
        .iter()
        .find(|n| n.is_leader() && n.id != old)
        .expect("the majority elects a leader")
        .id;
    assert!(cluster.nodes[Cluster::slot(new)].hard().term > stale.hard().term);
    cluster.propose(new);
    for _ in 0..20 {
        for &member in &cluster.members.clone() {
            cluster.tick(member);
        }
        while !cluster.wire.is_empty() {
            cluster.deliver(0);
        }
    }
    assert_eq!(cluster.acknowledged.len(), 2);
    // Healing discards the three unacknowledged writes of the old leader.
    cluster.settle();
    assert_eq!(cluster.acknowledged.len(), 2);
    assert!(
        !cluster.nodes[Cluster::slot(old)]
            .log()
            .iter()
            .any(|entry| entry.payload == b"write-2")
    );
    let leaders: Vec<_> = cluster.nodes.iter().filter(|n| n.is_leader()).collect();
    assert_eq!(leaders.len(), 1);
    let current = leaders[0].id;
    if current != old {
        let refused = cluster.nodes[Cluster::slot(old)].propose(b"late".to_vec());
        assert_eq!(
            refused.unwrap_err(),
            NotLeader {
                leader: Some(current)
            }
        );
    }
}

// The schedule of figure 8 in the Raft paper. Entries of an earlier term
// reach a majority, yet a member that lacks them can still win an election.
#[test]
fn a_majority_copy_of_an_earlier_term_is_not_committed_by_counting() {
    let mut cluster = Cluster::new(5, 11);
    cluster.elect(1);
    for _ in 0..2 * HEARTBEAT_TICKS {
        cluster.tick(1);
        cluster.drain();
    }
    assert!(cluster.nodes.iter().all(|node| node.commit() == 1));
    // Term 1: three writes reach only member 2.
    cluster.isolate(&[1, 2]);
    for _ in 0..3 {
        cluster.propose(1);
    }
    cluster.drain();
    assert_eq!(cluster.nodes[1].log().len(), 4);
    // Term 2: member 5 wins without them and keeps its own write to itself.
    cluster.isolate(&[3, 4, 5]);
    cluster.elect(5);
    cluster.propose(5);
    cluster.wire.clear();
    assert_eq!(cluster.nodes[4].log().len(), 3);
    // Term 3: member 1 returns, wins and copies two old writes to member 3.
    cluster.isolate(&[1, 2, 3, 4]);
    cluster.tick(1);
    cluster.tick(1);
    cluster.drain();
    assert!(!cluster.nodes[0].is_leader());
    cluster.elect(1);
    assert_eq!(cluster.nodes[0].hard().term, 3);
    while cluster.pass(1, 2) {}
    for _ in 0..4 {
        assert!(cluster.pass(1, 3));
    }
    // Members 1, 2 and 3 hold indexes 2 and 3 from term 1. Only members
    // 1 and 2 hold the entry of term 3, so nothing new may be committed.
    assert_eq!(cluster.nodes[2].log().len(), 3);
    assert_eq!(cluster.nodes[2].log()[2].term, 1);
    assert_eq!(cluster.nodes[0].commit(), 1);
    assert_eq!(cluster.canon.len(), 1);
    // Term 4: member 5 has the later tail, wins again and replaces them.
    cluster.wire.clear();
    cluster.isolate(&[3, 4, 5]);
    cluster.tick(5);
    cluster.tick(5);
    cluster.drain();
    cluster.elect(5);
    assert_eq!(cluster.nodes[4].hard().term, 4);
    cluster.settle();
    assert_eq!(cluster.acknowledged, BTreeSet::from([b"write-4".to_vec()]));
    assert_eq!(cluster.canon.len(), 4);
    assert!(
        cluster
            .nodes
            .iter()
            .all(|node| node.log()[2].payload == b"write-4")
    );
}

#[test]
fn restore_rejects_inconsistent_durable_state() {
    let entry = |term| Entry {
        term,
        payload: vec![1],
    };
    let hard = Hard {
        term: 2,
        vote: Some(2),
    };
    let ok = |members: &[NodeId], hard, log, applied| {
        Node::restore(1, members, hard, ZERO, log, applied, 1).is_some()
    };
    let based = |term, index, log, applied| {
        Node::restore(
            1,
            &[1, 2, 3],
            hard,
            Position { term, index },
            log,
            applied,
            1,
        )
        .is_some()
    };
    assert!(based(1, 4, vec![entry(1), entry(2)], 4));
    assert!(based(2, 4, vec![entry(2)], 5));
    assert!(!based(2, 4, vec![entry(1)], 4));
    assert!(!based(1, 4, vec![], 3));
    assert!(!based(1, 4, vec![entry(1)], 6));
    assert!(!based(3, 4, vec![], 4));
    assert!(!based(0, 4, vec![], 4));
    assert!(!based(1, 0, vec![], 0));
    assert!(ok(&[1, 2, 3], hard, vec![entry(1), entry(2)], 2));
    assert!(ok(&[1], Hard::default(), vec![], 0));
    assert!(!ok(&[1, 2], hard, vec![], 0));
    assert!(!ok(&[2, 3, 4], hard, vec![], 0));
    assert!(!ok(&[0, 1, 2], hard, vec![], 0));
    assert!(!ok(&[1, 2, 2], hard, vec![], 0));
    assert!(!ok(&[1, 2, 3, 4, 5, 6, 7, 8, 9], hard, vec![], 0));
    assert!(!ok(&[1, 2, 3], hard, vec![entry(2), entry(1)], 0));
    assert!(!ok(&[1, 2, 3], hard, vec![entry(0)], 0));
    assert!(!ok(&[1, 2, 3], hard, vec![entry(3)], 0));
    assert!(!ok(&[1, 2, 3], hard, vec![entry(1)], 2));
    let foreign = Hard {
        term: 2,
        vote: Some(9),
    };
    assert!(!ok(&[1, 2, 3], foreign, vec![], 0));
}

#[test]
fn a_single_member_commits_alone_and_strangers_are_ignored() {
    let mut node = Node::restore(1, &[1], Hard::default(), ZERO, Vec::new(), 0, 3).unwrap();
    assert_eq!(
        node.propose(b"early".to_vec()).unwrap_err(),
        NotLeader { leader: None }
    );
    let mut committed = Vec::new();
    for _ in 0..2 * ELECTION_TICKS {
        committed.extend(node.tick().committed);
    }
    assert!(node.is_leader() && committed.len() == 1 && committed[0].1.payload.is_empty());
    assert!(node.propose(Vec::new()).is_err());
    let (position, ready) = node.propose(b"one".to_vec()).unwrap();
    assert_eq!(position, Position { term: 1, index: 2 });
    assert_eq!(ready.log_from, Some(2));
    assert_eq!(ready.committed.len(), 1);
    let vote = Message::RequestVote {
        term: 9,
        last: Position { term: 9, index: 9 },
    };
    let ready = node.step(2, vote);
    assert!(ready.messages.is_empty() && !ready.hard_changed && node.hard().term == 1);
}

#[test]
fn a_member_behind_a_dropped_prefix_adopts_the_applied_state() {
    let mut cluster = Cluster::new(3, 5);
    cluster.settle();
    let lead = cluster.nodes.iter().find(|n| n.is_leader()).unwrap().id;
    let behind = cluster
        .members
        .iter()
        .copied()
        .find(|m| *m != lead)
        .unwrap();
    cluster.isolate(&[behind]);
    for _ in 0..5 {
        cluster.propose(lead);
        cluster.drain();
    }
    assert_eq!(cluster.acknowledged.len(), 5);
    // A heartbeat tells the other follower what is committed.
    for _ in 0..2 * HEARTBEAT_TICKS {
        cluster.tick(lead);
        cluster.drain();
    }
    // Both remaining members drop everything they applied.
    for id in cluster.members.clone() {
        if id != behind {
            let node = &mut cluster.nodes[Cluster::slot(id)];
            let applied = node.commit();
            assert!(node.compact(applied) && node.log().is_empty());
            let disk = &mut cluster.disks[Cluster::slot(id)];
            disk.base = node.base();
            disk.log.clear();
        }
    }
    let late = &cluster.nodes[Cluster::slot(behind)];
    assert_eq!((late.base(), late.last_index()), (ZERO, 1));
    // A stale or self-contradicting offer changes nothing.
    let term = late.hard().term;
    for (term, last) in [
        (term - 1, Position { term: 1, index: 9 }),
        (
            term + 1,
            Position {
                term: term + 2,
                index: 9,
            },
        ),
        (term + 1, Position { term: 0, index: 9 }),
    ] {
        let ready = cluster.nodes[Cluster::slot(behind)].step(
            lead,
            Message::Install {
                term,
                last,
                voters: vec![1, 2, 3],
            },
        );
        assert!(ready.reset.is_none());
        cluster.absorb(behind, ready);
    }
    cluster.wire.clear();
    cluster.settle();
    assert_eq!(cluster.resets, 1);
    let late = &cluster.nodes[Cluster::slot(behind)];
    assert!(late.base().index >= 6 && late.last_index() == cluster.canon.len() as u64);
    // It follows the log again and can lead with a dropped prefix.
    cluster.restart(behind);
    cluster.elect(behind);
    cluster.propose(behind);
    cluster.settle();
    assert_eq!(cluster.acknowledged.len(), 6);
}

/// Sending the state can take far longer than an election timeout. The
/// member that waits for it must keep hearing its leader. If it asked for
/// votes instead, it would depose the leader and make the state it is being
/// sent outdated, over and over.
#[test]
fn a_slow_transfer_does_not_depose_the_leader() {
    let mut cluster = Cluster::new(3, 11);
    cluster.settle();
    let lead = cluster.nodes.iter().find(|n| n.is_leader()).unwrap().id;
    let behind = cluster.members.iter().copied().find(|m| *m != lead);
    let behind = behind.unwrap();
    cluster.isolate(&[behind]);
    for _ in 0..5 {
        cluster.propose(lead);
        cluster.drain();
    }
    let node = &mut cluster.nodes[Cluster::slot(lead)];
    let applied = node.commit();
    assert!(node.compact(applied));
    let disk = &mut cluster.disks[Cluster::slot(lead)];
    disk.base = node.base();
    disk.log.clear();
    let term = node.hard().term;
    cluster.cut.clear();

    let (mut transfer, mut sent) = (None, 0);
    for round in 0..20 * ELECTION_TICKS {
        for id in cluster.members.clone() {
            cluster.tick(id);
        }
        while let Some((from, to, message)) = cluster.wire.pop_front() {
            sent += 1;
            if matches!(message, Message::Install { .. }) {
                // One transfer at a time. It is still under way.
                transfer.get_or_insert((from, to, message));
            } else {
                cluster.wire.push_front((from, to, message));
                cluster.deliver(0);
            }
        }
        // The rest of the group keeps working meanwhile.
        if round % ELECTION_TICKS == 0 {
            cluster.propose(lead);
        }
        assert!(cluster.nodes[Cluster::slot(lead)].is_leader(), "{round}");
        assert_eq!(cluster.nodes[Cluster::slot(behind)].hard().term, term);
    }
    assert!(sent < 20 * 20 * ELECTION_TICKS, "{sent} messages");
    cluster.wire.push_back(transfer.unwrap());
    cluster.settle();
    assert_eq!(cluster.resets, 1);
    let late = &cluster.nodes[Cluster::slot(behind)];
    assert_eq!(
        (late.last_index(), late.hard().term),
        (cluster.canon.len() as u64, term)
    );
}

/// A directory put back from an older copy forgets entries its member
/// confirmed. The leader must notice, without a flood of messages, and must
/// not count that member for anything it did not confirm again.
#[test]
fn a_member_that_lost_confirmed_entries_is_reported() {
    let mut cluster = Cluster::new(3, 11);
    cluster.settle();
    let lead = cluster.nodes.iter().find(|n| n.is_leader()).unwrap().id;
    let others: Vec<_> = cluster
        .members
        .iter()
        .copied()
        .filter(|m| *m != lead)
        .collect();
    let (restored, second) = (others[0], others[1]);
    cluster.propose(lead);
    cluster.settle();
    let copy = cluster.disks[Cluster::slot(restored)].clone();
    for _ in 0..5 {
        cluster.propose(lead);
        cluster.drain();
    }
    cluster.settle();
    let current = cluster.disks[Cluster::slot(restored)].clone();
    let steps = |cluster: &mut Cluster| {
        // Bounded, because a resend without progress never ends by itself.
        let mut delivered = 0;
        for _ in 0..60 {
            cluster.tick(lead);
            for _ in 0..200 {
                if cluster.wire.is_empty() {
                    break;
                }
                cluster.deliver(0);
                delivered += 1;
            }
        }
        delivered
    };
    let reported = |cluster: &Cluster| cluster.nodes[Cluster::slot(lead)].rolled_back();
    assert!(reported(&cluster).is_empty());
    cluster.disks[Cluster::slot(restored)] = copy;
    cluster.restart(restored);
    let delivered = steps(&mut cluster);
    assert!(
        delivered < 400,
        "{delivered} messages to a member it cannot help"
    );
    assert_eq!(reported(&cluster), [restored]);
    // Without the second member its silence must not commit anything.
    cluster.isolate(&[second]);
    let before = cluster.nodes[Cluster::slot(lead)].commit();
    cluster.propose(lead);
    steps(&mut cluster);
    assert_eq!(cluster.nodes[Cluster::slot(lead)].commit(), before);
    // The current directory clears the report and helps again.
    cluster.disks[Cluster::slot(restored)] = current;
    cluster.restart(restored);
    steps(&mut cluster);
    assert!(reported(&cluster).is_empty());
    assert!(cluster.nodes[Cluster::slot(lead)].commit() > before);
}

/// A member that is merely behind also refuses, but never confirmed what it
/// misses. It must keep getting entries and must not be reported.
#[test]
fn a_member_that_is_only_behind_is_not_reported() {
    let log = (0..40)
        .map(|n| Entry {
            term: 1,
            payload: vec![n],
        })
        .collect();
    let hard = Hard {
        term: 1,
        vote: None,
    };
    let mut node = Node::restore(1, &[1, 2, 3], hard, ZERO, log, 0, 1).unwrap();
    while node.hard().term == 1 {
        node.tick();
    }
    let term = node.hard().term;
    node.step(
        3,
        Message::Vote {
            term,
            granted: true,
        },
    );
    assert!(node.is_leader());
    for hint in (0..40).rev() {
        let refusal = Message::Appended {
            term,
            matched: None,
            hint,
        };
        let ready = node.step(2, refusal);
        assert_eq!(ready.messages.len(), 1, "no entries offered at {hint}");
        assert!(node.rolled_back().is_empty(), "reported at {hint}");
    }
}

#[test]
fn membership_changes_never_break_agreement() {
    let (mut changes, mut joined, mut acknowledged, mut resets, mut largest) = (0, 0, 0, 0, 0);
    for seed in 1..=300 {
        let mut cluster = Cluster::new(3, seed);
        cluster.disorder(6000, true);
        cluster.settle();
        // A voting member can still hold a later term or be about to ask for
        // votes at this moment. Let the leader answer that first.
        cluster.idle(4 * ELECTION_TICKS);
        // Members that were removed keep asking for votes. With every voting
        // member up to date, none of that may depose the leader.
        let (lead, term) = cluster.lead().map(|n| (n.id, n.hard().term)).unwrap();
        cluster.idle(12 * ELECTION_TICKS);
        let after = cluster.lead().map(|n| (n.id, n.hard().term)).unwrap();
        assert_eq!(after, (lead, term), "a removed member deposed the leader");
        cluster.propose(lead);
        cluster.settle();
        changes += cluster
            .canon
            .iter()
            .filter(|entry| membership(&entry.payload).is_some())
            .count();
        joined += cluster.joined;
        acknowledged += cluster.acknowledged.len();
        resets += cluster.resets;
        largest = largest.max(cluster.members.len());
    }
    // The schedule must really change members, and new ones must adopt state.
    assert!(
        changes > 1500 && joined > 800 && acknowledged > 3000 && resets > 300 && largest >= 8,
        "{changes} {joined} {acknowledged} {resets} {largest}"
    );
}

#[test]
fn a_lost_member_is_replaced_by_a_new_identity() {
    let mut cluster = Cluster::new(3, 21);
    cluster.settle();
    let lead = cluster.lead().unwrap().id;
    for _ in 0..4 {
        cluster.propose(lead);
    }
    cluster.settle();
    let lost = cluster
        .members
        .iter()
        .copied()
        .find(|id| *id != lead)
        .unwrap();
    let kept = cluster
        .members
        .iter()
        .copied()
        .find(|id| *id != lead && *id != lost)
        .unwrap();
    // The lost member never speaks again. Remove it, then add a blank one.
    cluster.isolate(&[lost]);
    let without: Vec<NodeId> = [lead, kept].into_iter().collect();
    let node = &mut cluster.nodes[Cluster::slot(lead)];
    // One step at a time: no swap, no departure of the leader, no stranger.
    assert_eq!(
        node.reconfigure(members(&[lead, kept, 4])).unwrap_err(),
        Refused::Invalid
    );
    assert_eq!(
        node.reconfigure(members(&[kept, lost])).unwrap_err(),
        Refused::Invalid
    );
    assert_eq!(
        node.reconfigure(members(&[lead, kept, lost])).unwrap_err(),
        Refused::Invalid
    );
    assert_eq!(
        node.reconfigure(members(&[lead, kept, lost, 0]))
            .unwrap_err(),
        Refused::Invalid
    );
    assert_eq!(
        node.reconfigure(b"write".to_vec()).unwrap_err(),
        Refused::Invalid
    );
    assert!(node.propose(members(&without)).is_err());
    assert_eq!(
        cluster.nodes[Cluster::slot(kept)]
            .reconfigure(members(&without))
            .unwrap_err(),
        Refused::NotLeader(Some(lead))
    );
    let (_, ready) = cluster.nodes[Cluster::slot(lead)]
        .reconfigure(members(&without))
        .unwrap();
    // The next change waits until this one is committed.
    assert_eq!(
        cluster.nodes[Cluster::slot(lead)]
            .reconfigure(members(&[lead, kept, 4]))
            .unwrap_err(),
        Refused::Busy
    );
    cluster.absorb(lead, ready);
    cluster.drain();
    assert_eq!(cluster.nodes[Cluster::slot(lead)].voters().len(), 2);
    let new = cluster.join();
    let mut with = without.clone();
    with.push(new);
    let (_, ready) = cluster.nodes[Cluster::slot(lead)]
        .reconfigure(members(&with))
        .unwrap();
    cluster.absorb(lead, ready);
    // Keep the lost member cut off while the others converge.
    for _ in 0..40 {
        for id in [lead, kept, new] {
            cluster.tick(id);
        }
        cluster.drain();
    }
    cluster.propose(lead);
    for _ in 0..10 {
        for id in [lead, kept, new] {
            cluster.tick(id);
        }
        cluster.drain();
    }
    let joined = &cluster.nodes[Cluster::slot(new)];
    assert_eq!(joined.last_index(), cluster.canon.len() as u64);
    assert_eq!(joined.commit(), cluster.canon.len() as u64);
    let mut expected = with.clone();
    expected.sort_unstable();
    assert_eq!(joined.voters(), expected);
    assert_eq!(cluster.acknowledged.len(), 5);
    // The new member is a full voter: with the old leader gone as well, it
    // and the remaining founder still elect a leader and commit.
    cluster.isolate(&[lost, lead]);
    cluster
        .cut
        .retain(|(a, b)| *a != lost && *b != lost || true);
    for _ in 0..20 * ELECTION_TICKS {
        for id in [kept, new] {
            cluster.tick(id);
        }
        cluster.drain();
    }
    let next = [kept, new]
        .into_iter()
        .find(|id| cluster.nodes[Cluster::slot(*id)].is_leader())
        .expect("two of three voting members elect a leader");
    let before = cluster.acknowledged.len();
    cluster.propose(next);
    for _ in 0..10 {
        for id in [kept, new] {
            cluster.tick(id);
        }
        cluster.drain();
    }
    assert_eq!(cluster.acknowledged.len(), before + 1);
    // The lost member returns with its old log. It is not a voter and
    // cannot disturb the group, however long it asks.
    cluster.cut.clear();
    let term = cluster.nodes[Cluster::slot(next)].hard().term;
    for _ in 0..30 * ELECTION_TICKS {
        cluster.tick(lost);
        cluster.drain();
    }
    for _ in 0..10 {
        for &id in &cluster.members.clone() {
            cluster.tick(id);
        }
        cluster.drain();
    }
    let node = &cluster.nodes[Cluster::slot(next)];
    assert!(
        node.is_leader() && node.hard().term == term,
        "the removed member deposed the leader"
    );
    assert!(cluster.nodes[Cluster::slot(lost)].hard().term > term);
    cluster.settle();
}

fn change_again(term: u64) -> Entry {
    Entry {
        term,
        payload: members(&[2, 9, 12]),
    }
}

#[test]
fn a_member_without_voters_follows_and_never_asks_for_votes() {
    let mut node =
        Node::restore_with(9, &[], Hard::default(), ZERO, Vec::new(), 0, 5, membership).unwrap();
    for _ in 0..10 * ELECTION_TICKS {
        let ready = node.tick();
        assert!(ready.messages.is_empty() && !ready.hard_changed);
    }
    assert!(node.voters().is_empty() && !node.is_leader());
    assert_eq!(
        node.reconfigure(members(&[9])).unwrap_err(),
        Refused::NotLeader(None)
    );
    // It cannot tell who voted before the entries it is offered, so it
    // asks whoever leads for a snapshot, which names the voters.
    let offer = |previous, entries| Message::Append {
        term: 3,
        previous,
        entries,
        commit: 1,
    };
    let empty = Entry {
        term: 3,
        payload: Vec::new(),
    };
    let ready = node.step(1, offer(ZERO, vec![empty.clone()]));
    assert!(ready.log_from.is_none() && node.last_index() == 0);
    assert_eq!(
        ready.messages,
        vec![(
            1,
            Message::Appended {
                term: 3,
                matched: None,
                hint: NEEDS_STATE
            }
        )]
    );
    let last = Position { term: 3, index: 30 };
    for voters in [vec![], vec![1, 1, 9], vec![0, 9]] {
        let install = Message::Install {
            term: 3,
            last,
            voters,
        };
        assert!(node.step(1, install).reset.is_none());
    }
    let install = Message::Install {
        term: 3,
        last,
        voters: vec![1, 2],
    };
    assert_eq!(node.step(1, install).reset, Some(last));
    assert_eq!(node.voters(), vec![1, 2]);
    // An entry that names it makes it a voter where it is appended.
    let change = Entry {
        term: 3,
        payload: members(&[1, 2, 9]),
    };
    let ready = node.step(1, offer(last, vec![empty, change]));
    assert_eq!(ready.log_from, Some(31));
    assert_eq!(node.voters(), vec![1, 2, 9]);
    assert_eq!(node.membership_index(), Some(32));
    // An uncommitted change that is overwritten is undone.
    let other = Entry {
        term: 4,
        payload: b"other".to_vec(),
    };
    let ready = node.step(
        2,
        Message::Append {
            term: 4,
            previous: Position { term: 3, index: 31 },
            entries: vec![other.clone()],
            commit: 31,
        },
    );
    assert_eq!(ready.log_from, Some(32));
    assert_eq!(node.voters(), vec![1, 2]);
    assert_eq!(node.membership_index(), None);
    let ready = node.step(
        2,
        Message::Append {
            term: 4,
            previous: Position { term: 3, index: 31 },
            entries: vec![other, change_again(4)],
            commit: 31,
        },
    );
    assert_eq!(ready.log_from, Some(33));
    assert_eq!(node.voters(), vec![2, 9, 12]);
    assert_eq!(node.membership_index(), Some(33));
    // Now it votes, and it asks for votes when the leader goes quiet.
    let mut asked = false;
    for _ in 0..3 * ELECTION_TICKS {
        asked |= !node.tick().messages.is_empty();
    }
    assert!(asked);
}

#[test]
fn only_voting_members_elect_a_leader() {
    let start = || {
        let mut node = Node::restore_with(
            1,
            &[1, 2, 3, 4, 5],
            Hard::default(),
            ZERO,
            Vec::new(),
            0,
            9,
            membership,
        )
        .unwrap();
        for _ in 0..2 * ELECTION_TICKS {
            node.tick();
        }
        assert_eq!(node.hard().term, 1);
        node
    };
    let vote = Message::Vote {
        term: 1,
        granted: true,
    };
    // Two strangers and one voter do not make three of five.
    let mut node = start();
    for from in [7, 8, 2] {
        node.step(from, vote.clone());
    }
    assert!(!node.is_leader());
    node.step(3, vote.clone());
    assert!(node.is_leader());
}
