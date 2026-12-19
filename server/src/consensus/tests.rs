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
}

impl Default for Position {
    fn default() -> Self {
        ZERO
    }
}

const ZERO: Position = Position { term: 0, index: 0 };

struct Cluster {
    members: Vec<NodeId>,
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
                Node::restore(id, &members, Hard::default(), ZERO, Vec::new(), 0, seed).unwrap()
            })
            .collect();
        Self {
            disks: vec![Disk::default(); members.len()],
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
        for (index, entry) in ready.committed {
            assert_eq!(
                index,
                self.disks[at].applied + 1,
                "member {id} skipped an entry"
            );
            self.disks[at].applied = index;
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
            if let Message::Install { last, .. } = &message {
                // The transport ships the sender's own applied state.
                assert_eq!(last.index, self.disks[at].applied);
                assert_eq!(self.canon[last.index as usize - 1].term, last.term);
            }
            self.wire.push_back((id, to, message));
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
        self.nodes[at] = Node::restore(
            id,
            &self.members,
            disk.hard,
            disk.base,
            disk.log,
            disk.applied,
            self.random.next(),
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
        for _ in 0..steps {
            let member = self.members[self.random.below(self.members.len())];
            match self.random.below(100) {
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

    /// With every link restored the group must converge on one history.
    fn settle(&mut self) {
        self.cut.clear();
        let mut delivered = 0_u64;
        for round in 0..2000 {
            while !self.wire.is_empty() {
                self.deliver(0);
                delivered += 1;
                assert!(delivered < 2_000_000, "members keep talking in circles");
            }
            let done = self.nodes.iter().filter(|node| node.is_leader()).count() == 1
                && self.nodes.iter().all(|node| {
                    node.commit() == self.nodes[0].last_index()
                        && node.last_index() == self.nodes[0].last_index()
                });
            if done && round > 0 {
                break;
            }
            for &member in &self.members.clone() {
                self.tick(member);
            }
        }
        for (node, disk) in self.nodes.iter().zip(&self.disks) {
            assert_eq!(
                node.log(),
                &self.canon[node.base().index as usize..],
                "member {} lacks a committed entry",
                node.id
            );
            assert_eq!(disk.applied, self.canon.len() as u64);
        }
        let mut seen = BTreeSet::new();
        for entry in &self.canon {
            assert!(entry.payload.is_empty() || seen.insert(entry.payload.clone()));
        }
        for payload in &self.acknowledged {
            assert!(seen.contains(payload), "an acknowledged write was lost");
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
        let ready =
            cluster.nodes[Cluster::slot(behind)].step(lead, Message::Install { term, last });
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
