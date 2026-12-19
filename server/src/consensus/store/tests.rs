use super::*;
use crate::consensus::{Message, Position};
use tempfile::tempdir;

const GROUP: [u8; 16] = [9; 16];
const MEMBERS: [NodeId; 3] = [1, 2, 3];
const DATA: usize = LOG_HEADER + 2 * SLOT;
const ZERO: Position = Position { term: 0, index: 0 };

fn entry(term: u64, text: &str) -> Entry {
    Entry {
        term,
        payload: text.as_bytes().to_vec(),
    }
}

fn append(term: u64, previous: (u64, u64), entries: Vec<Entry>) -> Message {
    Message::Append {
        term,
        previous: Position {
            term: previous.0,
            index: previous.1,
        },
        entries,
        commit: 0,
    }
}

/// Follower 2 with three entries of term 1, persisted through the store.
fn seeded(dir: &Path) -> (Store, Node) {
    let mut store = Store::initialize(dir, GROUP, 2).unwrap();
    let mut node = Node::restore(2, &MEMBERS, Hard::default(), ZERO, Vec::new(), 0, 5).unwrap();
    let first = vec![entry(1, "a"), entry(1, "bb"), entry(1, "ccc")];
    let ready = node.step(1, append(1, (0, 0), first));
    assert!(ready.hard_changed && ready.log_from == Some(1));
    store.persist(&node, &ready).unwrap();
    (store, node)
}

fn reopen(dir: &Path) -> io::Result<(Hard, Vec<Entry>)> {
    Store::open(dir, GROUP, 2).map(|(_, hard, _, log)| (hard, log))
}

#[test]
fn state_and_log_survive_reopen_and_a_replaced_suffix() {
    let root = tempdir().unwrap();
    let dir = root.path();
    let (mut store, mut node) = seeded(dir);
    assert!(Store::open(dir, GROUP, 2).is_err(), "second owner");
    drop(store);
    assert!(Store::initialize(dir, GROUP, 2).is_err());
    assert!(Store::open(dir, [8; 16], 2).is_err());
    assert!(Store::open(dir, GROUP, 3).is_err());
    let (reopened, hard, base, log) = Store::open(dir, GROUP, 2).unwrap();
    assert_eq!(base, ZERO);
    assert_eq!((hard, &log[..]), (node.hard(), node.log()));
    assert_eq!(
        hard,
        Hard {
            term: 1,
            vote: None
        }
    );
    store = reopened;
    // A leader of term 3 replaces everything after the first entry.
    let vote = node.step(
        3,
        Message::RequestVote {
            term: 2,
            last: Position { term: 1, index: 3 },
        },
    );
    assert!(vote.hard_changed && vote.log_from.is_none());
    store.persist(&node, &vote).unwrap();
    let ready = node.step(3, append(3, (1, 1), vec![entry(3, "x"), entry(3, "yz")]));
    assert_eq!(ready.log_from, Some(2));
    store.persist(&node, &ready).unwrap();
    let longer = node.step(3, append(3, (3, 3), vec![entry(3, "tail")]));
    store.persist(&node, &longer).unwrap();
    drop(store);
    let (hard, log) = reopen(dir).unwrap();
    assert_eq!(
        hard,
        Hard {
            term: 3,
            vote: None
        }
    );
    assert_eq!(
        log,
        [
            entry(1, "a"),
            entry(3, "x"),
            entry(3, "yz"),
            entry(3, "tail")
        ]
    );
    assert!(Node::restore(2, &MEMBERS, hard, ZERO, log, 0, 1).is_some());
}

