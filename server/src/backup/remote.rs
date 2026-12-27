//! The same repository in a bucket. An object appears as a whole or not at
//! all, so a snapshot exists from the moment its description is stored. A
//! lock object that only its holder can renew keeps other servers from
//! changing the repository, which needs a store with conditional writes.
use super::super::{ApiError, Result, generate_id, invalid};
use super::{
    s3::{Call, Client, DEADLINE, Free, Reply, Watch, elements, escape, failed, hex, unescape},
    store::{self, Blob, Manifest, damaged, is_hash, transfer},
};
use axum::http::StatusCode;
use ring::digest::{Context, SHA256, digest};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Seek, Write},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant, SystemTime},
};

const LOCK: &str = "lock.json";
const PROBE: &str = "lock-probe.json";
const FILES: &str = "files/";
const SNAPSHOTS: &str = "snapshots/";
/// Files above this size travel in parts of at least this size.
const PART: u64 = 8 * 1024 * 1024;
const MAX_PART: u64 = 64 * 1024 * 1024;
const MAX_PARTS: u64 = 10_000;
/// The holder proves again that it holds the lock after this time.
const RENEW: Duration = Duration::from_secs(60);
/// A lock that nobody renewed for this long is up for grabs. Far above the
/// time between a proof and the end of the request that relies on it.
const STALE: Duration = Duration::from_secs(600);
/// Connecting may take this long after the proof.
const SLACK: Duration = Duration::from_secs(60);
const _: () =
    assert!(STALE.as_secs() > RENEW.as_secs() + SLACK.as_secs() + DEADLINE.as_secs() + 60);
const PAGES: usize = 10_000;

/// A name below the repository and its size.
type Listed = (String, u64);

/// A moment by two clocks. One stops while a machine sleeps, the other can
/// be set. The larger age counts.
#[derive(Clone, Copy)]
struct Moment(Instant, SystemTime);

impl Moment {
    fn now() -> Self {
        Self(Instant::now(), SystemTime::now())
    }
    fn age(&self) -> Duration {
        let wall = self.1.elapsed().unwrap_or(Duration::MAX);
        self.0.elapsed().max(wall)
    }
}

struct Held {
    etag: String,
    turn: u64,
    at: Moment,
    lost: bool,
}

struct Lease {
    owner: String,
    held: Mutex<Held>,
    /// Whether a change got lost that would harm the next holder if the
    /// store carried it out late.
    doubt: AtomicBool,
}

pub(super) struct Remote {
    client: Client,
    /// Ends in a slash.
    base: String,
    lease: Option<Lease>,
}

/// Lets a change out only as long as the lock is ours.
struct Holder<'a>(&'a Remote);

impl Watch for Holder<'_> {
    fn before(&self) -> Result<()> {
        self.0.renew()
    }
    fn fresh(&self) -> bool {
        let lease = self.0.lease.as_ref();
        lease.is_some_and(|lease| {
            let held = lease.held.lock();
            held.is_ok_and(|held| !held.lost && held.at.age() < RENEW + SLACK)
        })
    }
    fn unknown(&self, call: &Call) {
        let below = call.key.strip_prefix(&self.0.base).unwrap_or_default();
        // Stored content and parts of it do no harm later.
        let harmful =
            (call.method == "DELETE" && call.query.is_empty()) || below.starts_with(SNAPSHOTS);
        if harmful && let Some(lease) = &self.0.lease {
            lease.doubt.store(true, Relaxed);
        }
    }
}

fn busy(reason: &str) -> ApiError {
    ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "concurrent_snapshot_execution_exception",
        reason.into(),
    )
}

fn unexpected(reply: &Reply) -> ApiError {
    failed(reply.reason())
}

/// Never the same text twice, because some stores derive the tag from it.
fn claim(owner: &str, turn: u64, free: bool) -> Vec<u8> {
    let text = json!({"owner": owner, "turn": turn, "free": free}).to_string();
    text.into_bytes()
}

impl Remote {
    fn at(client: Client, location: &str) -> Self {
        let base = format!("{}{location}/", client.prefix);
        Self {
            client,
            base,
            lease: None,
        }
    }

