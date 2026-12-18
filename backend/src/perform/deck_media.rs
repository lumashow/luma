//! The track on a deck, copied from the player: its audio and the beat grid the
//! player keeps for it.
//!
//! This is a cache beside the library, not part of it. A deck's track is never
//! imported, analysed or synced; the file stays until newer tracks push it out.
//!
//! Grids live in the player's `m.db`. As other players do, Luma copies that one
//! file whole, then reads only its header to learn whether it changed. A track
//! uses the copy it finds at once; a newer one is fetched behind it.

use std::collections::{hash_map::DefaultHasher, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use sha2::{Digest, Sha256};
use stagelinq::{DeckFiles, FileStat, FileTransfer, NetworkPath};

use super::Shared;
use crate::database::local::tracks;
use crate::engine_dj;
use crate::models::beat_grid::BeatGrid;
use crate::models::perform::DeckAudio;
use crate::storage::StorageRoot;

/// How much deck audio to keep: a few hundred tracks.
const CACHE_BYTES: u64 = 5 * 1024 * 1024 * 1024;
/// How many times to copy a player's library that keeps changing mid-copy.
const LIBRARY_COPY_ATTEMPTS: usize = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct DeckMedia {
    pub audio: PathBuf,
    /// SHA-256 of that file, the same identity a library track has.
    pub hash: String,
    /// The player's grid, once its library has been read.
    pub beats: Option<BeatGrid>,
}

impl DeckMedia {
    /// What the screen is told, to know when to read this again.
    pub(super) fn status(&self) -> DeckAudio {
        DeckAudio::Ready {
            hash: self.hash.clone(),
            grid: self.beats.as_ref().map(fingerprint),
        }
    }
}

pub(super) fn fingerprint(grid: &BeatGrid) -> u64 {
    let mut hasher = DefaultHasher::new();
    for at in grid.beats.iter().chain(&grid.downbeats) {
        at.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

/// Serializes copying players' libraries: two decks loading at once should
/// not fetch the same `m.db` twice.
#[derive(Default)]
pub(super) struct Libraries(tokio::sync::Mutex<()>);

pub(super) struct Job {
    pub run: u64,
    pub deck: u8,
    pub load: u64,
    pub url: String,
    pub urgent: bool,
    pub files: DeckFiles,
}

/// Fetch the track and say how it went on the deck. A failure here costs the
/// waveform and nothing else: the deck keeps following.
pub(super) async fn fetch(shared: Arc<Shared>, job: Job) {
    if let Err(message) = load(&shared, &job).await {
        log::warn!("Deck {} could not get its track: {message}", job.deck);
        shared.media_status(&job, DeckAudio::Failed { message });
    }
}

async fn load(shared: &Arc<Shared>, job: &Job) -> Result<(), String> {
    let path = NetworkPath::parse(&job.url)
        .ok_or_else(|| format!("Can't read the player's path {}", job.url))?;
    let files = job
        .files
        .on(&path)
        .ok_or("The player holding this track isn't connected")?;
    let stat = files.stat(&path.path).await.map_err(describe)?;
    let audio = audio_path(&shared.storage, &job.url, &stat, &path.path);
    let cached = tokio::fs::metadata(&audio)
        .await
        .is_ok_and(|file| file.len() == stat.size);
    if !cached {
        let progress = {
            let (shared, run, deck, load) = (shared.clone(), job.run, job.deck, job.load);
            move |done: u64, total: u64| {
                shared.media_progress(run, deck, load, done as f32 / total.max(1) as f32);
            }
        };
        files
            .download(&path.path, &audio, job.urgent, progress)
            .await
            .map_err(describe)?;
    }
    let hash = {
        let audio = audio.clone();
        let keep = shared.media_in_use();
        let directory = shared.storage.deck_audio_dir();
        tokio::task::spawn_blocking(move || {
            mark_used(&audio);
            evict(&directory, &audio, &keep, CACHE_BYTES);
            crate::services::tracks::compute_track_hash(&audio)
        })
        .await
        .map_err(|error| format!("Hashing the track failed: {error}"))??
    };
    let library_track = tracks::track_id_by_hash(&shared.pool, &hash).await?;

    let library = path.in_library();
    let snapshot = library.map(|(root, _)| library_copy(&shared.storage, &path.device, root));
    let beats = match (&snapshot, library) {
        (Some(copy), Some((_, inside))) => read_grid(copy, inside).await,
        _ => None,
    };
    let media = Arc::new(DeckMedia { audio, hash, beats });
    shared.media_ready(job, media.clone(), library_track);

    let (Some(copy), Some((root, inside))) = (snapshot, library) else {
        return Ok(());
    };
    if let Err(error) = refresh_library(shared, &files, root, &copy).await {
        log::warn!("Could not read the player's library: {error}");
    }
    // Read even if this deck copied nothing: another may just have.
    let beats = read_grid(&copy, inside).await;
    if beats != media.beats {
        shared.media_ready(
            job,
            Arc::new(DeckMedia {
                beats,
                ..(*media).clone()
            }),
            None,
        );
    }
    Ok(())
}

fn describe(error: std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::NotFound => "The track isn't on the player's media".into(),
        std::io::ErrorKind::TimedOut => "The player stopped answering".into(),
        _ => format!("Couldn't copy the track from the player: {error}"),
    }
}

fn audio_path(storage: &StorageRoot, url: &str, stat: &FileStat, remote: &str) -> PathBuf {
    let mut key = Sha256::new();
    key.update(url.as_bytes());
    key.update(stat.size.to_be_bytes());
    key.update(stat.modified.0.to_be_bytes());
    key.update(stat.modified.1.to_be_bytes());
    let extension = Path::new(remote)
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| extension.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("audio");
    storage
        .deck_audio_dir()
        .join(format!("{:x}.{extension}", key.finalize()))
}

pub(crate) fn mark_used(file: &Path) {
    let touched = std::fs::OpenOptions::new()
        .write(true)
        .open(file)
        .and_then(|file| file.set_modified(SystemTime::now()));
    if let Err(error) = touched {
        log::warn!("Could not mark {} as used: {error}", file.display());
    }
}

/// Delete the least recently used files until `directory` fits in `limit`.
/// `newest` and every file in `keep` stay.
pub(crate) fn evict(directory: &Path, newest: &Path, keep: &HashSet<PathBuf>, limit: u64) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut songs: Vec<(SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            metadata
                .is_file()
                .then_some((metadata.modified().ok()?, metadata.len(), entry.path()))
        })
        .collect();
    let mut total: u64 = songs.iter().map(|song| song.1).sum();
    songs.sort();
    for (_, size, path) in songs {
        if total <= limit {
            return;
        }
        if path == newest || keep.contains(&path) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= size;
        }
    }
}