#[test]
fn an_interrupted_append_is_dropped_and_recorded_damage_is_refused() {
    let root = tempdir().unwrap();
    let dir = root.path();
    let (store, node) = seeded(dir);
    drop(store);
    let path = dir.join(LOG);
    let confirmed = fs::read(&path).unwrap();
    // Bytes that reached the file without a record of the new end.
    let (last, _) = Store::open(dir, GROUP, 2)
        .map(|(s, ..)| (s.chain[3], s))
        .unwrap();
    let mut extra = Vec::new();
    frame(4, &entry(1, "lost"), last, &mut extra);
    for cut in 1..extra.len() {
        let mut bytes = confirmed.clone();
        bytes.extend_from_slice(&extra[..cut]);
        fs::write(&path, bytes).unwrap();
        assert_eq!(reopen(dir).unwrap().1, node.log(), "cut {cut}");
        assert_eq!(fs::read(&path).unwrap(), confirmed);
    }
    // A complete frame from another chain is not a continuation either.
    let mut foreign = confirmed.clone();
    frame(4, &entry(1, "lost"), last ^ 1, &mut foreign);
    fs::write(&path, foreign).unwrap();
    assert_eq!(reopen(dir).unwrap().1, node.log());
    assert_eq!(fs::read(&path).unwrap(), confirmed);
    // Either record of the end can be lost. The frames never can.
    for at in 0..confirmed.len() {
        let mut bytes = confirmed.clone();
        bytes[at] ^= 1;
        fs::write(&path, &bytes).unwrap();
        if (LOG_HEADER..DATA).contains(&at) {
            assert_eq!(reopen(dir).unwrap().1, node.log(), "record byte {at}");
        } else {
            assert!(reopen(dir).is_err(), "byte {at}");
        }
    }
    fs::write(&path, &confirmed).unwrap();
    // Both records gone leaves no confirmed extent to trust.
    let mut blind = confirmed.clone();
    blind[LOG_HEADER..DATA].fill(0);
    fs::write(&path, blind).unwrap();
    assert!(reopen(dir).is_err());
    fs::write(&path, &confirmed[..confirmed.len() - 1]).unwrap();
    assert!(reopen(dir).is_err());
    fs::write(&path, &confirmed).unwrap();
    let state = dir.join(STATE);
    let saved = fs::read(&state).unwrap();
    for at in 0..saved.len() {
        let mut bytes = saved.clone();
        bytes[at] ^= 1;
        fs::write(&state, bytes).unwrap();
        assert!(reopen(dir).is_err(), "state byte {at}");
    }
    // A log entry from a term the saved state has not reached.
    fs::write(&state, state_bytes(Hard::default())).unwrap();
    assert!(reopen(dir).is_err());
    fs::write(&state, saved).unwrap();
    assert_eq!(reopen(dir).unwrap().1, node.log());
}

fn state_bytes(hard: Hard) -> [u8; STATE_LEN] {
    state(GROUP, 2, hard)
}

#[test]
fn a_torn_record_of_the_end_keeps_every_synchronized_frame() {
    let root = tempdir().unwrap();
    let dir = root.path();
    let (mut store, mut node) = seeded(dir);
    let before = node.log().to_vec();
    let ready = node.step(1, append(1, (1, 3), vec![entry(1, "four")]));
    store.persist(&node, &ready).unwrap();
    drop(store);
    let path = dir.join(LOG);
    let full = fs::read(&path).unwrap();
    assert_eq!(reopen(dir).unwrap().1.len(), 4);
    // Sequence 3 went to the second record. Tear it at every length.
    let at = LOG_HEADER + SLOT;
    for kept in 0..SLOT {
        let mut bytes = full.clone();
        bytes[at + kept..at + SLOT].fill(0xff);
        fs::write(&path, bytes).unwrap();
        // The synchronized frame continues the chain and is kept.
        assert_eq!(
            reopen(dir).unwrap().1.len(),
            before.len() + 1,
            "kept {kept}"
        );
        assert_eq!(fs::read(&path).unwrap().len(), full.len());
    }
    // With the frame itself cut short only the earlier extent remains.
    let mut bytes = full.clone();
    bytes[at..at + SLOT].fill(0xff);
    bytes.truncate(full.len() - 1);
    fs::write(&path, bytes).unwrap();
    assert_eq!(reopen(dir).unwrap().1, before);
    assert_eq!(fs::read(&path).unwrap().len(), full.len() - 36);
}

#[test]
fn a_failed_persist_fences_the_handle() {
    let root = tempdir().unwrap();
    let dir = root.path();
    let (mut store, mut node) = seeded(dir);
    let fault = crate::publication::tests::Fault::at(&dir.canonicalize().unwrap());
    let ready = node.step(
        3,
        Message::RequestVote {
            term: 5,
            last: Position { term: 1, index: 3 },
        },
    );
    assert!(ready.hard_changed);
    assert!(store.persist(&node, &ready).is_err());
    drop(fault);
    assert!(store.persist(&node, &ready).is_err());
    drop(store);
    // The rename was visible, so the vote counts after reopening.
    let (hard, log) = reopen(dir).unwrap();
    assert_eq!(
        hard,
        Hard {
            term: 5,
            vote: Some(3)
        }
    );
    assert_eq!(log.len(), 3);
}

