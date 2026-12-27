//! One backup repository, on a file system or in a bucket. Files are stored
//! once under their SHA-256, so a later backup adds only segments that are
//! new. A backup exists from the moment its manifest is published, and never
//! before.
use super::{
    super::{ApiError, Result, generate_id, sync_directory, valid_name},
    remote::Remote,
    s3::hex,
};
use axum::http::StatusCode;
use ring::digest::{Context, SHA256, digest};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, TryLockError},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

const FORMAT: u32 = 1;
pub(super) const MARKER: &str = "rustsearch-repository.json";
pub(super) const MAX_MANIFEST: usize = 16 * 1024 * 1024;
pub(super) const MAX_BACKUPS: usize = 256;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    format: u32,
    id: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Hash, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Blob {
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Saved {
    pub docs: u64,
    /// Whether the index lived in a generation directory.
    pub dynamic: bool,
    pub blocked: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub import_id: Option<String>,
    pub files: Vec<Blob>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub format: u32,
    pub snapshot: String,
    pub uuid: String,
    pub version: String,
    /// Milliseconds since 1970.
    pub start: u64,
    pub end: u64,
    pub new_files: u64,
    pub new_bytes: u64,
    pub indices: BTreeMap<String, Saved>,
}

pub(super) fn is_hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Names that Tantivy gives to files of an index. Nothing with a separator.
fn is_file_name(name: &str) -> bool {
    matches!(name, "meta.json" | ".managed.json")
        || name.split_once('.').is_some_and(|(segment, kind)| {
            segment.len() == 32
                && segment.bytes().all(|b| b.is_ascii_hexdigit())
                && (1..=64).contains(&kind.len())
                && kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
                && !kind.starts_with('.')
        })
}

pub(super) fn damaged(what: &str) -> ApiError {
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "repository_exception",
        format!("{what}, the repository is damaged or was changed"),
    )
}

pub(super) fn missing(name: &str) -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "snapshot_missing_exception",
        format!("[{name}] is missing"),
    )
}

/// Copy a file, hash what passed through, and sync the copy.
pub(super) fn transfer(from: &Path, mut to: impl Write) -> Result<(String, u64)> {
    let mut file = File::open(from)?;
    let mut context = Context::new(&SHA256);
    let mut buffer = vec![0; 256 * 1024];
    let mut bytes = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        context.update(&buffer[..read]);
        to.write_all(&buffer[..read])?;
        bytes += read as u64;
    }
    Ok((hex(context.finish().as_ref()), bytes))
}

/// The object that makes a place a repository.
pub(super) fn marker() -> Result<Vec<u8>> {
    let marker = Marker {
        format: FORMAT,
        id: generate_id()?,
    };
    serde_json::to_vec(&marker).map_err(|_| ApiError::internal())
}

pub(super) fn is_marker(body: &[u8]) -> bool {
    serde_json::from_slice::<Marker>(body)
        .is_ok_and(|marker| marker.format == FORMAT && marker.id.len() == 32)
}

/// The snapshot that a file between the descriptions belongs to.
pub(super) fn manifest_name(file: &str) -> Result<String> {
    file.strip_suffix(".json")
        .filter(|name| valid_name(name))
        .map(str::to_owned)
        .ok_or_else(|| damaged("an unknown file stands between the snapshots"))
}

/// A description, and a last line that vouches for the one before it.
pub(super) fn seal(manifest: &Manifest) -> Result<Vec<u8>> {
    let mut body = serde_json::to_vec(manifest).map_err(|_| ApiError::internal())?;
    let sum = hex(digest(&SHA256, &body).as_ref());
    body.push(b'\n');
    body.extend_from_slice(sum.as_bytes());
    body.push(b'\n');
    if body.len() > MAX_MANIFEST {
        return Err(super::super::invalid("the snapshot has too many files"));
    }
    Ok(body)
}

