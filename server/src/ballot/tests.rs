use super::*;
use tempfile::tempdir;

const GROUP: [u8; 16] = [7; 16];

#[test]
fn one_vote_after_restart_and_exclusive_open() {
    let dir = tempdir().unwrap();
    let path = dir.path();
    assert!(Voter::open(path, GROUP, 1).is_err());
    let mut node = Voter::initialize(path, GROUP, 1).unwrap();
    assert!(Voter::open(path, GROUP, 1).is_err());
    assert!(node.vote(7, 2).unwrap());
    drop(node);
    assert!(Voter::initialize(path, GROUP, 1).is_err());
    assert!(Voter::open(path, [8; 16], 1).is_err());
    assert!(Voter::open(path, GROUP, 2).is_err());
    let mut node = Voter::open(path, GROUP, 1).unwrap();
    assert!(node.vote(7, 2).unwrap());
    assert!(!node.vote(7, 3).unwrap());
    assert!(!node.vote(6, 2).unwrap());
    assert!(node.vote(8, 3).unwrap());
    assert!(!node.vote(8, 2).unwrap());
}

#[test]
fn minority_cannot_confirm_and_old_term_cannot_reclaim() {
    let dirs = [tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap()];
    let [mut a, mut b, mut c] =
        std::array::from_fn(|i| Voter::initialize(dirs[i].path(), GROUP, (i + 1) as u8).unwrap());
    assert!(a.vote(1, 1).unwrap());
    assert!(b.vote(1, 1).unwrap());
    assert!(majority(GROUP, 1, 1, &[&a, &b]).unwrap());
    assert!(!majority(GROUP, 1, 1, &[&a]).unwrap());
    assert!(majority(GROUP, 1, 1, &[&a, &a]).is_err());
    assert!(b.vote(2, 3).unwrap());
    assert!(c.vote(2, 3).unwrap());
    assert!(majority(GROUP, 2, 3, &[&b, &c]).unwrap());
    assert!(!majority(GROUP, 1, 1, &[&a, &b, &c]).unwrap());
    assert!(!b.vote(1, 1).unwrap());
    assert!(a.vote(3, 1).unwrap());
    assert!(!majority(GROUP, 2, 3, &[&a, &b, &c]).unwrap());
    assert!(majority(GROUP, 2, 3, &[&b, &c]).unwrap());
}

#[test]
fn corrupt_or_missing_state_refuses_recovery() {
    let root = tempdir().unwrap();
    let path = root.path().join(FILE);
    let node = Voter::initialize(root.path(), GROUP, 1).unwrap();
    let pristine = node.encode();
    drop(node);
    for position in 0..LENGTH {
        let mut bytes = pristine;
        bytes[position] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        assert!(Voter::open(root.path(), GROUP, 1).is_err());
    }
    std::fs::write(&path, &pristine[..LENGTH - 1]).unwrap();
    assert!(Voter::open(root.path(), GROUP, 1).is_err());
    std::fs::remove_file(path).unwrap();
    assert!(Voter::open(root.path(), GROUP, 1).is_err());
}

#[test]
fn rejects_foreign_and_invalid_ballots() {
    let root = tempdir().unwrap();
    let path = root.path();
    assert!(Voter::initialize(path, [0; 16], 1).is_err());
    assert!(Voter::initialize(path, GROUP, 4).is_err());
    let mut node = Voter::initialize(path, GROUP, 3).unwrap();
    assert!(node.vote(0, 1).is_err());
    assert!(node.vote(1, 0).is_err());
    assert!(node.vote(1, 4).is_err());
    assert!(node.vote(u64::MAX, 1).unwrap());
    assert!(majority([8; 16], u64::MAX, 1, &[&node]).is_err());
    assert!(!node.vote(1, 1).unwrap());
    assert!(!majority(GROUP, 1, 1, &[]).unwrap());
}

#[test]
fn acknowledged_vote_survives_process_loss() {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
    };
    const ENV: &str = "RUSTSEARCH_BALLOT_CHILD_FIXTURE";
    if let Some(path) = std::env::var_os(ENV) {
        let mut voter = Voter::open(Path::new(&path), GROUP, 2).unwrap();
        assert!(voter.vote(9, 3).unwrap());
        println!("confirmed-ballot");
        std::io::stdout().flush().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(10));
        panic!("child not stopped");
    }
    let dir = tempdir().unwrap();
    drop(Voter::initialize(dir.path(), GROUP, 2).unwrap());
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "ballot::tests::acknowledged_vote_survives_process_loss",
            "--nocapture",
        ])
        .env(ENV, dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(lines.any(|l| l.unwrap().ends_with("confirmed-ballot")));
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    let mut recovered = Voter::open(dir.path(), GROUP, 2).unwrap();
    assert!(!recovered.vote(9, 1).unwrap());
    assert!(recovered.vote(9, 3).unwrap());
}

#[test]
fn observing_a_newer_term_revokes_old_vote_before_next_election() {
    let root = tempdir().unwrap();
    let mut node = Voter::initialize(root.path(), GROUP, 2).unwrap();
    assert!(node.vote(1, 1).unwrap());
    node.observe(2).unwrap();
    drop(node);
    let mut node = Voter::open(root.path(), GROUP, 2).unwrap();
    assert!(!node.vote(1, 1).unwrap());
    assert!(node.vote(2, 3).unwrap());
    node.observe(2).unwrap();
    node.observe(1).unwrap();
    assert!(!node.vote(2, 2).unwrap());
    assert!(node.vote(2, 3).unwrap());
}

