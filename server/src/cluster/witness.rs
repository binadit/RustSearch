//! An optional file outside the data directory that knows how far this
//! member came. A directory put back from an older copy then does not start,
//! also when the leader that heard its confirmations is gone. The file says
//! nothing about the data itself.
use super::{Failure, NodeId, Position};
use crate::consensus::Hard;
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

/// In the data directory: from now on it opens only with its witness.
const MARKER: &str = ".cluster-witnessed";
const RECORD: usize = 85;
/// Two alternating records, apart, so that a torn write hits one of them.
const SLOT: u64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Seen {
    sequence: u64,
    group: [u8; 16],
    id: NodeId,
    identity: [u8; 32],
    hard: Hard,
    last: Position,
}

impl Seen {
    fn encode(&self) -> [u8; RECORD] {
        let mut bytes = [0; RECORD];
        bytes[..4].copy_from_slice(b"RSW1");
        bytes[4..12].copy_from_slice(&self.sequence.to_be_bytes());
        bytes[12..28].copy_from_slice(&self.group);
        bytes[28] = self.id;
        bytes[29..61].copy_from_slice(&self.identity);
        // Terms and positions stay far below 2^56.
        bytes[61..69].copy_from_slice(&self.hard.term.to_be_bytes());
        bytes[61] = self.hard.vote.unwrap_or(0);
        bytes[69..77].copy_from_slice(&self.last.term.to_be_bytes());
        bytes[77..85].copy_from_slice(&self.last.index.to_be_bytes());
        bytes
    }

    fn decode(bytes: &[u8; RECORD]) -> Option<Self> {
        let number = |at: usize| -> Option<u64> {
            Some(u64::from_be_bytes(bytes[at..at + 8].try_into().ok()?))
        };
        (&bytes[..4] == b"RSW1").then_some(())?;
        Some(Self {
            sequence: number(4)?,
            group: bytes[12..28].try_into().ok()?,
            id: bytes[28],
            identity: bytes[29..61].try_into().ok()?,
            hard: Hard {
                term: number(61)? & (u64::MAX >> 8),
                vote: Some(bytes[61]).filter(|vote| *vote != 0),
            },
            last: Position {
                term: number(69)?,
                index: number(77)?,
            },
        })
    }

    /// Whether a member that recorded this can hold that state now. Entries
    /// that a new leader replaced come with a newer term.
    fn allows(&self, hard: Hard, last: Position) -> bool {
        let voted = hard.term > self.hard.term
            || hard.term == self.hard.term
                && (self.hard.vote.is_none() || self.hard.vote == hard.vote);
        voted && (last.term, last.index) >= (self.last.term, self.last.index)
    }
}

pub(super) struct Witness {
    file: File,
    seen: Seen,
}