pub(super) fn unseal(name: &str, body: &[u8]) -> Result<Manifest> {
    let text = std::str::from_utf8(body).map_err(|_| damaged("a description is not text"))?;
    // The last line vouches for the one before it.
    let (body, sum) = text
        .strip_suffix('\n')
        .and_then(|text| text.rsplit_once('\n'))
        .ok_or_else(|| damaged("a snapshot description is incomplete"))?;
    let mut context = Context::new(&SHA256);
    context.update(body.as_bytes());
    let manifest: Manifest = (hex(context.finish().as_ref()) == sum)
        .then_some(body)
        .and_then(|body| serde_json::from_str(body).ok())
        .ok_or_else(|| damaged("a snapshot description has another content"))?;
    let sound = manifest.format == FORMAT
        && manifest.snapshot == name
        && manifest.indices.iter().all(|(index, saved)| {
            let names: HashSet<&str> = saved.files.iter().map(|f| f.name.as_str()).collect();
            valid_name(index)
                && names.len() == saved.files.len()
                && names.contains("meta.json")
                && names.contains(".managed.json")
                && saved
                    .files
                    .iter()
                    .all(|file| is_file_name(&file.name) && is_hash(&file.sha256))
        });
    if !sound {
        return Err(damaged("a snapshot description is not valid"));
    }
    Ok(manifest)
}

pub(super) enum Repository {
    Disk(Disk),
    Remote(Box<Remote>),
}

impl Repository {
    /// Store one file unless the repository has its content. Returns its
    /// entry and the bytes that were added.
    pub fn store(&self, from: &Path, name: &str) -> Result<(Blob, Option<u64>)> {
        if !is_file_name(name) {
            return Err(ApiError::internal());
        }
        match self {
            Self::Disk(disk) => disk.store(from, name),
            Self::Remote(remote) => remote.store(from, name),
        }
    }

    /// Write one stored file to a new path and check its content.
    pub fn fetch(&self, blob: &Blob, to: &Path) -> Result<()> {
        match self {
            Self::Disk(disk) => disk.fetch(blob, to),
            Self::Remote(remote) => remote.fetch(blob, to),
        }
    }

    pub fn names(&self) -> Result<Vec<String>> {
        match self {
            Self::Disk(disk) => disk.names(),
            Self::Remote(remote) => remote.names(),
        }
    }

    pub fn has(&self, name: &str) -> Result<bool> {
        match self {
            Self::Disk(disk) => Ok(disk.has(name)),
            Self::Remote(remote) => remote.has(name),
        }
    }

    pub fn read(&self, name: &str) -> Result<Manifest> {
        match self {
            Self::Disk(disk) => disk.read(name),
            Self::Remote(remote) => remote.read(name),
        }
    }

    /// The commit point of a backup. Every file it names is safe first.
    pub fn publish(&self, manifest: &Manifest) -> Result<()> {
        match self {
            Self::Disk(disk) => disk.publish(manifest),
            Self::Remote(remote) => remote.publish(manifest),
        }
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        match self {
            Self::Disk(disk) => disk.remove(name),
            Self::Remote(remote) => remote.remove(name),
        }
    }

    /// Delete the files that no snapshot names. Stops without deleting
    /// anything when one description cannot be read.
    pub fn sweep(&self) -> Result<(u64, u64)> {
        let mut used = HashSet::new();
        for name in self.names()? {
            for saved in self.read(&name)?.indices.into_values() {
                used.extend(saved.files.into_iter().map(|file| file.sha256));
            }
        }
        match self {
            Self::Disk(disk) => disk.sweep(&used),
            Self::Remote(remote) => remote.sweep(&used),
        }
    }
}

pub(super) struct Disk {
    root: PathBuf,
    /// Keeps other processes out of the same directory.
    _lock: File,
}

