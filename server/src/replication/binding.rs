//! Check the local writer identity while holding both the catalog and feed locks.
//! The ID is a guard against mistakes, not a credential or a distributed lease.
use super::{File, Outcome, Path, Write, fs};
use crate::publication;

const LOCK: &str = ".publisher.lock";
const ID: &str = ".publisher-id";

fn identity(dir: &Path) -> Outcome<Option<String>> {
    let path = dir.join(ID);
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(meta) if meta.is_file() && meta.len() == 32 => {}
        _ => return Err("invalid publisher identity".into()),
    }
    let id = fs::read_to_string(path)?;
    if !id
        .bytes()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err("invalid publisher identity".into());
    }
    Ok(Some(id))
}

fn create(dir: &Path, id: &str) -> Outcome<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(id.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(dir.join(ID))?;
    publication::sync(dir)?;
    Ok(())
}

pub(super) fn lock(
    data: &Path,
    feed: &Path,
    bound: bool,
    identified: bool,
) -> Outcome<(File, Option<String>)> {
    let path = feed.join(LOCK);
    match path.symlink_metadata() {
        Ok(meta) if !meta.is_file() => return Err("invalid publisher lock".into()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let mut file = File::options().create(true).append(true).open(&path)?;
    file.try_lock()
        .map_err(|_| "another publisher controls the feed")?;
    let size = file.metadata()?.len();
    let owner = identity(feed)?;
    if !bound {
        if size != 0 || owner.is_some() {
            return Err("bound feed requires --publish-bound".into());
        }
        return Ok((file, None));
    }
    let local = identity(data)?;
    let id = if let Some(owner) = owner {
        if local.as_ref() != Some(&owner) {
            return Err("publisher identity mismatch".into());
        }
        owner
    } else {
        for entry in fs::read_dir(feed)? {
            if entry?.file_name() != LOCK {
                return Err("new bound feed must be empty".into());
            }
        }
        if size != 0 {
            return Err("missing feed identity".into());
        }
        let id = match local {
            Some(id) => id,
            None => {
                let id = crate::generate_id().map_err(|_| "cannot generate publisher identity")?;
                create(data, &id)?;
                id
            }
        };
        create(feed, &id)?;
        id
    };
    // Persist a second copy in the existing lock so losing just the marker
    // cannot silently make this a legacy feed. Never replace the lock inode.
    let binding = if identified {
        format!("rs3:{id}")
    } else {
        id.clone()
    };
    if size == 0 {
        // A completed feed must already have a durable format binding.
        if feed.join(super::NAME).try_exists()? {
            return Err("missing publisher lock binding".into());
        }
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&file.metadata()?) != 1 {
            return Err("publisher lock must not be shared".into());
        }
        file.write_all(binding.as_bytes())?;
    } else if size != binding.len() as u64 || fs::read(&path)? != binding.as_bytes() {
        return Err("invalid feed binding".into());
    }
    file.sync_all()?;
    publication::sync(feed)?;
    Ok((file, identified.then_some(id)))
}