#[test]
fn a_dropped_prefix_and_an_adopted_base_survive_reopen() {
    let root = tempdir().unwrap();
    let dir = root.path();
    let (mut store, mut node) = seeded(dir);
    let commit = Message::Append {
        term: 1,
        previous: Position { term: 1, index: 3 },
        entries: Vec::new(),
        commit: 3,
    };
    let ready = node.step(1, commit);
    assert_eq!(ready.committed.len(), 3);
    store.persist(&node, &ready).unwrap();
    // Nothing dropped is a no-op. A node that ran ahead is refused.
    store.compact(&node).unwrap();
    assert!(fs::read(dir.join(LOG)).unwrap().starts_with(b"RSL1"));
    assert!(node.compact(2) && !node.compact(2) && !node.compact(4));
    store.compact(&node).unwrap();
    let based = Position { term: 1, index: 2 };
    let ready = node.step(1, append(1, (1, 3), vec![entry(1, "dddd")]));
    assert_eq!(ready.log_from, Some(4));
    store.persist(&node, &ready).unwrap();
    drop(store);
    let open = || Store::open(dir, GROUP, 2).map(|(_, hard, base, log)| (hard, base, log));
    let expected = vec![entry(1, "ccc"), entry(1, "dddd")];
    assert_eq!(open().unwrap(), (node.hard(), based, expected.clone()));
    let path = dir.join(LOG);
    let saved = fs::read(&path).unwrap();
    assert!(saved.starts_with(b"RSL2"));
    let records = BASED_HEADER..BASED_HEADER + 2 * SLOT;
    for at in 0..saved.len() {
        let mut bytes = saved.clone();
        bytes[at] ^= 1;
        fs::write(&path, &bytes).unwrap();
        if records.contains(&at) {
            assert_eq!(open().unwrap().2, expected, "record byte {at}");
        } else {
            assert!(open().is_err(), "byte {at}");
        }
    }
    fs::write(&path, &saved).unwrap();
    // The leader moved on and dropped what this member lacks.
    let (mut store, hard, base, log) = Store::open(dir, GROUP, 2).unwrap();
    let mut node = Node::restore(2, &MEMBERS, hard, base, log, 3, 1).unwrap();
    let last = Position { term: 2, index: 9 };
    let ready = node.step(
        1,
        Message::Install {
            term: 2,
            last,
            voters: MEMBERS.to_vec(),
        },
    );
    assert_eq!(ready.reset, Some(last));
    assert!(ready.hard_changed && ready.log_from.is_none());
    store.persist(&node, &ready).unwrap();
    let ready = node.step(1, append(2, (2, 9), vec![entry(2, "after")]));
    assert_eq!(ready.log_from, Some(10));
    store.persist(&node, &ready).unwrap();
    // A second handle on the log would diverge from this node.
    let mut other = Node::restore(2, &MEMBERS, node.hard(), last, Vec::new(), 9, 1).unwrap();
    assert!(!other.compact(9));
    assert!(store.compact(&other).is_err());
    drop(store);
    let term = Hard {
        term: 2,
        vote: None,
    };
    assert_eq!(open().unwrap(), (term, last, vec![entry(2, "after")]));
}

/// A child process holds a duplicate of every descriptor between fork and
/// exec. Closing the directory then leaves the lock in place, so the owner
/// releases it explicitly.
#[test]
fn a_closed_store_is_free_while_a_duplicate_of_its_lock_is_open() {
    let root = tempdir().unwrap();
    let dir = root.path();
    let (store, node) = seeded(dir);
    let inherited = store._lock.file.try_clone().unwrap();
    assert!(Store::open(dir, GROUP, 2).is_err(), "second owner");
    drop(store);
    let (reopened, hard, _, log) = Store::open(dir, GROUP, 2).unwrap();
    assert_eq!((hard, &log[..]), (node.hard(), node.log()));
    // The new owner holds the directory as before.
    assert!(
        Store::open(dir, GROUP, 2).is_err(),
        "second owner after reopen"
    );
    drop((reopened, inherited));
    assert!(Store::open(dir, GROUP, 2).is_ok());
}