impl Disk {
    /// Prepare an empty directory or accept one that is a repository.
    pub fn create(root: &Path) -> Result<()> {
        match root.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {
                private_directory(root)?;
                sync_directory(root.parent().ok_or_else(ApiError::internal)?)?;
            }
            _ => return Err(damaged("the location is not a directory")),
        }
        if root.join(MARKER).symlink_metadata().is_ok() {
            return Self::open(root, false).map(drop);
        }
        for entry in fs::read_dir(root)? {
            // Left behind when an earlier preparation was interrupted.
            if !matches!(entry?.file_name().to_str(), Some("files" | "snapshots")) {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "repository_exception",
                    "the location holds other files".into(),
                ));
            }
        }
        for name in ["files", "snapshots"] {
            match private_directory(&root.join(name)) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                other => other?,
            }
        }
        let mut file = tempfile::NamedTempFile::new_in(root.join("files"))?;
        file.write_all(&marker()?)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(root.join(MARKER))
            .map_err(|error| error.error)?;
        sync_directory(root)?;
        Ok(())
    }

    /// Open for reading, or alone for a change.
    pub fn open(root: &Path, change: bool) -> Result<Self> {
        if !root.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return Err(damaged("the location is gone"));
        }
        let marker = root.join(MARKER);
        let known = marker.symlink_metadata().is_ok_and(|meta| meta.is_file())
            && is_marker(&fs::read(&marker)?);
        if !known {
            return Err(damaged("the repository marker cannot be read"));
        }
        let lock = File::open(&marker)?;
        let taken = if change {
            lock.try_lock()
        } else {
            lock.try_lock_shared()
        };
        match taken {
            Ok(()) => Ok(Self {
                root: root.to_owned(),
                _lock: lock,
            }),
            Err(TryLockError::WouldBlock) => Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "concurrent_snapshot_execution_exception",
                "another operation uses this repository".into(),
            )),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn blob(&self, hash: &str) -> PathBuf {
        self.root.join("files").join(hash)
    }

    fn manifest(&self, name: &str) -> PathBuf {
        self.root.join("snapshots").join(format!("{name}.json"))
    }

    pub fn store(&self, from: &Path, name: &str) -> Result<(Blob, Option<u64>)> {
        let mut file = tempfile::NamedTempFile::new_in(self.root.join("files"))?;
        let (sha256, bytes) = transfer(from, &mut file)?;
        let target = self.blob(&sha256);
        let blob = Blob {
            name: name.to_owned(),
            sha256,
            bytes,
        };
        match target.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() == bytes => return Ok((blob, None)),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            _ => return Err(damaged("a stored file has another size")),
        }
        file.as_file().sync_all()?;
        file.persist_noclobber(&target)
            .map_err(|error| error.error)?;
        Ok((blob, Some(bytes)))
    }

    pub fn fetch(&self, blob: &Blob, to: &Path) -> Result<()> {
        let from = self.blob(&blob.sha256);
        if !from
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() == blob.bytes)
        {
            return Err(damaged("a stored file is missing or has another size"));
        }
        let mut file = File::create_new(to)?;
        if transfer(&from, &mut file)? != (blob.sha256.clone(), blob.bytes) {
            return Err(damaged("a stored file has another content"));
        }
        file.sync_all()?;
        Ok(())
    }

    pub fn names(&self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(self.root.join("snapshots"))? {
            let name = entry?.file_name();
            names.push(manifest_name(name.to_str().unwrap_or_default())?);
        }
        names.sort_unstable();
        Ok(names)
    }

    pub fn has(&self, name: &str) -> bool {
        self.manifest(name).symlink_metadata().is_ok()
    }

    pub fn read(&self, name: &str) -> Result<Manifest> {
        let path = self.manifest(name);
        match path.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_MANIFEST as u64 => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(missing(name)),
            _ => return Err(damaged("a snapshot description cannot be read")),
        }
        unseal(name, &fs::read(path)?)
    }

    pub fn publish(&self, manifest: &Manifest) -> Result<()> {
        sync_directory(&self.root.join("files"))?;
        let body = seal(manifest)?;
        // Not among the snapshots, where every file is a finished one.
        let mut file = tempfile::NamedTempFile::new_in(self.root.join("files"))?;
        file.write_all(&body)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(self.manifest(&manifest.snapshot))
            .map_err(|error| error.error)?;
        sync_directory(&self.root.join("snapshots"))?;
        Ok(())
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        match fs::remove_file(self.manifest(name)) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(missing(name)),
            other => other?,
        }
        sync_directory(&self.root.join("snapshots"))?;
        Ok(())
    }

    fn sweep(&self, used: &HashSet<String>) -> Result<(u64, u64)> {
        let (mut files, mut bytes) = (0, 0);
        for entry in fs::read_dir(self.root.join("files"))? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().unwrap_or_default();
            let meta = entry.path().symlink_metadata()?;
            // Our own names only: stored content and interrupted copies.
            if !meta.is_file()
                || used.contains(name)
                || !(is_hash(name) || name.starts_with(".tmp"))
            {
                continue;
            }
            fs::remove_file(entry.path())?;
            files += 1;
            bytes += meta.len();
        }
        sync_directory(&self.root.join("files"))?;
        Ok((files, bytes))
    }
}

