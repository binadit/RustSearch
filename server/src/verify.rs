//! Check a single existing physical index without opening a writable catalog.
use crate::{Entry, valid_name};
use rustsearch_core::verify::{Verification, verify_segments};
use std::{fs::File, path::Path};

/// The root must be a trusted, stopped server catalog on a local filesystem.
/// Suppress dependency diagnostics that may contain raw metadata or paths.
pub fn verify_index(root: &Path, name: &str) -> Result<Verification, &'static str> {
    const MISSING: &str = "expected an existing local catalog and physical index";
    if !valid_name(name) || !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(MISSING);
    }
    let path = root.join(".rustsearch.lock");
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(MISSING);
    }
    let lock = File::open(path).map_err(|_| MISSING)?;
    lock.try_lock()
        .map_err(|_| "catalog in use or unavailable")?;
    let index = root.join(format!("index-{name}"));
    if !index.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(MISSING);
    }
    let generation = Entry::active_generation(&index).map_err(|_| "invalid index generation")?;
    verify_segments(generation.as_deref().unwrap_or(&index))
        .map_err(|_| "segment verification failed: damaged, missing or unreadable data")
}