    /// Prepare an empty place or accept one that is a repository. Reading
    /// rights are enough for the second.
    pub fn create(client: Client, location: &str) -> Result<()> {
        let mut new = Self::at(client, location);
        if new.marked()? {
            return Ok(());
        }
        let (found, _) = new.page("", None)?;
        // Left behind when an earlier preparation was interrupted.
        if found.iter().any(|(key, _)| key != LOCK && key != PROBE) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "repository_exception",
                "the location holds other objects".into(),
            ));
        }
        new.lock()?;
        new.check_conditions()?;
        let marker = store::marker()?;
        if new
            .swap(store::MARKER, "if-none-match", "*", &marker)?
            .is_none()
            && !new.marked()?
        {
            return Err(damaged("the repository marker changed"));
        }
        Ok(())
    }

    /// Without conditional writes two servers could both hold the lock. Some
    /// stores check a tag only when the object exists.
    fn check_conditions(&self) -> Result<()> {
        let other = claim("nobody", 0, false);
        for (key, name, value) in [
            (LOCK, "if-none-match", "*"),
            (LOCK, "if-match", "\"0\""),
            (PROBE, "if-match", "\"0\""),
        ] {
            if self.swap(key, name, value, &other)?.is_some() {
                if key == PROBE {
                    self.delete(PROBE)?;
                }
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "repository_exception",
                    "this S3 store ignores conditional writes, which repositories need".into(),
                ));
            }
        }
        Ok(())
    }

    /// Open for reading, or alone for a change.
    pub fn open(client: Client, location: &str, change: bool) -> Result<Self> {
        let mut opened = Self::at(client, location);
        if !opened.marked()? {
            return Err(damaged("the repository marker is gone"));
        }
        if change {
            opened.lock()?;
        }
        Ok(opened)
    }

    fn marked(&self) -> Result<bool> {
        let reply = self.get(store::MARKER, None, 4096)?;
        match reply.status {
            404 if reply.code() == "NoSuchBucket" => Err(unexpected(&reply)),
            404 => Ok(false),
            200 if store::is_marker(&reply.body) => Ok(true),
            200 => Err(damaged("the repository marker cannot be read")),
            _ => Err(unexpected(&reply)),
        }
    }

    fn get(&self, key: &str, range: Option<(u64, u64)>, limit: usize) -> Result<Reply> {
        let range = range.map(|(from, to)| ("range", format!("bytes={from}-{to}")));
        let call = Call {
            method: "GET",
            key: &format!("{}{key}", self.base),
            query: &[],
            headers: range.as_slice(),
            body: b"",
            limit,
        };
        self.client.send(&call, &Free)
    }

    /// Send a change, and prove before each attempt that it is still ours
    /// to make.
    fn change(
        &self,
        method: &'static str,
        key: &str,
        query: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Reply> {
        let call = Call {
            method,
            key: &format!("{}{key}", self.base),
            query,
            headers: &[],
            body,
            limit: 1 << 20,
        };
        self.client.send(&call, &Holder(self))
    }

    /// Write an object under a condition. Returns its new tag, or None when
    /// the condition did not hold. An attempt whose answer got lost can
    /// have worked, and then the object is what we wrote.
    fn swap(
        &self,
        key: &str,
        name: &'static str,
        value: &str,
        body: &[u8],
    ) -> Result<Option<String>> {
        let headers = [(name, value.to_owned())];
        let call = Call {
            method: "PUT",
            key: &format!("{}{key}", self.base),
            query: &[],
            headers: &headers,
            body,
            limit: 65536,
        };
        let watch: &dyn Watch = if key == LOCK { &Free } else { &Holder(self) };
        let reply = self.client.send(&call, watch)?;
        let tag = |reply: &Reply| {
            let tag = reply.header("etag").filter(|tag| !tag.is_empty());
            tag.map(str::to_owned)
                .ok_or_else(|| failed("the S3 store returned no ETag".into()))
        };
        match reply.status {
            200 => tag(&reply).map(Some),
            // A missing object cannot match either.
            412 | 404 if reply.code() != "NoSuchBucket" => {
                // An object of another length is not ours.
                let head = self.head(key)?;
                if head.is_none_or(|bytes| bytes != body.len() as u64) {
                    return Ok(None);
                }
                let found = self.get(key, None, body.len())?;
                match found.status {
                    200 if found.body == body => tag(&found).map(Some),
                    200 | 404 => Ok(None),
                    _ => Err(unexpected(&found)),
                }
            }
            _ => Err(unexpected(&reply)),
        }
    }

    /// The lock object is never deleted, only marked as free. So a tag from
    /// before can never match again.
    fn lock(&mut self) -> Result<()> {
        const TAKEN: &str = "another operation uses this repository, or one was interrupted less than 10 minutes ago";
        let owner = generate_id()?;
        let body = claim(&owner, 1, false);
        let holder = self.get(LOCK, None, 4096)?;
        let at = Moment::now();
        let etag = match (holder.status, holder.header("etag")) {
            (404, _) => self.swap(LOCK, "if-none-match", "*", &body)?,
            (200, Some(tag)) => {
                let free = serde_json::from_slice::<Value>(&holder.body)
                    .is_ok_and(|claim| claim["free"] == true);
                let age = holder.age();
                if free || age.is_some_and(|age| age > STALE) {
                    self.swap(LOCK, "if-match", tag, &body)?
                } else if age.is_none() {
                    return Err(failed("the S3 store returned no dates".into()));
                } else {
                    None
                }
            }
            _ => return Err(unexpected(&holder)),
        };
        let etag = etag.ok_or_else(|| busy(TAKEN))?;
        self.lease = Some(Lease {
            owner,
            held: Mutex::new(Held {
                etag,
                turn: 1,
                at,
                lost: false,
            }),
            doubt: AtomicBool::new(false),
        });
        Ok(())
    }

    /// Fails when another server took the lock. As long as this succeeds
    /// nobody else ever held it, however long local work took.
    fn renew(&self) -> Result<()> {
        const GONE: &str = "another server took over this repository, nothing more was changed";
        let lease = self.lease.as_ref().ok_or_else(ApiError::internal)?;
        let mut held = lease.held.lock().map_err(|_| ApiError::internal())?;
        // A store that stumbles can take longer than one proof lasts.
        for _ in 0..3 {
            if held.lost {
                return Err(busy(GONE));
            }
            if held.at.age() < RENEW {
                return Ok(());
            }
            let at = Moment::now();
            let turn = held.turn + 1;
            let body = claim(&lease.owner, turn, false);
            match self.swap(LOCK, "if-match", &held.etag, &body)? {
                Some(etag) => {
                    *held = Held {
                        etag,
                        turn,
                        at,
                        lost: false,
                    }
                }
                None => held.lost = true,
            }
        }
        if held.lost {
            return Err(busy(GONE));
        }
        if held.at.age() < RENEW {
            return Ok(());
        }
        Err(busy("the S3 store is too slow to keep its lock"))
    }

    /// The size of an object.
    fn head(&self, key: &str) -> Result<Option<u64>> {
        let call = Call {
            method: "HEAD",
            key: &format!("{}{key}", self.base),
            query: &[],
            headers: &[],
            body: b"",
            limit: 0,
        };
        let reply = self.client.send(&call, &Free)?;
        match reply.status {
            404 => Ok(None),
            200 => reply
                .header("content-length")
                .and_then(|size| size.parse().ok())
                .map(Some)
                .ok_or_else(|| failed("the S3 store returned no size".into())),
            _ => Err(unexpected(&reply)),
        }
    }

    pub fn store(&self, from: &Path, name: &str) -> Result<(Blob, Option<u64>)> {
        // Files that are known already need no change that would renew.
        self.renew()?;
        let (sha256, bytes) = transfer(from, std::io::sink())?;
        let key = format!("{FILES}{sha256}");
        let blob = Blob {
            name: name.to_owned(),
            sha256,
            bytes,
        };
        match self.head(&key)? {
            Some(size) if size == bytes => return Ok((blob, None)),
            Some(_) => return Err(damaged("a stored file has another size")),
            None => {}
        }
        let mut file = File::open(from)?;
        if bytes > PART {
            self.upload(&mut file, &key, &blob)?;
        } else {
            let mut body = Vec::new();
            file.take(PART + 1).read_to_end(&mut body)?;
            if hex(digest(&SHA256, &body).as_ref()) != blob.sha256 {
                return Err(ApiError::internal());
            }
            let reply = self.change("PUT", &key, &[], &body)?;
            if reply.status != 200 {
                return Err(unexpected(&reply));
            }
        }
        Ok((blob, Some(bytes)))
    }

    /// Nothing is visible under the name before the last request.
    fn upload(&self, file: &mut File, key: &str, blob: &Blob) -> Result<()> {
        let size = blob.bytes.div_ceil(MAX_PARTS).max(PART);
        if size > MAX_PART {
            return Err(invalid("an index file exceeds 625 GiB"));
        }
        let reply = self.change("POST", key, &[("uploads", "")], b"")?;
        let id = elements(reply.text(), "UploadId")
            .next()
            .and_then(unescape)
            .filter(|id| reply.status == 200 && !id.is_empty())
            .ok_or_else(|| unexpected(&reply))?;
        let result = self.parts(file, key, blob, &id, size);
        if result.is_err() {
            // Best effort. A cleanup finds what stays behind.
            let _ = self.abort(key, &id);
        }
        result
    }

    fn parts(&self, file: &mut File, key: &str, blob: &Blob, id: &str, size: u64) -> Result<()> {
        file.rewind()?;
        let mut context = Context::new(&SHA256);
        let mut list = String::from("<CompleteMultipartUpload>");
        let mut body = Vec::new();
        for part in 1..=blob.bytes.div_ceil(size) {
            body.clear();
            Read::by_ref(file).take(size).read_to_end(&mut body)?;
            context.update(&body);
            let number = part.to_string();
            let query = [("partNumber", number.as_str()), ("uploadId", id)];
            let reply = self.change("PUT", key, &query, &body)?;
            let tag = reply
                .header("etag")
                .filter(|_| reply.status == 200)
                .ok_or_else(|| unexpected(&reply))?;
            list += &format!(
                "<Part><PartNumber>{part}</PartNumber><ETag>{}</ETag></Part>",
                escape(tag)
            );
        }
        if hex(context.finish().as_ref()) != blob.sha256 {
            return Err(ApiError::internal());
        }
        list += "</CompleteMultipartUpload>";
        let reply = self.change("POST", key, &[("uploadId", id)], list.as_bytes())?;
        let done = reply.status == 200 && reply.text().contains("<CompleteMultipartUploadResult");
        // The upload is unknown when an earlier attempt completed it and
        // only its answer got lost.
        if done || (reply.status == 404 && self.head(key)? == Some(blob.bytes)) {
            return Ok(());
        }
        Err(unexpected(&reply))
    }

    fn abort(&self, key: &str, id: &str) -> Result<()> {
        let reply = self.change("DELETE", key, &[("uploadId", id)], b"")?;
        match reply.status {
            200 | 204 | 404 => Ok(()),
            _ => Err(unexpected(&reply)),
        }
    }

    /// Read in pieces, so that a lost connection costs one piece.
    pub fn fetch(&self, blob: &Blob, to: &Path) -> Result<()> {
        let key = format!("{FILES}{}", blob.sha256);
        let mut file = File::create_new(to)?;
        let mut context = Context::new(&SHA256);
        let mut at = 0;
        loop {
            let size = (blob.bytes - at).min(PART);
            let range = (blob.bytes > PART).then(|| (at, at + size - 1));
            #[allow(clippy::cast_possible_truncation)] // At most 8 MiB.
            let reply = self.get(&key, range, size as usize)?;
            match (reply.status, range) {
                (200, None) | (206, Some(_)) => {}
                (404 | 416, _) => {
                    return Err(damaged("a stored file is missing or has another size"));
                }
                _ => return Err(unexpected(&reply)),
            }
            if reply.body.len() as u64 != size {
                return Err(damaged("a stored file has another size"));
            }
            context.update(&reply.body);
            file.write_all(&reply.body)?;
            at += size;
            if at == blob.bytes {
                break;
            }
        }
        if hex(context.finish().as_ref()) != blob.sha256 {
            return Err(damaged("a stored file has another content"));
        }
        file.sync_all()?;
        Ok(())
    }

    /// One page of names below the repository, and where the next starts.
    fn page(&self, below: &str, after: Option<&str>) -> Result<(Vec<Listed>, Option<String>)> {
        const ODD: &str = "the S3 store returned an unreadable list";
        let prefix = format!("{}{below}", self.base);
        let mut query = vec![("list-type", "2"), ("prefix", prefix.as_str())];
        if let Some(token) = after {
            query.push(("continuation-token", token));
        }
        let call = Call {
            method: "GET",
            key: "",
            query: &query,
            headers: &[],
            body: b"",
            limit: 4 << 20,
        };
        let reply = self.client.send(&call, &Free)?;
        if reply.status != 200 {
            return Err(unexpected(&reply));
        }
        let odd = || failed(ODD.into());
        let text = reply.text();
        let one = |text: &str, name: &str| elements(text, name).next().and_then(unescape);
        let mut found = Vec::new();
        for entry in elements(text, "Contents") {
            let key = one(entry, "Key").ok_or_else(odd)?;
            let size = one(entry, "Size").and_then(|size| size.parse().ok());
            let key = key.strip_prefix(&self.base).ok_or_else(odd)?;
            found.push((key.to_owned(), size.ok_or_else(odd)?));
        }
        // A list that is cut short would make a cleanup delete too much.
        let next = match one(text, "IsTruncated").as_deref() {
            Some("false") => None,
            Some("true") => Some(one(text, "NextContinuationToken").ok_or_else(odd)?),
            _ => return Err(odd()),
        };
        Ok((found, next))
    }

    fn list(&self, below: &str) -> Result<Vec<Listed>> {
        let (mut all, mut next) = (Vec::new(), None);
        for _ in 0..PAGES {
            let (found, more) = self.page(below, next.as_deref())?;
            all.extend(found);
            next = more;
            if next.is_none() {
                return Ok(all);
            }
        }
        Err(failed("the S3 store returned an endless list".into()))
    }

    pub fn names(&self) -> Result<Vec<String>> {
        let found = self.list(SNAPSHOTS)?;
        let names = found
            .iter()
            .map(|(key, _)| store::manifest_name(key.strip_prefix(SNAPSHOTS).unwrap_or_default()));
        let mut names = names.collect::<Result<Vec<_>>>()?;
        names.sort_unstable();
        Ok(names)
    }

    fn manifest(name: &str) -> String {
        format!("{SNAPSHOTS}{name}.json")
    }

    pub fn has(&self, name: &str) -> Result<bool> {
        Ok(self.head(&Self::manifest(name))?.is_some())
    }

    pub fn read(&self, name: &str) -> Result<Manifest> {
        let reply = self.get(&Self::manifest(name), None, store::MAX_MANIFEST)?;
        match reply.status {
            200 => store::unseal(name, &reply.body),
            404 => Err(store::missing(name)),
            _ => Err(unexpected(&reply)),
        }
    }

    pub fn publish(&self, manifest: &Manifest) -> Result<()> {
        let name = &manifest.snapshot;
        let body = store::seal(manifest)?;
        self.swap(&Self::manifest(name), "if-none-match", "*", &body)?
            .map(drop)
            .ok_or_else(|| super::taken(name))
    }

    fn delete(&self, key: &str) -> Result<()> {
        let reply = self.change("DELETE", key, &[], b"")?;
        match reply.status {
            200 | 204 | 404 => Ok(()),
            _ => Err(unexpected(&reply)),
        }
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        if !self.has(name)? {
            return Err(store::missing(name));
        }
        self.delete(&Self::manifest(name))
    }

    /// Delete stored files outside `used`, and uploads that never ended.
    pub fn sweep(&self, used: &HashSet<String>) -> Result<(u64, u64)> {
        let (mut files, mut bytes) = (0, 0);
        for (key, size) in self.list(FILES)? {
            let name = key.strip_prefix(FILES).unwrap_or_default();
            // Our own names only.
            if used.contains(name) || !is_hash(name) {
                continue;
            }
            self.delete(&key)?;
            files += 1;
            bytes += size;
        }
        for _ in 0..PAGES {
            let prefix = format!("{}{FILES}", self.base);
            let call = Call {
                method: "GET",
                key: "",
                query: &[("prefix", prefix.as_str()), ("uploads", "")],
                headers: &[],
                body: b"",
                limit: 4 << 20,
            };
            let reply = self.client.send(&call, &Free)?;
            if reply.status != 200 {
                // Not every store or key may do this. The files are gone.
                eprintln!(
                    "RustSearch could not look for unfinished uploads: {}",
                    reply.reason()
                );
                return Ok((files, bytes));
            }
            // Whatever is listed goes, so the first page is always enough.
            let mut ended = 0;
            for upload in elements(reply.text(), "Upload") {
                let one = |name| elements(upload, name).next().and_then(unescape);
                let (Some(key), Some(id)) = (one("Key"), one("UploadId")) else {
                    continue;
                };
                if let Some(key) = key.strip_prefix(&self.base)
                    && key.strip_prefix(FILES).is_some_and(is_hash)
                {
                    if let Err(error) = self.abort(key, &id) {
                        eprintln!("RustSearch could not end an upload: {}", error.2);
                        return Ok((files, bytes));
                    }
                    ended += 1;
                }
            }
            files += ended;
            if ended == 0 || !reply.text().contains("<IsTruncated>true<") {
                return Ok((files, bytes));
            }
        }
        Err(failed("the S3 store keeps listing ended uploads".into()))
    }
}

/// Give the lock back. When that fails it goes stale by itself. It has to
/// after a change whose outcome is unknown, because the store could still
/// carry that out under the next holder.
impl Drop for Remote {
    fn drop(&mut self) {
        let Some(lease) = &self.lease else { return };
        let Ok(held) = lease.held.lock() else { return };
        if held.lost || lease.doubt.load(Relaxed) {
            return;
        }
        let body = claim(&lease.owner, held.turn + 1, true);
        let _ = self.swap(LOCK, "if-match", &held.etag, &body);
    }
}

#[cfg(all(test, unix))]
mod tests;