#[test]
fn log_freshness_precedes_vote_and_new_term_survives_rejection() {
    let root = tempdir().unwrap();
    let mut node = Voter::initialize(root.path(), GROUP, 1).unwrap();
    node.observe(4).unwrap();
    let local = LogPosition::new(4, 12).unwrap();
    assert!(
        !node
            .request_vote(5, 2, local, LogPosition::new(3, 100).unwrap())
            .unwrap()
    );
    drop(node);
    let mut node = Voter::open(root.path(), GROUP, 1).unwrap();
    assert!(!node.vote(4, 2).unwrap());
    assert!(
        !node
            .request_vote(5, 2, local, LogPosition::new(4, 11).unwrap())
            .unwrap()
    );
    assert!(node.request_vote(5, 3, local, local).unwrap());
    assert!(
        !node
            .request_vote(5, 2, local, LogPosition::new(4, 13).unwrap())
            .unwrap()
    );
    assert!(
        node.request_vote(6, 2, local, LogPosition::new(5, 10).unwrap())
            .unwrap()
    );
}

#[test]
fn invalid_log_positions_do_not_change_election_state() {
    let root = tempdir().unwrap();
    let mut node = Voter::initialize(root.path(), GROUP, 1).unwrap();
    let empty = LogPosition::new(0, 0).unwrap();
    let first = LogPosition::new(1, 1).unwrap();
    assert!(LogPosition::new(0, 1).is_err());
    assert!(LogPosition::new(1, 0).is_err());
    assert!(node.request_vote(1, 1, empty, first).is_err());
    assert!(node.request_vote(2, 2, first, empty).is_err());
    assert!(node.request_vote(1, 1, empty, empty).unwrap());
}

#[test]
fn matching_logs_require_distinct_current_voters_and_reopened_bytes() {
    use crate::journal::Journal;
    let dirs = [tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap()];
    let journals = [tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap()];
    let [mut a, mut b, mut c] =
        std::array::from_fn(|i| Voter::initialize(dirs[i].path(), GROUP, (i + 1) as u8).unwrap());
    let [mut x, mut y, mut z] =
        std::array::from_fn(|i| Journal::initialize(journals[i].path(), GROUP).unwrap());
    let zero = x.tip().unwrap();
    let empty = zero.position().unwrap();
    for voter in [&mut a, &mut b, &mut c] {
        assert!(voter.request_vote(4, 1, empty, empty).unwrap());
    }
    let tip = x.append(zero, 4, b"batch").unwrap();
    assert!(!matching_majority(GROUP, 4, 1, &[(&a, &x)]).unwrap());
    assert!(!matching_majority(GROUP, 4, 1, &[(&a, &x), (&b, &y)]).unwrap());
    assert!(matching_majority(GROUP, 4, 1, &[(&a, &x), (&b, &x)]).is_err());
    y.append(zero, 4, b"batch").unwrap();
    z.append(zero, 4, b"other").unwrap();
    assert!(matching_majority(GROUP, 4, 1, &[(&a, &x), (&b, &y)]).unwrap());
    assert!(matching_majority(GROUP, 4, 1, &[(&a, &x), (&a, &y)]).is_err());
    assert!(!matching_majority(GROUP, 4, 1, &[(&a, &x), (&c, &z)]).unwrap());
    assert!(!matching_majority(GROUP, 4, 1, &[(&a, &x), (&b, &y), (&c, &z)]).unwrap());
    drop((b, y));
    let mut b = Voter::open(dirs[1].path(), GROUP, 2).unwrap();
    let y = Journal::open(journals[1].path(), GROUP, tip).unwrap();
    assert!(matching_majority(GROUP, 4, 1, &[(&a, &x), (&b, &y)]).unwrap());
    b.observe(5).unwrap();
    assert!(!matching_majority(GROUP, 4, 1, &[(&a, &x), (&b, &y)]).unwrap());
    let pos = tip.position().unwrap();
    for voter in [&mut a, &mut b] {
        assert!(voter.request_vote(5, 2, pos, pos).unwrap());
    }
    assert!(!matching_majority(GROUP, 5, 2, &[(&a, &x), (&b, &y)]).unwrap());
}

#[test]
fn matching_logs_need_candidate_group_and_complete_history() {
    use crate::journal::Journal;
    let dirs = [tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap()];
    let journals = [tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap()];
    let [mut a, mut b, mut c] =
        std::array::from_fn(|i| Voter::initialize(dirs[i].path(), GROUP, (i + 1) as u8).unwrap());
    for voter in [&mut a, &mut b, &mut c] {
        assert!(voter.vote(2, 1).unwrap());
    }
    let mut x = Journal::initialize(journals[0].path(), GROUP).unwrap();
    let mut y = Journal::initialize(journals[1].path(), GROUP).unwrap();
    let z = Journal::initialize(journals[2].path(), [8; 16]).unwrap();
    let zero = x.tip().unwrap();
    assert!(!matching_majority(GROUP, 2, 1, &[]).unwrap());
    assert!(matching_majority(GROUP, 2, 1, &[(&a, &x), (&b, &z)]).is_err());
    let first = x.append(zero, 1, b"one").unwrap();
    y.append(zero, 1, b"two").unwrap();
    x.append(first, 2, b"end").unwrap();
    y.append(y.tip().unwrap(), 2, b"end").unwrap();
    assert!(!matching_majority(GROUP, 2, 1, &[(&a, &x), (&b, &y)]).unwrap());
    let other = tempdir().unwrap();
    let mut w = Journal::initialize(other.path(), GROUP).unwrap();
    w.append(zero, 1, b"one").unwrap();
    w.append(first, 2, b"end").unwrap();
    assert!(!matching_majority(GROUP, 2, 1, &[(&c, &x), (&b, &w)]).unwrap());
    assert!(matching_majority(GROUP, 2, 1, &[(&a, &x), (&b, &w)]).unwrap());
}
