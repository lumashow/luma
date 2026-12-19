//! One syncing process per library.
//!
//! PowerSync keeps its download state in the database file, and assumes one
//! client writes it. Two processes connected over one file each append the
//! same download, so the checksums never match: the SDK throws the data away
//! and fetches it all again, for as long as both run.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

/// An OS lock on a file beside the database. The system releases it when the
/// process ends, however it ends, so a crash leaves nothing to clean up.
pub(super) struct LibraryLock {
    path: PathBuf,
    held: Option<File>,
    /// The last reason it was not acquired, logged once when it changes.
    refused: Option<String>,
}

impl LibraryLock {
    pub(super) fn beside(database: &Path) -> Self {
        Self {
            path: database.with_extension("sync-lock"),
            held: None,
            refused: None,
        }
    }

    /// Whether this process may sync the library. Once true it stays true
    /// until the lock is dropped. A lock that cannot be read is a refusal:
    /// not syncing is recoverable, and syncing twice is not cheap.
    pub(super) fn acquire(&mut self) -> bool {
        if self.held.is_some() {
            return true;
        }
        let refused = match self.try_acquire() {
            Ok(file) => {
                self.held = Some(file);
                self.refused = None;
                return true;
            }
            Err(TryLockError::WouldBlock) => {
                "another copy of Luma is syncing this library; this one syncs when it quits"
                    .to_owned()
            }
            Err(TryLockError::Error(error)) => {
                format!("could not lock {}: {error}", self.path.display())
            }
        };
        if self.refused.as_ref() != Some(&refused) {
            log::warn!("[sync] {refused}");
            self.refused = Some(refused);
        }
        false
    }

    fn try_acquire(&self) -> Result<File, TryLockError> {
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.path)
            .map_err(TryLockError::Error)?;
        file.try_lock()?;
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_copy_syncs_only_once_the_first_is_gone() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("luma.db");
        let mut first = LibraryLock::beside(&database);
        let mut second = LibraryLock::beside(&database);
        assert!(first.acquire());
        assert!(!second.acquire());
        assert!(first.acquire(), "the holder keeps it");
        drop(first);
        assert!(second.acquire());
    }

    #[test]
    fn two_libraries_sync_at_once() {
        let directory = tempfile::tempdir().unwrap();
        let mut one = LibraryLock::beside(&directory.path().join("one.db"));
        let mut other = LibraryLock::beside(&directory.path().join("other.db"));
        assert!(one.acquire());
        assert!(other.acquire());
    }
}