/// The folder holding this device's copy of the library at `root`, laid out
/// as Engine lays out its own so [`engine_dj::db::open_engine_db`] reads it.
fn library_copy(storage: &StorageRoot, device: &[u8; 16], root: &str) -> PathBuf {
    let mut key = Sha256::new();
    key.update(device);
    key.update(root.as_bytes());
    storage.deck_library_dir(&format!("{:x}", key.finalize()))
}

/// The grid of the track at `inside`, from the copy at `copy`. A copy that is
/// missing or can't be read has none.
async fn read_grid(copy: &Path, inside: &str) -> Option<BeatGrid> {
    let root = copy.to_str()?;
    if !copy.join("Database2").join("m.db").exists() {
        return None;
    }
    let read = async {
        let pool = engine_dj::db::open_engine_db(root).await?;
        let grid = engine_dj::db::beat_grid_for_path(&pool, inside).await;
        pool.close().await;
        grid
    };
    match read.await {
        Ok(grid) => grid,
        Err(error) => {
            log::warn!("Could not read a beat grid from the player's library: {error}");
            None
        }
    }
}

/// SQLite's file change counter, which every commit moves. The player's
/// library uses a rollback journal, where this holds.
fn change_counter(header: &[u8]) -> Option<u32> {
    if !header.starts_with(b"SQLite format 3\0") {
        return None;
    }
    Some(u32::from_be_bytes(header.get(24..28)?.try_into().ok()?))
}

