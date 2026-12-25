//! Confirm directory entries after publication, separate from staging syncs.
use super::{ApiError, Entry, Result};
use axum::http::StatusCode;
use std::{
    io,
    path::Path,
    sync::{
        MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

// The flag is not a standalone lock. Namespace changes confirm under
// indices.write(); retries hold indices.read() or the creation lock.
// CURRENT switches confirm under generation.write(); retries hold its read
// guard. An older retry cannot clear a later publication's failed sync.
#[derive(Default)]
pub(super) struct Barrier(AtomicBool);
impl Barrier {
    /// Fail closed without retrying an earlier unconfirmed publication.
    pub(super) fn require_confirmed(&self) -> Result<()> {
        if self.0.load(Ordering::Acquire) {
            return Err(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "publication_uncertain",
                "previous publication needs confirmation, verify state before retrying".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn confirm(&self, dir: &Path) -> Result<()> {
        self.0.store(true, Ordering::Release);
        self.retry(dir)
    }
    pub(super) fn retry(&self, dir: &Path) -> Result<()> {
        if self.0.load(Ordering::Acquire) {
            sync(dir).map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "publication_uncertain",
                    "directory sync failed after a visible change, verify state before retrying"
                        .into(),
                )
            })?;
            self.0.store(false, Ordering::Release);
        }
        Ok(())
    }
}

impl Entry {
    pub(super) fn confirm_current(&self) -> Result<()> {
        if self.current_sync.0.load(Ordering::Acquire) {
            let generation = self.read()?;
            let dir = generation
                .path
                .as_deref()
                .and_then(Path::parent)
                .ok_or_else(ApiError::internal)?;
            self.current_sync.retry(dir)?;
        }
        Ok(())
    }

    /// The lock for any change of the index, also while its documents are
    /// blocked. `writer` is the one for documents.
    pub(super) fn exclusive(&self) -> Result<MutexGuard<'_, ()>> {
        let guard = self.writes.lock().map_err(|_| ApiError::internal())?;
        self.confirm_current()?;
        // Only a leader with nothing unresolved for this index may read
        // the state it is about to derive a write from.
        #[cfg(unix)]
        if let Some(binding) = &self.cluster {
            binding.admit()?;
        }
        Ok(guard)
    }
}

pub(super) fn sync(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    if tests::blocked(path) {
        return Err(io::Error::other("injected post-rename sync failure"));
    }
    super::sync_directory(path)?;
    #[cfg(test)]
    tests::after_sync(path);
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
