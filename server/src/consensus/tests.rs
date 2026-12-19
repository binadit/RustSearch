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
    log: Vec<Entry>,
    applied: u64,
}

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
            .map(|&id| Node::restore(id, &members, Hard::default(), Vec::new(), 0, seed).unwrap())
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
        if let Some(from) = ready.log_from {
            let keep = from as usize - 1;
            assert!(
                keep as u64 >= self.disks[at].applied,
                "member {id} rewrote an applied entry"
            );
            self.disks[at].log.truncate(keep);
            self.disks[at].log.extend_from_slice(&node.log()[keep..]);
        }
        #[cfg(unix)]
        if let Some((_, store)) = self.stores.get_mut(at) {
            store.as_mut().unwrap().persist(node, &ready).unwrap();
        }
        assert_eq!(
            self.disks[at].log,
            node.log(),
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
            self.wire.push_back((id, to, message));
        }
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
            let (opened, hard, log) = store::Store::open(dir.path(), GROUP, id).unwrap();
            assert_eq!(
                (hard, &log),
                (disk.hard, &disk.log),
                "member {id} storage drifted"
            );
            *store = Some(opened);
        }
        self.nodes[at] = Node::restore(
            id,
            &self.members,
            disk.hard,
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
                50..=84 => self.tick(member),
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
        for round in 0..2000 {
            while !self.wire.is_empty() {
                self.deliver(0);
            }
            let done = self.nodes.iter().filter(|node| node.is_leader()).count() == 1
                && self
                    .nodes
                    .iter()
                    .all(|node| node.commit() == self.nodes[0].log().len() as u64)
                && self
                    .nodes
                    .iter()
                    .all(|node| node.log() == self.nodes[0].log());
            if done && round > 0 {
                break;
            }
            for &member in &self.members.clone() {
                self.tick(member);
            }
        }
        let leader = self.nodes.iter().find(|node| node.is_leader()).unwrap();
        assert_eq!(
            leader.log(),
            &self.canon[..],
            "leader lacks a committed entry"
        );
        for (node, disk) in self.nodes.iter().zip(&self.disks) {
            assert_eq!(node.log(), &self.canon[..]);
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
    for size in [3, 5] {
        for seed in 1..=300 {
            let mut cluster = Cluster::new(size, seed);
            cluster.chaos(4000);
            cluster.settle();
            acknowledged += cluster.acknowledged.len();
            restarts += cluster.restarts;
            terms += cluster.leaders.len();
        }
    }
    // The schedule must really exercise elections, restarts and commits.
    assert!(acknowledged > 6000 && restarts > 10_000 && terms > 3000);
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
        assert!(cluster.canon.len() > 3);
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
        Node::restore(1, members, hard, log, applied, 1).is_some()
    };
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
    let mut node = Node::restore(1, &[1], Hard::default(), Vec::new(), 0, 3).unwrap();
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