async fn library_version(files: &FileTransfer, remote: &str) -> Result<u32, String> {
    let header = files.first_chunk(remote).await.map_err(describe)?;
    change_counter(&header).ok_or_else(|| "the player's library isn't a database".to_string())
}

/// Bring `copy` up to date with the library at `root`. A file that changes
/// while it is being copied is not kept.
async fn refresh_library(
    shared: &Shared,
    files: &FileTransfer,
    root: &str,
    copy: &Path,
) -> Result<(), String> {
    let _one_at_a_time = shared.libraries.0.lock().await;
    let remote = format!("{root}/Database2/m.db");
    let directory = copy.join("Database2");
    let stamp = copy.join("m.db.version");
    let next = directory.join("m.db.next");
    for _ in 0..LIBRARY_COPY_ATTEMPTS {
        let version = library_version(files, &remote).await?;
        let have = tokio::fs::read_to_string(&stamp).await.ok();
        if have.as_deref() == Some(version.to_string().as_str()) {
            return Ok(());
        }
        files
            .download(&remote, &next, false, |_, _| ())
            .await
            .map_err(describe)?;
        if library_version(files, &remote).await? == version {
            tokio::fs::rename(&next, directory.join("m.db"))
                .await
                .map_err(|error| error.to_string())?;
            return tokio::fs::write(&stamp, version.to_string())
                .await
                .map_err(|error| error.to_string());
        }
        let _ = tokio::fs::remove_file(&next).await;
    }
    Err("the library kept changing while it was being copied".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn song(directory: &Path, name: &str, bytes: usize, age: u64) -> PathBuf {
        let path = directory.join(name);
        std::fs::write(&path, vec![0u8; bytes]).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(age))
            .unwrap();
        path
    }

    #[test]
    fn the_oldest_songs_go_first_and_a_loaded_one_stays() {
        let directory = tempfile::tempdir().unwrap();
        let oldest_loaded = song(directory.path(), "a.mp3", 40, 400);
        let old = song(directory.path(), "b.mp3", 40, 300);
        let recent = song(directory.path(), "c.mp3", 40, 200);
        let newest = song(directory.path(), "d.mp3", 40, 100);
        let keep = HashSet::from([oldest_loaded.clone()]);
        evict(directory.path(), &newest, &keep, 120);
        assert!(oldest_loaded.exists(), "a song on a deck is kept");
        assert!(!old.exists());
        assert!(recent.exists());
        assert!(newest.exists());
    }

    #[test]
    fn the_change_counter_comes_from_a_database_header() {
        let mut header = b"SQLite format 3\0".to_vec();
        header.resize(100, 0);
        header[24..28].copy_from_slice(&559u32.to_be_bytes());
        assert_eq!(change_counter(&header), Some(559));
        assert_eq!(change_counter(&header[..20]), None);
        assert_eq!(change_counter(&[0; 100]), None);
    }

    #[test]
    fn a_changed_file_is_kept_under_a_new_name() {
        let storage = StorageRoot::from_path(PathBuf::from("/root"));
        let stat = FileStat {
            exists: true,
            size: 10,
            modified: (1, 2),
        };
        let changed = FileStat {
            modified: (1, 3),
            ..stat
        };
        let (url, remote) = ("net://x/DJ/a.mp3", "/DJ/a.mp3");
        let first = audio_path(&storage, url, &stat, remote);
        assert_eq!(first, audio_path(&storage, url, &stat, remote));
        assert_ne!(first, audio_path(&storage, url, &changed, remote));
        assert_eq!(first.extension().unwrap(), "mp3");
    }
}
