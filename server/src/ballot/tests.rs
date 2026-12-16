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
