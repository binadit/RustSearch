use super::*;
use tempfile::tempdir;
const GROUP: [u8; 16] = [5; 16];

#[test]
fn guarded_append_preserves_earlier_checkpoints() {
    let root = tempdir().unwrap();
    let dir = root.path();
    let mut log = Journal::initialize(dir, GROUP).unwrap();
    let zero = log.tip().unwrap();
    let first = log.append(zero, 2, b"one").unwrap();
    assert!(log.append(zero, 2, b"duplicate").is_err());
    assert!(log.append(first, 1, b"stale").is_err());
    assert!(Journal::open(dir, GROUP, first).is_err());
    let last = log.append(first, 3, b"two").unwrap();
    drop(log);
    assert!(Journal::initialize(dir, GROUP).is_err());
    assert!(Journal::open(dir, [6; 16], first).is_err());
    let reopened = Journal::open(dir, GROUP, first).unwrap();
    assert_eq!(reopened.tip().unwrap(), last);
    assert_eq!(
        reopened.records_through(first).unwrap().collect::<Vec<_>>(),
        [b"one"]
    );
    assert!(
        reopened
            .records_through(Checkpoint {
                crc: first.crc ^ 1,
                ..first
            })
            .is_err()
    );
    assert_eq!(reopened.records_through(zero).unwrap().count(), 0);
    assert_eq!(
        reopened.records().unwrap().collect::<Vec<_>>(),
        vec![&b"one"[..], &b"two"[..]]
    );
}

#[test]
fn detect_damage_gap_and_missing_acknowledged_tail() {
    let root = tempdir().unwrap();
    let dir = root.path();
    let mut log = Journal::initialize(dir, GROUP).unwrap();
    let zero = log.tip().unwrap();
    let first = log.append(zero, 1, b"alpha").unwrap();
    let last = log.append(first, 1, b"omega").unwrap();
    drop(log);
    let path = dir.join(name(1));
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(Journal::open(dir, GROUP, zero).is_err());
    std::fs::write(&path, &bytes).unwrap();
    let tail = dir.join(name(2));
    std::fs::remove_file(&tail).unwrap();
    assert!(Journal::open(dir, GROUP, last).is_err());
    for i in 0..bytes.len() {
        let mut damaged = bytes.clone();
        damaged[i] ^= 1;
        std::fs::write(&path, damaged).unwrap();
        assert!(Journal::open(dir, GROUP, zero).is_err());
    }
}

#[test]
fn replay_only_on_fresh_targets() {
    use rustsearch_core::{FieldType, Index};
    let root = tempdir().unwrap();
    let dir = root.path();
    let mut log = Journal::initialize(dir, GROUP).unwrap();
    let zero = log.tip().unwrap();
    assert!(log.append(zero, 1, b"").is_err());
    assert!(log.append(zero, 1, &vec![1; MAX_PAYLOAD + 1]).is_err());
    let first = log
        .append(zero, 1, br#"[["a",{"qty":1},1],["b",{"qty":2},1]]"#)
        .unwrap();
    let end = log
        .append(first, 2, br#"[["a",{"qty":3},2],["b",null,2]]"#)
        .unwrap();
    drop(log);
    std::fs::write(dir.join(".pending-crash"), b"incomplete").unwrap();
    let log = Journal::open(dir, GROUP, end).unwrap();
    assert!(log.tip().unwrap().position().unwrap() == LogPosition::new(2, 2).unwrap());
    for (limit, qty, through) in [(1, 1, first), (2, 3, end)] {
        let target = tempdir().unwrap();
        let db =
            Index::create(target.path(), [("qty".to_owned(), FieldType::Long)].into()).unwrap();
        for batch in log.records_through(through).unwrap() {
            let results = db
                .write_versioned(serde_json::from_slice(batch).unwrap(), false)
                .unwrap();
            assert_eq!(results, vec![None, None]);
        }
        drop(db);
        let db = Index::open(target.path()).unwrap();
        let (source, _, version) = db.get_revision("a").unwrap().unwrap();
        assert_eq!(source["qty"], qty);
        assert_eq!(version, limit as u64);
        assert_eq!(db.num_docs(), 3 - limit as u64);
        assert_eq!(db.deleted_version("b").unwrap(), (limit == 2).then_some(2));
    }
}