/// Backups hold every document in clear text.
fn private_directory(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(name: &str, files: Vec<Blob>) -> Manifest {
        Manifest {
            format: FORMAT,
            snapshot: name.into(),
            uuid: "0".repeat(32),
            version: "test".into(),
            start: 1,
            end: 2,
            new_files: 0,
            new_bytes: 0,
            indices: [(
                "items".to_owned(),
                Saved {
                    docs: 0,
                    dynamic: false,
                    blocked: false,
                    import_id: None,
                    files,
                },
            )]
            .into(),
        }
    }

    #[test]
    fn content_is_stored_once_and_swept_when_unused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        Disk::create(&root).unwrap();
        Disk::create(&root).unwrap();
        let repo = Repository::Disk(Disk::open(&root, true).unwrap());
        // A second user of the same directory has to wait.
        assert_eq!(
            Disk::open(&root, false).err().unwrap().1,
            "concurrent_snapshot_execution_exception"
        );
        let source = dir.path().join("source");
        let put = |text: &str, name: &str| {
            fs::write(&source, text).unwrap();
            repo.store(&source, name).unwrap()
        };
        let segment = format!("{}.store", "a".repeat(32));
        let shared = put("shared", &segment);
        assert_eq!(shared.1, Some(6));
        assert_eq!(put("shared", &segment).1, None);
        let managed = put("[]", ".managed.json").0;
        for (name, meta) in [("one", "first"), ("two", "second")] {
            let meta = put(meta, "meta.json").0;
            let files = vec![meta, managed.clone(), shared.0.clone()];
            repo.publish(&manifest(name, files)).unwrap();
        }
        // Taken names stay what they are.
        assert!(repo.publish(&manifest("one", vec![])).is_err());
        assert_eq!(repo.names().unwrap(), ["one", "two"]);
        put("orphan", &segment);
        assert_eq!(repo.sweep().unwrap(), (1, 6));
        repo.remove("one").unwrap();
        assert_eq!(repo.sweep().unwrap(), (1, 5));
        assert_eq!(repo.remove("one").err().unwrap().0, StatusCode::NOT_FOUND);
        let to = dir.path().join("copy");
        repo.fetch(&shared.0, &to).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"shared");
        // A changed file is refused, also at the same length.
        fs::write(root.join("files").join(&shared.0.sha256), "Shared").unwrap();
        fs::remove_file(&to).unwrap();
        assert!(repo.fetch(&shared.0, &to).is_err());
        // A changed description too, and then nothing is swept.
        let path = root.join("snapshots/two.json");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("\"docs\":0", "\"docs\":1")).unwrap();
        assert!(repo.read("two").is_err());
        assert!(repo.sweep().is_err());
        assert!(root.join("files").join(&managed.sha256).exists());
    }

    #[test]
    fn only_an_empty_directory_becomes_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("notes.txt"), "mine").unwrap();
        assert!(Disk::create(dir.path()).is_err());
        assert!(Disk::open(dir.path(), false).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn names_of_index_files_hold_no_path() {
        let id = "0123456789abcdef0123456789abcdef";
        for good in ["meta.json", ".managed.json"] {
            assert!(is_file_name(good));
        }
        for good in ["idx", "fast", "12.del", "store"] {
            assert!(is_file_name(&format!("{id}.{good}")));
        }
        for bad in ["", "..", "../x", "CURRENT", "a.idx"] {
            assert!(!is_file_name(bad));
        }
        for bad in ["", ".", "../x", "a/b", "a\\b"] {
            assert!(!is_file_name(&format!("{id}.{bad}")));
        }
    }
}
