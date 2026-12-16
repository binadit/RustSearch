#![cfg(unix)]
use rustsearch_server::{
    ballot::{Voter, matching_majority},
    journal::{Checkpoint, Journal},
};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
};
const GROUP: [u8; 16] = [31; 16];

fn participant(path: &Path, id: u8) {
    let mut node = Voter::initialize(&path.join("vote"), GROUP, id).unwrap();
    let mut log = Journal::initialize(&path.join("data"), GROUP).unwrap();
    let zero = log.tip().unwrap();
    let empty = zero.position().unwrap();
    assert!(node.request_vote(1, 1, empty, empty).unwrap());
    let first = log.append(zero, 1, b"first").unwrap();
    println!("confirmed-{}", serde_json::to_string(&first).unwrap());
    std::io::stdout().flush().unwrap();
    let mut command = String::new();
    std::io::stdin().read_line(&mut command).unwrap();
    assert_eq!(command, "second\n");
    let second = log.append(first, 1, b"second").unwrap();
    println!("confirmed-{}", serde_json::to_string(&second).unwrap());
}

struct Worker {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
}

impl Worker {
    fn append_second(&mut self) -> Checkpoint {
        self.child
            .stdin
            .take()
            .unwrap()
            .write_all(b"second\n")
            .unwrap();
        receive(&mut self.reader)
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn receive(reader: &mut impl BufRead) -> Checkpoint {
    reader
        .lines()
        .find_map(|line| {
            let line = line.unwrap();
            let (_, json) = line.split_once("confirmed-")?;
            Some(serde_json::from_str(json).unwrap())
        })
        .expect("missing checkpoint")
}

#[test]
#[ignore = "uses three private processes and interrupts the lagging one"]
fn lose_one_writer() {
    const ROOT: &str = "RUSTSEARCH_LOCAL_PARTITION_FIXTURE";
    if let Some(path) = std::env::var_os(ROOT) {
        let id = std::env::var("RUSTSEARCH_LOCAL_PARTITION_ID")
            .unwrap()
            .parse()
            .unwrap();
        participant(Path::new(&path), id);
        return;
    }
    let dirs = [
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    ];
    let mut workers: Vec<_> = dirs
        .iter()
        .enumerate()
        .map(|(i, dir)| {
            for sub in ["vote", "data"] {
                std::fs::create_dir(dir.path().join(sub)).unwrap();
            }
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "lose_one_writer", "--nocapture"])
                .env(ROOT, dir.path())
                .env("RUSTSEARCH_LOCAL_PARTITION_ID", (i + 1).to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let reader = BufReader::new(child.stdout.take().unwrap());
            Worker { child, reader }
        })
        .collect();
    let first = receive(&mut workers[0].reader);
    for worker in &mut workers[1..] {
        assert_eq!(receive(&mut worker.reader), first);
    }
    let second = workers[0].append_second();
    // Stop the lagging worker between the two receipts for the second batch.
    workers[2].child.kill().unwrap();
    assert!(!workers[2].child.wait().unwrap().success());
    assert_eq!(workers[1].append_second(), second);
    for worker in &mut workers[..2] {
        assert!(worker.child.wait().unwrap().success());
    }
    let [(mut a, x), (mut b, y), (c, mut z)] = std::array::from_fn(|i| {
        let path = dirs[i].path();
        (
            Voter::open(&path.join("vote"), GROUP, (i + 1) as u8).unwrap(),
            Journal::open(
                &path.join("data"),
                GROUP,
                if i == 2 { first } else { second },
            )
            .unwrap(),
        )
    });
    let all = [(&a, &x), (&b, &y), (&c, &z)];
    assert!(!matching_majority(GROUP, 1, 1, &all[..1]).unwrap());
    assert!(matching_majority(GROUP, 1, 1, &all[..2]).unwrap());
    assert!(!matching_majority(GROUP, 1, 1, &all).unwrap());
    let stale = z.tip().unwrap().position().unwrap();
    for voter in [&mut a, &mut b] {
        assert!(
            !voter
                .request_vote(2, 3, second.position().unwrap(), stale)
                .unwrap()
        );
    }
    assert_eq!(z.append(first, 1, b"second").unwrap(), second);
    assert!(!matching_majority(GROUP, 1, 1, &[(&a, &x), (&b, &y), (&c, &z)]).unwrap());
    assert!(x.records().unwrap().eq(z.records().unwrap()));
}