impl Witness {
    /// Compare what the data directory holds with what this member said it
    /// held. `path` is `None` for a member without a witness.
    pub(super) fn open(
        path: Option<&Path>,
        dir: &Path,
        (group, id, identity): ([u8; 16], NodeId, &str),
        hard: Hard,
        last: Position,
    ) -> std::result::Result<Option<Self>, Failure> {
        let marker = dir.join(MARKER);
        let marked = marker.symlink_metadata().is_ok();
        let Some(path) = path else {
            if marked {
                return Err("this member has a witness file, name it in the cluster file".into());
            }
            return Ok(None);
        };
        // A bare file name has an empty parent.
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        let place = parent
            .unwrap_or(Path::new("."))
            .canonicalize()
            .map_err(|_| "the directory of the witness file does not exist")?;
        if place.starts_with(dir.canonicalize()?) {
            return Err("the witness file must lie outside the data directory".into());
        }
        let identity = <[u8; 32]>::try_from(identity.as_bytes())?;
        let now = Seen {
            sequence: 0,
            group,
            id,
            identity,
            hard,
            last,
        };
        let present = match path.symlink_metadata() {
            Ok(meta) if meta.is_file() => true,
            Ok(_) => return Err("the witness must be a regular file".into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        if !present {
            if marked {
                return Err("the witness file of this member is missing, so its directory can be an older copy. Replace the member".into());
            }
            let mut file = tempfile::Builder::new()
                .prefix(".witness-")
                .tempfile_in(&place)?;
            write(file.as_file_mut(), &now)?;
            file.as_file().sync_all()?;
            file.persist_noclobber(path)?;
            crate::publication::sync(&place)?;
        }
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        let seen = read(&mut file)?.ok_or("the witness file is damaged")?;
        if (seen.group, seen.id, seen.identity) != (group, id, identity) {
            return Err("the witness file belongs to another member or directory".into());
        }
        if !seen.allows(hard, last) {
            return Err("this data directory is older than what this member confirmed, as after restoring a copy. Start the current directory or replace the member".into());
        }
        if !marked {
            File::create(&marker)?.sync_all()?;
            crate::publication::sync(dir)?;
        }
        let mut witness = Self { file, seen };
        witness.record(hard, last)?;
        Ok(Some(witness))
    }

    /// Before the log is saved: entries that are about to be replaced were
    /// never confirmed by a majority. Forget them first, or a crash halfway
    /// would look like an older copy.
    pub(super) fn before(&mut self, last: Position) -> io::Result<()> {
        if (last.term, last.index) < (self.seen.last.term, self.seen.last.index) {
            self.record(self.seen.hard, last)?;
        }
        Ok(())
    }

    /// After the log is saved and before any peer hears of it.
    pub(super) fn record(&mut self, hard: Hard, last: Position) -> io::Result<()> {
        if (self.seen.hard, self.seen.last) == (hard, last) {
            return Ok(());
        }
        let next = Seen {
            sequence: self.seen.sequence + 1,
            hard,
            last,
            ..self.seen
        };
        write(&mut self.file, &next)?;
        self.file.sync_data()?;
        self.seen = next;
        Ok(())
    }
}

fn write(file: &mut File, seen: &Seen) -> io::Result<()> {
    let mut bytes = seen.encode().to_vec();
    bytes.extend_from_slice(&crc32fast::hash(&bytes).to_be_bytes());
    file.seek(SeekFrom::Start(seen.sequence % 2 * SLOT))?;
    file.write_all(&bytes)
}

/// The newest intact record.
fn read(file: &mut File) -> io::Result<Option<Seen>> {
    let mut all = Vec::new();
    file.seek(SeekFrom::Start(0))?;
    file.take(2 * SLOT).read_to_end(&mut all)?;
    let record = |at: usize| -> Option<Seen> {
        let bytes = all.get(at..at + RECORD + 4)?;
        let (body, sum) = bytes.split_at(RECORD);
        (crc32fast::hash(body).to_be_bytes() == sum)
            .then(|| Seen::decode(body.try_into().ok()?))
            .flatten()
    };
    Ok([record(0), record(SLOT as usize)]
        .into_iter()
        .flatten()
        .max_by_key(|seen| seen.sequence))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const GROUP: [u8; 16] = [7; 16];
    const NAME: &str = "0123456789abcdef0123456789abcdef";

    fn hard(term: u64, vote: Option<NodeId>) -> Hard {
        Hard { term, vote }
    }

    fn at(term: u64, index: u64) -> Position {
        Position { term, index }
    }

    fn open(
        path: &Path,
        dir: &Path,
        hard: Hard,
        last: Position,
    ) -> std::result::Result<Witness, String> {
        Witness::open(Some(path), dir, (GROUP, 2, NAME), hard, last)
            .map(Option::unwrap)
            .map_err(|error| error.to_string())
    }

    #[test]
    fn an_older_directory_is_refused() {
        let (dir, side) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (dir, path) = (dir.path(), side.path().join("witness"));
        let mut witness = open(&path, dir, hard(0, None), at(0, 0)).unwrap();
        for index in 1..=5 {
            witness.record(hard(3, Some(1)), at(3, index)).unwrap();
        }
        drop(witness);
        for (state, last) in [
            (hard(3, Some(1)), at(3, 4)),
            (hard(2, Some(1)), at(3, 5)),
            (hard(3, None), at(3, 5)),
            (hard(3, Some(2)), at(3, 5)),
            (hard(4, None), at(2, 9)),
        ] {
            let error = open(&path, dir, state, last).err().unwrap();
            assert!(error.contains("older"), "{state:?} {last:?} {error}");
        }
        // Saved in the directory just before a crash, but not here.
        drop(open(&path, dir, hard(3, Some(1)), at(3, 6)).unwrap());
        assert!(open(&path, dir, hard(3, Some(1)), at(3, 5)).is_err());
        // A new leader replaces a longer end that nobody confirmed.
        let mut witness = open(&path, dir, hard(5, None), at(3, 6)).unwrap();
        witness.before(at(3, 4)).unwrap();
        drop(witness);
        drop(open(&path, dir, hard(5, None), at(3, 6)).unwrap());
        let mut witness = open(&path, dir, hard(5, None), at(3, 6)).unwrap();
        witness.before(at(3, 4)).unwrap();
        drop(witness);
        drop(open(&path, dir, hard(5, None), at(3, 4)).unwrap());
    }

    #[test]
    fn a_witness_cannot_be_left_out_or_exchanged() {
        let (dir, side) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (dir, path) = (dir.path(), side.path().join("witness"));
        let (state, last) = (hard(1, None), at(1, 1));
        assert!(open(&dir.join("inside"), dir, state, last).is_err());
        assert!(!dir.join(MARKER).exists());
        drop(open(&path, dir, state, last).unwrap());
        assert!(Witness::open(None, dir, (GROUP, 2, NAME), state, last).is_err());
        for (group, id, name) in [
            ([8; 16], 2, NAME.to_owned()),
            (GROUP, 3, NAME.to_owned()),
            (GROUP, 2, NAME.replace('0', "1")),
        ] {
            assert!(Witness::open(Some(&path), dir, (group, id, &name), state, last).is_err());
        }
        fs::rename(&path, side.path().join("elsewhere")).unwrap();
        let error = open(&path, dir, state, last).err().unwrap();
        assert!(error.contains("missing"));
        assert!(!path.exists());
        // A bare name lies in the working directory, here without a file.
        let bare = Path::new("absent-witness-of-a-test");
        let error = open(bare, dir, state, last).err().unwrap();
        assert!(error.contains("missing"), "{error}");
        let fresh = tempfile::tempdir().unwrap();
        let without = Witness::open(None, fresh.path(), (GROUP, 2, NAME), state, last);
        assert!(without.unwrap().is_none());
    }

    #[test]
    fn a_torn_record_leaves_the_one_before() {
        let (dir, side) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (dir, path) = (dir.path(), side.path().join("witness"));
        let state = hard(1, None);
        let mut witness = open(&path, dir, state, at(1, 1)).unwrap();
        witness.record(state, at(1, 2)).unwrap();
        witness.record(state, at(1, 3)).unwrap();
        assert_eq!(witness.seen.sequence, 2);
        drop(witness);
        let whole = fs::read(&path).unwrap();
        for byte in 0..RECORD + 4 {
            let mut torn = whole.clone();
            torn[byte] ^= 1;
            fs::write(&path, &torn).unwrap();
            let seen = read(&mut File::open(&path).unwrap()).unwrap().unwrap();
            assert_eq!((seen.sequence, seen.last), (1, at(1, 2)));
        }
        fs::write(&path, vec![0; 8192]).unwrap();
        assert!(open(&path, dir, state, at(1, 3)).is_err());
    }
}
