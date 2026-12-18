//! A thread's pictures as files, not as transcript bytes: Python figures, and
//! the images a person attaches to a message ([`super::attachment`]).
//!
//! A stored figure names its PNG by `path` — `agent-figures/<uid>/<sha>.png`,
//! the same `bucket/object` form as a track's `storage_path`. The bytes sit in
//! a local cache keyed by their hash, and the media loop uploads them to the
//! bucket. Content-addressed, so a second upload of the same figure rewrites
//! the same object.

use std::path::PathBuf;

use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::storage::StorageRoot;
use crate::sync::supabase::Storage;

/// The Storage bucket, and the first segment of every figure `path`.
pub const BUCKET: &str = "agent-figures";

/// Cache a figure `thread` made and queue its upload. One made in a
/// conversation held on this device ([`crate::sync::chats`]) stays here, and
/// so does a `local` one: a picture of a file that is not uploaded.
pub async fn store(
    pool: &SqlitePool,
    storage: &StorageRoot,
    owner: &str,
    thread: &str,
    png: &[u8],
    local: bool,
) -> Result<String, String> {
    let path = path(owner, &cache(storage, png)?);
    if !local {
        queue(pool, thread, &path).await?;
    }
    Ok(path)
}

/// Uploads a figure [`cache`]d earlier for `thread`, unless that thread is
/// held on this device. An attached image is cached when it is attached and
/// queued only when its message is sent: one taken off the draft never leaves
/// the machine.
pub async fn queue(pool: &SqlitePool, thread: &str, path: &str) -> Result<(), String> {
    sqlx::query(
        "INSERT OR IGNORE INTO agent_figure_uploads (path)
         SELECT ? WHERE NOT EXISTS (SELECT 1 FROM held_threads WHERE thread_id = ?)",
    )
    .bind(path)
    .bind(thread)
    .execute(pool)
    .await
    .map(drop)
    .map_err(|error| format!("queue figure upload: {error}"))
}

pub fn cache(storage: &StorageRoot, png: &[u8]) -> Result<String, String> {
    let sha = sha(png);
    let local = storage.agent_figure_path(&sha);
    if !local.is_file() {
        write_atomic(&local, png)?;
    }
    Ok(sha)
}

#[must_use]
pub fn sha(png: &[u8]) -> String {
    format!("{:x}", Sha256::digest(png))
}

#[must_use]
pub fn path(owner: &str, sha: &str) -> String {
    format!("{BUCKET}/{owner}/{sha}.png")
}

#[must_use]
pub fn cached(storage: &StorageRoot, path: &str) -> PathBuf {
    storage.agent_figure_path(sha_of(path))
}

/// The hash a figure `path` names.
pub(super) fn sha_of(path: &str) -> &str {
    path.rsplit('/')
        .next()
        .and_then(|name| name.strip_suffix(".png"))
        .unwrap_or_default()
}

pub async fn load(
    storage: &StorageRoot,
    state_pool: &SqlitePool,
    path: &str,
) -> Result<Vec<u8>, String> {
    let local = cached(storage, path);
    if let Ok(bytes) = std::fs::read(&local) {
        return Ok(bytes);
    }
    let token = crate::database::local::auth::get_current_access_token(state_pool)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "sign in to load this figure".to_string())?;
    let object = path
        .strip_prefix(&format!("{BUCKET}/"))
        .ok_or_else(|| format!("not a figure path: {path}"))?;
    let bytes = Storage::from_config()
        .download_file(BUCKET, object, &token)
        .await
        .map_err(|error| error.to_string())?;
    write_atomic(&local, &bytes)?;
    Ok(bytes)
}

pub(super) fn write_atomic(dest: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    let write = || {
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = dest.with_extension("tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, dest)
    };
    write().map_err(|error| format!("write {}: {error}", dest.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_figure_is_cached_by_its_hash_and_queued_once() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageRoot::from_path(dir.path().to_path_buf());
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_figure_uploads (path TEXT PRIMARY KEY NOT NULL);
             CREATE TABLE held_threads (thread_id TEXT PRIMARY KEY);
             INSERT INTO held_threads VALUES ('kept');",
        )
        .execute(&pool)
        .await
        .unwrap();

        let owned = store(&pool, &storage, "u1", "t1", b"png", false)
            .await
            .unwrap();
        let again = store(&pool, &storage, "u1", "t1", b"png", false)
            .await
            .unwrap();
        let theirs = store(&pool, &storage, "u2", "t2", b"png", false)
            .await
            .unwrap();
        let kept = store(&pool, &storage, "u1", "kept", b"private", false)
            .await
            .unwrap();
        let page = store(&pool, &storage, "u1", "t1", b"a page", true)
            .await
            .unwrap();

        assert_eq!(owned, again, "the same bytes name the same object");
        assert!(owned.starts_with("agent-figures/u1/") && owned.ends_with(".png"));
        assert_ne!(owned, theirs, "each account's figure is its own object");
        assert_eq!(cached(&storage, &owned), cached(&storage, &theirs));
        assert_eq!(std::fs::read(cached(&storage, &owned)).unwrap(), b"png");
        let queued: Vec<String> = sqlx::query_scalar("SELECT path FROM agent_figure_uploads")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(
            queued.len(),
            2,
            "neither a held conversation's figure nor a local one is queued"
        );
        assert!(queued.contains(&owned) && queued.contains(&theirs));
        assert_eq!(std::fs::read(cached(&storage, &kept)).unwrap(), b"private");
        assert_eq!(std::fs::read(cached(&storage, &page)).unwrap(), b"a page");
    }
}
