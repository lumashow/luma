//! Files a venue owns: meshes, textures, imported GDTF and MVR. The row
//! (`venue_files`) says which files a venue has and syncs like any other; the
//! bytes are one Storage object and one local file each.
//!
//! A file is named by the SHA-256 of its bytes within its venue, so it never
//! changes, importing it again is the same file, and bytes are checked against
//! their name before they are given one here. What refers to a file stores its
//! [`FileHash`] beside the venue it is already in.
//!
//! On disk a file is `<venue>/<sha256>` under [`StorageRoot::venue_files_dir`],
//! apart per venue on purpose. Anyone in a venue can write a row with any
//! hash, and a device uploads what its venues' rows lack: with one store for
//! all venues, a row naming another venue's file would have it uploaded here.
//!
//! An import is local and works offline. [`Media`](super::media::Media)
//! uploads the bytes later and then writes `storage_path`, which is what tells
//! other devices they can fetch them.
//!
//! Nothing here is for the UI thread: it reads disks and waits on networks.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use luma_scene::asset::NotAFileHash;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;

use super::error::SyncError;
use super::files::FileSyncStats;
use super::progress::Progress;
use super::single_flight::SingleFlight;
use super::supabase::{Storage, STALL};
use super::triggers::Attribution;
use crate::database::local::auth;
use crate::database::local::venue_access::{
    AuthorizedVenue, Read, Refusal, VenueAccess, VenueResource, Write,
};
use crate::database::local::venue_graph;
use crate::error::CommandError;
use crate::storage::StorageRoot;

pub use luma_scene::asset::FileHash;

const BUCKET: &str = "venue-files";

/// The bucket's limit, and the table's
/// (`supabase/migrations/20261218120000_venue_files.sql`).
pub const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// Apply the venue file limit even if the source grows during the read.
pub(crate) fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    let metadata = path.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    let too_large = || io::Error::other("the file is too large");
    if metadata.len() > MAX_FILE_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

/// Where a file is written until it is whole and checked: a folder no venue's
/// id can spell.
const INCOMING: &str = ".incoming";
/// A file no row names any more, from when that was first seen. Kept a while,
/// because a resync takes every row away and brings it back, and this may be
/// the only copy.
pub(crate) const ORPHAN: &str = "orphan";
const KEEP_ORPHANS: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const KEEP_INCOMING: Duration = Duration::from_secs(24 * 60 * 60);

const FIRST_RETRY: Duration = Duration::from_secs(60);
const LAST_RETRY: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VenueFile {
    pub venue_id: String,
    pub hash: FileHash,
    /// What it was called where it came from, without folders. To show, and
    /// to name it in an export.
    pub name: String,
    pub media_type: String,
    pub byte_size: u64,
    pub availability: Availability,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Availability {
    /// On this device. Never write to it.
    Local(PathBuf),
    /// Uploaded, and not on this device: [`VenueFiles::fetch`] gets it.
    Remote,
    /// Only on a device that has not uploaded it yet.
    Pending,
}

#[derive(Debug, thiserror::Error)]
pub enum VenueFileError {
    #[error("{0}")]
    Refused(Refusal),
    #[error("{0}")]
    Invalid(String),
    #[error("This file has not been uploaded yet. Open Luma on the device that imported it to upload it.")]
    Pending,
    #[error("This file is missing from cloud storage.")]
    Missing,
    #[error("The copy of this file in cloud storage is damaged.")]
    Damaged,
    #[error("Could not read or write a venue file: {0}")]
    Disk(#[from] std::io::Error),
    #[error(transparent)]
    Sync(#[from] SyncError),
    #[error("{0}")]
    Internal(String),
}

impl From<Refusal> for VenueFileError {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<NotAFileHash> for VenueFileError {
    fn from(error: NotAFileHash) -> Self {
        Self::Invalid(error.to_string())
    }
}

impl From<String> for VenueFileError {
    fn from(message: String) -> Self {
        Self::Internal(message)
    }
}

impl From<sqlx::Error> for VenueFileError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.to_string())
    }
}

impl From<VenueFileError> for CommandError {
    fn from(error: VenueFileError) -> Self {
        match error {
            VenueFileError::Refused(refusal) => refusal.into(),
            VenueFileError::Invalid(message) => Self::Invalid(message),
            VenueFileError::Sync(SyncError::AuthRequired) => {
                Self::Unauthorized(auth::SIGN_IN_REQUIRED.into())
            }
            error => Self::Internal(error.to_string()),
        }
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    venue_id: String,
    sha256: String,
    byte_size: i64,
    name: String,
    media_type: String,
    storage_path: Option<String>,
}

const COLUMNS: &str = "venue_id, sha256, byte_size, name, media_type, storage_path";

/// A hashed copy of a file that no venue has yet. Dropped unused, it is gone.
pub(crate) struct Staged {
    temp: NamedTempFile,
    pub hash: FileHash,
    byte_size: u64,
}

pub struct VenueFiles {
    pool: SqlitePool,
    state_pool: Option<SqlitePool>,
    disk: Disk,
    remote: Storage,
    transfers: SingleFlight,
    retries: Mutex<Retries>,
}

impl VenueFiles {
    pub(crate) fn new(pool: SqlitePool, state_pool: SqlitePool, storage: &StorageRoot) -> Self {
        Self {
            state_pool: Some(state_pool),
            ..Self::local(pool, storage)
        }
    }

    /// Use the files already beside a library, without opening a session,
    /// downloading remote files or moving orphans back into place.
    pub fn local(pool: SqlitePool, storage: &StorageRoot) -> Self {
        crate::fixtures::imported::read_from(storage.venue_files_dir());
        Self {
            pool,
            state_pool: None,
            disk: Disk(storage.venue_files_dir()),
            remote: Storage::from_config(),
            transfers: SingleFlight::default(),
            retries: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_remote(mut self, url: String) -> Self {
        self.remote = Storage::new(url, "test-key".into());
        self
    }

    /// Copy `source` into the venue. A file the venue already has is the one
    /// it has, under the name it was first given.
    ///
    /// Import a file before writing what refers to it: rows reach another
    /// device in the order they were written here.
    pub async fn import(
        &self,
        venue_id: &str,
        name: &str,
        media_type: &str,
        source: impl std::io::Read + Send + 'static,
        attribution: Attribution<'_>,
    ) -> Result<VenueFile, VenueFileError> {
        let principal = self.editor(venue_id).await?;
        if !is_media_type(media_type) {
            return Err(VenueFileError::Invalid(format!(
                "Not a media type: {media_type:?}"
            )));
        }

        let Staged {
            temp,
            hash,
            byte_size,
        } = self.stage(source).await?;
        let key = row_id(venue_id, &hash);
        let _transfer = self.transfers.enter(&key).await;
        // Importing a file again is also how a damaged one is replaced, so
        // what is here is read and not taken at its size.
        let intact = match self.held(venue_id, &hash, byte_size).await? {
            Some(path) => blocking(move || Ok(hash_file(&path)?)).await? == hash,
            None => false,
        };
        // Two accounts on the same device can both edit this venue. Only
        // the one that started the copy may publish the file.
        let resource = VenueResource::Venue(venue_id);
        let mut venue = VenueAccess::<Write>::write_as(&self.pool, resource, attribution).await?;
        if venue.principal() != principal {
            return Err(SyncError::AuthRequired.into());
        }
        if !intact {
            self.place(venue_id, &hash, temp).await?;
        }

        record(&mut venue, &hash, byte_size, name, media_type).await?;
        let row = row(venue.connection(), &key).await?;
        venue.commit().await?;
        self.described(row).await
    }

    /// The signed-in account, if it may add files to the venue. Holds nothing,
    /// so a slow copy or download can follow.
    pub(crate) async fn editor(&self, venue_id: &str) -> Result<String, VenueFileError> {
        let venue = VenueAccess::<Read>::read(&self.pool, VenueResource::Venue(venue_id)).await?;
        if !venue.capability().edit {
            return Err(Refusal::NotFound.into());
        }
        if !is_path_segment(venue_id) {
            return Err(VenueFileError::Invalid(
                "This venue's id cannot hold files".into(),
            ));
        }
        Ok(venue.principal().to_owned())
    }

    pub(crate) async fn stage(
        &self,
        source: impl std::io::Read + Send + 'static,
    ) -> Result<Staged, VenueFileError> {
        let disk = self.disk.clone();
        let (temp, hash, byte_size) = blocking(move || disk.stage(source)).await?;
        Ok(Staged {
            temp,
            hash,
            byte_size,
        })
    }

    /// Give `venue` a staged file in the transaction `venue` holds, which is
    /// how a venue is created with its files.
    pub(crate) async fn add(
        &self,
        venue: &mut VenueAccess<'_, Write>,
        staged: Staged,
        name: &str,
        media_type: &str,
    ) -> Result<(), VenueFileError> {
        self.place(venue.venue_id(), &staged.hash, staged.temp)
            .await?;
        record(venue, &staged.hash, staged.byte_size, name, media_type).await
    }

    /// What this account's copy of the venue says about a file, and where its
    /// bytes are. Asks nothing of the network.
    pub async fn resolve(
        &self,
        venue_id: &str,
        hash: &FileHash,
    ) -> Result<VenueFile, VenueFileError> {
        Ok(self.visible(venue_id, hash).await?.0)
    }

    /// Every file of the venue, by name.
    pub async fn list(&self, venue_id: &str) -> Result<Vec<VenueFile>, VenueFileError> {
        let mut venue =
            VenueAccess::<Read>::read(&self.pool, VenueResource::Venue(venue_id)).await?;
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM venue_files WHERE venue_id = ? ORDER BY name, sha256"
        )))
        .bind(venue_id)
        .fetch_all(venue.connection())
        .await?;
        drop(venue);
        let mut files = Vec::with_capacity(rows.len());
        for row in rows {
            match self.described(row).await {
                Ok(file) => files.push(file),
                // One bad row must not hide the rest of the venue.
                Err(VenueFileError::Invalid(error)) => log::warn!("[venue files] {error}"),
                Err(error) => return Err(error),
            }
        }
        Ok(files)
    }

    /// The file on this device, downloaded first when it is not here yet. One
    /// download however many ask, and none once it is here.
    pub async fn fetch(&self, venue_id: &str, hash: &FileHash) -> Result<PathBuf, VenueFileError> {
        let _transfer = self.transfers.enter(&row_id(venue_id, hash)).await;
        let (file, principal) = self.visible(venue_id, hash).await?;
        match file.availability {
            Availability::Local(path) => return Ok(path),
            Availability::Pending => return Err(VenueFileError::Pending),
            Availability::Remote => {}
        }
        let state = self.state_pool.as_ref().ok_or(SyncError::AuthRequired)?;
        let session = auth::get_current_auth(state)
            .await
            .map_err(SyncError::from)?
            .filter(|session| session.principal.user_id == principal)
            .ok_or(SyncError::AuthRequired)?;
        let temp = self
            .download(venue_id, hash, file.byte_size, &session.access_token)
            .await?;
        // Not given to whoever signed in meanwhile, nor kept for a file or a
        // venue that went away.
        if self.visible(venue_id, hash).await?.1 != principal {
            return Err(SyncError::AuthRequired.into());
        }
        self.place(venue_id, hash, temp).await
    }

    /// Take a file out of the venue. Whoever calls this knows nothing refers
    /// to it any more. Its bytes stay a while on every device, and in Storage,
    /// so importing it again, or an undo, is cheap.
    pub async fn remove(&self, venue_id: &str, hash: &FileHash) -> Result<(), VenueFileError> {
        let mut venue =
            VenueAccess::<Write>::write(&self.pool, VenueResource::Venue(venue_id)).await?;
        let key = row_id(venue_id, hash);
        row(venue.connection(), &key).await?;
        sqlx::query("DELETE FROM venue_files WHERE id = ?")
            .bind(&key)
            .execute(venue.connection())
            .await?;
        Ok(venue.commit().await?)
    }

    async fn visible(
        &self,
        venue_id: &str,
        hash: &FileHash,
    ) -> Result<(VenueFile, String), VenueFileError> {
        let mut venue =
            VenueAccess::<Read>::read(&self.pool, VenueResource::Venue(venue_id)).await?;
        let principal = venue.principal().to_owned();
        let row = row(venue.connection(), &row_id(venue_id, hash)).await?;
        drop(venue);
        Ok((self.described(row).await?, principal))
    }

    /// A row as a file. It came from another account's device, so what it says
    /// is checked before it names a path.
    async fn described(&self, row: Row) -> Result<VenueFile, VenueFileError> {
        let hash: FileHash = row.sha256.parse()?;
        let byte_size = u64::try_from(row.byte_size)
            .ok()
            .filter(|size| (1..=MAX_FILE_BYTES).contains(size))
            .filter(|_| is_path_segment(&row.venue_id))
            .ok_or_else(|| {
                VenueFileError::Invalid("This venue file's record is not valid".into())
            })?;
        let availability = match self.held(&row.venue_id, &hash, byte_size).await? {
            Some(path) => Availability::Local(path),
            None if row.storage_path.is_some() => Availability::Remote,
            None => Availability::Pending,
        };
        Ok(VenueFile {
            name: plain_name(&row.name),
            media_type: row.media_type,
            venue_id: row.venue_id,
            hash,
            byte_size,
            availability,
        })
    }

    async fn held(
        &self,
        venue_id: &str,
        hash: &FileHash,
        byte_size: u64,
    ) -> Result<Option<PathBuf>, VenueFileError> {
        let path = self.disk.path(venue_id, hash);
        let hash = hash.clone();
        let restore = self.state_pool.is_some();
        blocking(move || {
            if !path.is_file() {
                if !restore {
                    return Ok(None);
                }
                // Back in the venue before its orphan was swept.
                match std::fs::rename(path.with_extension(ORPHAN), &path) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    renamed => renamed?,
                }
            }
            // Only a whole, checked file is ever given this name, so its size
            // is enough to ask each time. A size that disagrees is settled by
            // the bytes.
            let whole = path.metadata()?.len() == byte_size || hash_file(&path)? == hash;
            Ok(whole.then_some(path))
        })
        .await
    }

    async fn place(
        &self,
        venue_id: &str,
        hash: &FileHash,
        temp: NamedTempFile,
    ) -> Result<PathBuf, VenueFileError> {
        let path = self.disk.path(venue_id, hash);
        blocking(move || {
            std::fs::create_dir_all(path.parent().expect("a venue's folder"))?;
            temp.persist(&path).map_err(|error| error.error)?;
            // Groups and poses may have been worked out without it.
            venue_graph::rig_changed();
            Ok(path)
        })
        .await
    }

    async fn download(
        &self,
        venue_id: &str,
        hash: &FileHash,
        byte_size: u64,
        token: &str,
    ) -> Result<NamedTempFile, VenueFileError> {
        let stalled = |_| SyncError::Network("the download stalled".into());
        let object = object(venue_id, hash);
        let mut response =
            tokio::time::timeout(STALL, self.remote.open_object(BUCKET, &object, token))
                .await
                .map_err(stalled)?
                .map_err(|error| {
                    if error.is_missing_object() {
                        VenueFileError::Missing
                    } else {
                        error.into()
                    }
                })?;
        let disk = self.disk.clone();
        let (temp, file) = blocking(move || {
            let temp = disk.incoming()?;
            let file = temp.reopen()?;
            Ok((temp, file))
        })
        .await?;
        let mut file = tokio::fs::File::from_std(file);
        let mut digest = Sha256::new();
        let mut received = 0;
        loop {
            let chunk = tokio::time::timeout(STALL, response.chunk())
                .await
                .map_err(stalled)?
                .map_err(|error| SyncError::Network(error.to_string()))?;
            let Some(chunk) = chunk else { break };
            received += chunk.len() as u64;
            if received > byte_size {
                return Err(VenueFileError::Damaged);
            }
            digest.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        if received != byte_size || FileHash::from(digest) != *hash {
            return Err(VenueFileError::Damaged);
        }
        file.sync_all().await?;
        Ok(temp)
    }

    /// Fetch the files of one kind that `uid`'s venues have and this device
    /// does not, for what is read without anyone to wait on a download.
    pub(super) async fn download_missing(
        &self,
        media_type: &str,
        uid: &str,
        token: &str,
        stats: &mut FileSyncStats,
    ) -> Result<(), SyncError> {
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM venue_files file
             WHERE media_type = ? AND storage_path IS NOT NULL
               AND EXISTS (SELECT 1 FROM auth_venue_access access
                           WHERE access.venue_id = file.venue_id AND access.principal = ?)"
        )))
        .bind(media_type)
        .bind(uid)
        .fetch_all(&self.pool)
        .await?;
        for row in rows {
            let key = row_id_of(&row.venue_id, &row.sha256);
            let file = match self.described(row).await {
                Ok(file) if file.availability == Availability::Remote => file,
                Ok(_) => continue,
                Err(error) => {
                    stats.errors.push(format!("venue file {key}: {error}"));
                    continue;
                }
            };
            if !self.retries().due(&key, Instant::now()) {
                continue;
            }
            // As for an upload: offline, this ends the pass without a retry
            // delay. A file that is not there is for `fetch` to say.
            let object = object(&file.venue_id, &file.hash);
            if let Err(error) = self.remote.object_exists(BUCKET, &object, token).await {
                stats
                    .errors
                    .push(format!("download venue file {key}: {error}"));
                break;
            }
            match self.fetch(&file.venue_id, &file.hash).await {
                Ok(_) => {
                    self.retries().0.remove(&key);
                    stats.venue_files_downloaded += 1;
                }
                Err(error) => {
                    self.retries().failed(key.clone(), Instant::now());
                    stats
                        .errors
                        .push(format!("download venue file {key}: {error}"));
                }
            }
        }
        Ok(())
    }

    /// Upload the files this device holds and Storage does not. One file's
    /// failure is a line in `stats.errors` and does not stop the next.
    pub(super) async fn upload_pending(
        &self,
        uid: &str,
        token: &str,
        stats: &mut FileSyncStats,
        progress: &Progress,
    ) -> Result<(), SyncError> {
        // Storage admits an object its venue's row names, so a row still
        // waiting to upload has to go first.
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM venue_files file
             WHERE storage_path IS NULL
               AND EXISTS (SELECT 1 FROM auth_venue_access access
                           WHERE access.venue_id = file.venue_id
                             AND access.principal = ? AND access.edit)
               AND NOT EXISTS (SELECT 1 FROM ps_crud
                               WHERE json_extract(data, '$.type') = 'venue_files'
                                 AND json_extract(data, '$.id') = file.id)
             ORDER BY created_at, id"
        )))
        .bind(uid)
        .fetch_all(&self.pool)
        .await?;
        let mut waiting = Vec::new();
        for row in rows {
            match self.described(row).await {
                Ok(file) => {
                    // Another device's to upload, when the bytes are not here.
                    if let Availability::Local(path) = &file.availability {
                        waiting.push((path.clone(), file));
                    }
                }
                Err(error) => stats.errors.push(format!("venue file: {error}")),
            }
        }
        progress.upload_phase("Uploading venue files", Some(waiting.len()), "files");
        for (path, file) in waiting {
            let _item = progress.item();
            let key = row_id(&file.venue_id, &file.hash);
            if !self.retries().due(&key, Instant::now()) {
                continue;
            }
            // A cheap question first: it finds an upload whose answer was
            // lost, and, offline, ends the pass without a retry delay.
            let object = object(&file.venue_id, &file.hash);
            let there = match self.remote.object_exists(BUCKET, &object, token).await {
                Ok(there) => there,
                Err(error) => {
                    stats
                        .errors
                        .push(format!("upload venue file {key}: {error}"));
                    break;
                }
            };
            let uploaded = if there {
                Ok(())
            } else {
                self.upload(&path, &file, &object, token).await
            };
            let recorded = match uploaded {
                Ok(()) => self.record_upload(&file.venue_id, &key, &object, uid).await,
                Err(error) => Err(error),
            };
            match recorded {
                Ok(()) => {
                    self.retries().0.remove(&key);
                    stats.venue_files_uploaded += 1;
                }
                Err(error) => {
                    self.retries().failed(key.clone(), Instant::now());
                    stats
                        .errors
                        .push(format!("upload venue file {key}: {error}"));
                }
            }
        }
        Ok(())
    }

    async fn upload(
        &self,
        path: &Path,
        file: &VenueFile,
        object: &str,
        token: &str,
    ) -> Result<(), VenueFileError> {
        // An object is for good, so a local file that has rotted must not
        // become one.
        let local = path.to_owned();
        if blocking(move || Ok(hash_file(&local)?)).await? != file.hash {
            return Err(VenueFileError::Internal(format!(
                "{} is damaged; import the file again",
                path.display()
            )));
        }
        let bytes = tokio::fs::File::open(path).await?;
        match self
            .remote
            .create_object(
                BUCKET,
                object,
                bytes,
                file.byte_size,
                &file.media_type,
                token,
            )
            .await
        {
            Err(error) if !error.is_existing_object() => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Say where the bytes went. `uid` uploaded them; if someone else is
    /// signed in by now, their next pass finds the object there.
    async fn record_upload(
        &self,
        venue_id: &str,
        key: &str,
        object: &str,
        uid: &str,
    ) -> Result<(), VenueFileError> {
        let venue = VenueResource::Venue(venue_id);
        let mut venue =
            VenueAccess::<Write>::write_as(&self.pool, venue, Attribution::MEDIA_SYNC).await?;
        if venue.principal() != uid {
            return Err(SyncError::AuthRequired.into());
        }
        sqlx::query("UPDATE venue_files SET storage_path = ? WHERE id = ?")
            .bind(format!("{BUCKET}/{object}"))
            .bind(key)
            .execute(venue.connection())
            .await?;
        Ok(venue.commit().await?)
    }

    /// The last placement going away releases an uploaded model's local
    /// bytes after the same grace period as a removed file. Keep the synced
    /// manifest and remote object so an undo on any device can fetch it.
    pub(super) async fn sweep(&self) -> Result<(), VenueFileError> {
        self.sweep_at(SystemTime::now()).await
    }

    async fn sweep_at(&self, now: SystemTime) -> Result<(), VenueFileError> {
        // One snapshot. A model can be shared between pieces, including
        // differently placed copies (glb:<hash>@...). A pending upload can
        // still be the only copy. Files of other kinds have other owners.
        let named: HashSet<(String, String)> = sqlx::query_as::<_, (String, String)>(
            "SELECT venue_id, sha256 FROM venue_files
             WHERE media_type <> ? OR storage_path IS NOT (? || '/' || venue_id || '/' || sha256)
             UNION ALL
             SELECT venue_id, substr(catalog_ref, 5, 64) FROM venue_nodes
             WHERE catalog_ref GLOB 'glb:*'",
        )
        .bind(crate::services::stage_ops::MODEL_MEDIA_TYPE)
        .bind(BUCKET)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .collect();
        let disk = self.disk.clone();
        blocking(move || Ok(disk.sweep(&named, now)?)).await
    }

    fn retries(&self) -> std::sync::MutexGuard<'_, Retries> {
        self.retries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The row that says the venue has a file. Its bytes are placed first, so a
/// row this device wrote always has them; if the transaction is lost they are
/// an orphan, and swept.
async fn record(
    venue: &mut VenueAccess<'_, Write>,
    hash: &FileHash,
    byte_size: u64,
    name: &str,
    media_type: &str,
) -> Result<(), VenueFileError> {
    let venue_id = venue.venue_id().to_owned();
    let principal = venue.principal().to_owned();
    sqlx::query(
        "INSERT INTO venue_files (id, uid, venue_id, sha256, byte_size, name, media_type)
         VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (id) DO NOTHING",
    )
    .bind(row_id(&venue_id, hash))
    .bind(principal)
    .bind(venue_id)
    .bind(hash.as_str())
    .bind(byte_size as i64)
    .bind(plain_name(name))
    .bind(media_type)
    .execute(venue.connection())
    .await?;
    Ok(())
}

async fn row(connection: &mut sqlx::SqliteConnection, id: &str) -> Result<Row, VenueFileError> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM venue_files WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(connection)
    .await?
    .ok_or(VenueFileError::Refused(Refusal::NotFound))
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, VenueFileError> + Send + 'static,
) -> Result<T, VenueFileError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| VenueFileError::Internal(error.to_string()))?
}

fn row_id(venue_id: &str, hash: &FileHash) -> String {
    row_id_of(venue_id, hash.as_str())
}

fn row_id_of(venue_id: &str, sha256: &str) -> String {
    format!("{venue_id}:{sha256}")
}

fn object(venue_id: &str, hash: &FileHash) -> String {
    format!("{venue_id}/{hash}")
}

/// When to try a refused transfer again. A file that Storage will not take
/// (over the project's limit, say) is hundreds of megabytes each time.
#[derive(Default)]
struct Retries(HashMap<String, (u32, Instant)>);

impl Retries {
    fn due(&self, key: &str, now: Instant) -> bool {
        self.0.get(key).is_none_or(|(_, at)| now >= *at)
    }

    fn failed(&mut self, key: String, now: Instant) {
        let (failures, at) = self.0.entry(key).or_insert((0, now));
        *at = now + (FIRST_RETRY * 2u32.pow((*failures).min(6))).min(LAST_RETRY);
        *failures += 1;
    }
}

#[derive(Clone)]
struct Disk(PathBuf);

impl Disk {
    fn path(&self, venue_id: &str, hash: &FileHash) -> PathBuf {
        self.0.join(venue_id).join(hash.as_str())
    }

    /// A file beside the venues' folders, so giving it its name is a rename.
    fn incoming(&self) -> std::io::Result<NamedTempFile> {
        let directory = self.0.join(INCOMING);
        std::fs::create_dir_all(&directory)?;
        NamedTempFile::new_in(directory)
    }

    fn stage(
        &self,
        source: impl std::io::Read,
    ) -> Result<(NamedTempFile, FileHash, u64), VenueFileError> {
        let mut temp = self.incoming()?;
        let (hash, byte_size) = copy_hashed(source.take(MAX_FILE_BYTES + 1), &mut temp)?;
        match byte_size {
            0 => Err(VenueFileError::Invalid("The file is empty".into())),
            1..=MAX_FILE_BYTES => {
                temp.as_file().sync_all()?;
                Ok((temp, hash, byte_size))
            }
            _ => Err(VenueFileError::Invalid(format!(
                "A venue file can be at most {} MB",
                MAX_FILE_BYTES / (1024 * 1024)
            ))),
        }
    }

    fn sweep(&self, named: &HashSet<(String, String)>, now: SystemTime) -> std::io::Result<()> {
        let older = |path: &Path, than: Duration| -> std::io::Result<bool> {
            let modified = path.metadata()?.modified()?;
            Ok(now.duration_since(modified).is_ok_and(|age| age > than))
        };
        for venue in entries(&self.0)? {
            // A file here is not ours: Finder leaves a `.DS_Store`.
            if !venue.is_dir() {
                continue;
            }
            let Some(venue_id) = venue.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            for path in entries(&venue)? {
                let stem = path.file_stem().and_then(|name| name.to_str());
                let file = (venue_id.to_owned(), stem.unwrap_or_default().to_owned());
                if venue_id == INCOMING {
                    if older(&path, KEEP_INCOMING)? {
                        std::fs::remove_file(&path)?;
                    }
                } else if named.contains(&file) {
                    // Wanted. If it was an orphan, `held` takes it back.
                } else if path.extension().is_none() {
                    std::fs::File::options()
                        .append(true)
                        .open(&path)?
                        .set_modified(now)?;
                    std::fs::rename(&path, path.with_extension(ORPHAN))?;
                } else if older(&path, KEEP_ORPHANS)? {
                    std::fs::remove_file(&path)?;
                }
            }
        }
        Ok(())
    }
}

fn entries(directory: &Path) -> std::io::Result<Vec<PathBuf>> {
    match std::fs::read_dir(directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        entries => entries?.map(|entry| Ok(entry?.path())).collect(),
    }
}

fn copy_hashed(
    mut source: impl std::io::Read,
    destination: &mut impl std::io::Write,
) -> std::io::Result<(FileHash, u64)> {
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut copied = 0;
    loop {
        let read = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        digest.update(&buffer[..read]);
        destination.write_all(&buffer[..read])?;
        copied += read as u64;
    }
    destination.flush()?;
    Ok((digest.into(), copied))
}

fn hash_file(path: &Path) -> std::io::Result<FileHash> {
    Ok(copy_hashed(std::fs::File::open(path)?, &mut std::io::sink())?.0)
}

/// A venue's id arrives by sync and is a folder's name here.
pub(crate) fn is_path_segment(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn is_media_type(text: &str) -> bool {
    let token = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&byte))
    };
    text.len() <= 127
        && text
            .split_once('/')
            .is_some_and(|(kind, sub)| token(kind) && token(sub))
}

/// The last part of a path from any system, as something safe to show and to
/// name a file in an export.
pub(crate) fn plain_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let plain: String = last.chars().filter(|c| !c.is_control()).take(255).collect();
    match plain.trim() {
        "" | "." | ".." => "file".into(),
        plain => plain.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake_storage::FakeStorage;
    use super::*;
    use crate::database::local::{database, state};

    const MESH: &str = "model/gltf-binary";

    struct Device {
        files: VenueFiles,
        _directory: tempfile::TempDir,
    }

    /// Signed in as `user`, in two of Alice's venues Bob belongs to.
    async fn device(user: &str, storage: &FakeStorage) -> Device {
        let directory = tempfile::tempdir().unwrap();
        let (pool, _connections) = database::open_app_db_at(directory.path()).await.unwrap();
        let state_pool = state::init_state_db_at(directory.path()).await.unwrap().0;
        sqlx::raw_sql(
            "INSERT INTO venues (id, uid, name) VALUES
                 ('room', 'alice', 'Room'), ('attic', 'alice', 'Attic');
             INSERT INTO venue_members (id, uid, venue_id, role) VALUES
                 ('m1', 'bob', 'room', 'member'), ('m2', 'bob', 'attic', 'member');",
        )
        .execute(&pool.0)
        .await
        .unwrap();
        auth::install_test_session(&state_pool, user).await;
        auth::arm_write_admission(&pool.0, Some(user))
            .await
            .unwrap();
        let root = StorageRoot::from_path(directory.path().to_owned());
        Device {
            files: VenueFiles::new(pool.0, state_pool, &root).with_remote(storage.url.clone()),
            _directory: directory,
        }
    }

    impl Device {
        async fn run(&self, sql: &str) {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
                .execute(&self.files.pool)
                .await
                .unwrap();
        }

        /// Every row written so far has reached the server.
        async fn rows_uploaded(&self) {
            self.run("DELETE FROM ps_crud").await;
        }

        /// The row of `bytes` as another device would have sent it.
        async fn receive(&self, venue: &str, bytes: &[u8], uploaded: bool) -> FileHash {
            let hash = hash(bytes);
            let path = uploaded.then(|| format!("'{BUCKET}/{venue}/{hash}'"));
            self.run(&format!(
                "INSERT INTO venue_files
                     (id, uid, venue_id, sha256, byte_size, name, media_type, storage_path)
                 VALUES ('{venue}:{hash}', 'alice', '{venue}', '{hash}', {}, 'stage.glb',
                         '{MESH}', {})",
                bytes.len(),
                path.as_deref().unwrap_or("NULL"),
            ))
            .await;
            hash
        }

        async fn upload(&self) -> FileSyncStats {
            let mut stats = FileSyncStats::default();
            self.files
                .upload_pending("alice", "token", &mut stats, &Progress::default())
                .await
                .unwrap();
            stats
        }

        async fn storage_path(&self, hash: &FileHash) -> Option<String> {
            sqlx::query_scalar("SELECT storage_path FROM venue_files WHERE sha256 = ?")
                .bind(hash.as_str())
                .fetch_one(&self.files.pool)
                .await
                .unwrap()
        }
    }

    fn hash(bytes: &[u8]) -> FileHash {
        copy_hashed(bytes, &mut std::io::sink()).unwrap().0
    }

    fn local(file: &VenueFile) -> &Path {
        match &file.availability {
            Availability::Local(path) => path,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn importing_a_file_again_is_the_same_file() {
        let storage = FakeStorage::start(None).await;
        let alice = device("alice", &storage).await;
        let first = alice
            .files
            .import(
                "room",
                "C:\\rigs\\stage.glb",
                MESH,
                &b"mesh"[..],
                Attribution::PERSON,
            )
            .await
            .unwrap();
        let again = alice
            .files
            .import("room", "copy.glb", MESH, &b"mesh"[..], Attribution::PERSON)
            .await
            .unwrap();
        assert_eq!(first, again);
        assert_eq!((first.name.as_str(), first.byte_size), ("stage.glb", 4));
        assert_eq!(std::fs::read(local(&first)).unwrap(), b"mesh");
        assert_eq!(
            alice.files.list("room").await.unwrap(),
            std::slice::from_ref(&first)
        );

        // A second venue's copy is that venue's own.
        let other = alice
            .files
            .import(
                "attic",
                "stage.glb",
                MESH,
                &b"mesh"[..],
                Attribution::PERSON,
            )
            .await
            .unwrap();
        assert_eq!(other.hash, first.hash);
        assert_ne!(local(&other), local(&first));

        let empty = alice
            .files
            .import("room", "a.glb", MESH, &b""[..], Attribution::PERSON)
            .await;
        assert!(matches!(empty, Err(VenueFileError::Invalid(_))));
        assert_eq!(storage.count("POST"), 0, "an import asked the network");
    }

    /// A path names an object that is there: not before the row reached the
    /// server, and not after an upload that was refused.
    #[tokio::test]
    async fn a_row_says_where_its_bytes_are_only_once_they_are_there() {
        let storage = FakeStorage::start(None).await;
        let alice = device("alice", &storage).await;
        let hash = alice
            .files
            .import("room", "stage.glb", MESH, &b"mesh"[..], Attribution::PERSON)
            .await
            .unwrap()
            .hash;
        alice.upload().await;
        assert_eq!(storage.count("POST"), 0, "uploaded ahead of its row");

        alice.rows_uploaded().await;
        storage.refuse("POST", 413);
        let stats = alice.upload().await;
        assert_eq!((stats.venue_files_uploaded, stats.errors.len()), (0, 1));
        assert_eq!(alice.storage_path(&hash).await, None);
        alice.upload().await;
        assert_eq!(
            storage.count("POST"),
            1,
            "a refused upload was sent again at once"
        );

        alice.files.retries().0.clear();
        let stats = alice.upload().await;
        assert_eq!(stats.errors, Vec::<String>::new());
        assert_eq!(stats.venue_files_uploaded, 1);
        let object = format!("{BUCKET}/room/{hash}");
        assert_eq!(storage.object(&object).as_deref(), Some(&b"mesh"[..]));
        assert_eq!(alice.storage_path(&hash).await, Some(object));
    }

    /// The app quit after the last byte and before it wrote the path.
    #[tokio::test]
    async fn an_upload_whose_answer_was_lost_is_not_sent_again() {
        let storage = FakeStorage::start(None).await;
        let alice = device("alice", &storage).await;
        let file = alice
            .files
            .import("room", "stage.glb", MESH, &b"mesh"[..], Attribution::PERSON)
            .await
            .unwrap();
        alice.rows_uploaded().await;
        storage.put(&format!("{BUCKET}/room/{}", file.hash), b"mesh");
        assert_eq!(alice.upload().await.venue_files_uploaded, 1);
        assert_eq!(storage.count("POST"), 0);
        assert!(alice.storage_path(&file.hash).await.is_some());
    }

    /// A second device: the row has arrived, the bytes are in Storage.
    #[tokio::test]
    async fn an_imported_fixture_resolves_once_its_file_is_downloaded() {
        use crate::fixtures::imported;

        let storage = FakeStorage::start(None).await;
        let bob = device("bob", &storage).await;
        let bytes = imported::test_file("Second device", &[("Only", 1)]);
        let digest = hash(&bytes);
        bob.run(&format!(
            "INSERT INTO venue_files
                 (id, uid, venue_id, sha256, byte_size, name, media_type, storage_path)
             VALUES ('room:{digest}', 'alice', 'room', '{digest}', {}, 'probe.gdtf',
                     '{}', '{BUCKET}/room/{digest}')",
            bytes.len(),
            imported::MEDIA_TYPE,
        ))
        .await;
        storage.put(&format!("{BUCKET}/room/{digest}"), &bytes);
        auth::install_test_session(bob.files.state_pool.as_ref().unwrap(), "bob").await;

        let path = imported::fixture_path("room", &digest, "Only");
        let resources = Path::new("");
        assert!(imported::awaiting_file(&path));
        assert!(crate::fixtures::definition(resources, &path).is_err());

        let mut stats = FileSyncStats::default();
        for uid in ["carol", "bob"] {
            bob.files
                .download_missing(imported::MEDIA_TYPE, uid, "token", &mut stats)
                .await
                .unwrap();
        }
        assert_eq!(stats.errors, Vec::<String>::new());
        assert_eq!(stats.venue_files_downloaded, 1);
        assert!(!imported::awaiting_file(&path));
        // Switch away, sweep, then return before the next media pass.
        let file = bob.files.disk.path("room", &digest);
        let parked = file.with_extension(ORPHAN);
        std::fs::rename(&file, &parked).unwrap();
        assert!(!imported::awaiting_file(&path));
        let definition = crate::fixtures::definition(resources, &path).unwrap();
        assert_eq!(definition.model, "Second device");
        assert!(parked.is_file());
        assert_eq!(bob.files.fetch("room", &digest).await.unwrap(), file);
    }

    #[tokio::test]
    async fn a_download_missed_offline_is_made_as_soon_as_storage_answers() {
        let storage = FakeStorage::start(None).await;
        let mut bob = device("bob", &storage).await;
        let hash = bob.receive("room", b"mesh", true).await;
        storage.put(&format!("{BUCKET}/room/{hash}"), b"mesh");

        let mut stats = FileSyncStats::default();
        // Nothing listens on port 1.
        for url in ["http://127.0.0.1:1", &storage.url] {
            assert_eq!(stats.venue_files_downloaded, 0);
            bob.files = bob.files.with_remote(url.to_owned());
            bob.files
                .download_missing(MESH, "bob", "token", &mut stats)
                .await
                .unwrap();
            assert_eq!(stats.errors.len(), 1, "{:?}", stats.errors);
        }
        assert_eq!(stats.venue_files_downloaded, 1);
    }

    /// Anyone in a venue can write a row with a hash they have seen, and this
    /// device may hold that file for a venue they are not in.
    #[tokio::test]
    async fn a_file_of_one_venue_is_not_uploaded_into_another() {
        let storage = FakeStorage::start(None).await;
        let alice = device("alice", &storage).await;
        alice
            .files
            .import(
                "room",
                "secret.glb",
                MESH,
                &b"mesh"[..],
                Attribution::PERSON,
            )
            .await
            .unwrap();
        let hash = alice.receive("attic", b"mesh", false).await;
        alice.rows_uploaded().await;
        alice.upload().await;
        assert!(storage.object(&format!("{BUCKET}/attic/{hash}")).is_none());
        let there = alice.files.resolve("attic", &hash).await.unwrap();
        assert_eq!(there.availability, Availability::Pending);
    }

    #[tokio::test]
    async fn a_fetched_file_is_downloaded_once_and_opens_offline() {
        let storage = FakeStorage::start(None).await;
        let bob = device("bob", &storage).await;
        let hash = bob.receive("room", b"mesh", true).await;
        storage.put(&format!("{BUCKET}/room/{hash}"), b"mesh");
        let file = bob.files.resolve("room", &hash).await.unwrap();
        assert_eq!(file.availability, Availability::Remote);

        let root = StorageRoot::from_path(bob._directory.path().to_owned());
        let local =
            VenueFiles::local(bob.files.pool.clone(), &root).with_remote(storage.url.clone());
        assert!(local.fetch("room", &hash).await.is_err());
        assert_eq!(storage.count("GET"), 0);

        let (stage, export) = tokio::join!(
            bob.files.fetch("room", &hash),
            bob.files.fetch("room", &hash)
        );
        let path = stage.unwrap();
        assert_eq!(path, export.unwrap());
        assert_eq!(local.fetch("room", &hash).await.unwrap(), path);
        assert_eq!(storage.count("GET"), 1);

        drop(storage);
        sqlx::query("DELETE FROM auth_session")
            .execute(bob.files.state_pool.as_ref().unwrap())
            .await
            .unwrap();
        let path = bob.files.fetch("room", &hash).await.unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"mesh");
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_had_says_why_and_leaves_nothing() {
        let storage = FakeStorage::start(None).await;
        let bob = device("bob", &storage).await;
        let pending = bob.receive("room", b"later", false).await;
        let fetched = bob.files.fetch("room", &pending).await;
        assert!(matches!(fetched, Err(VenueFileError::Pending)));
        assert_eq!(storage.count("GET"), 0);

        let hash = bob.receive("room", b"mesh", true).await;
        let object = format!("{BUCKET}/room/{hash}");
        let fetched = bob.files.fetch("room", &hash).await;
        assert!(matches!(fetched, Err(VenueFileError::Missing)));
        for damaged in [&b"mess"[..], b"mes", b"mesh and more"] {
            storage.put(&object, damaged);
            let fetched = bob.files.fetch("room", &hash).await;
            assert!(matches!(fetched, Err(VenueFileError::Damaged)));
        }
        let file = bob.files.resolve("room", &hash).await.unwrap();
        assert_eq!(file.availability, Availability::Remote);
        let incoming = bob.files.disk.0.join(INCOMING);
        assert_eq!(entries(&incoming).unwrap(), Vec::<PathBuf>::new());

        storage.put(&object, b"mesh");
        bob.files.fetch("room", &hash).await.unwrap();
    }

    /// Every later fetch of the file waits for this one.
    #[tokio::test]
    async fn a_storage_that_never_answers_is_given_up() {
        let storage = FakeStorage::start(None).await;
        let mut bob = device("bob", &storage).await;
        // Connections are taken, and nothing reads them.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        bob.files.remote = Storage::new(
            format!("http://{}", silent.local_addr().unwrap()),
            "test-key".into(),
        );
        tokio::time::pause();
        let download = bob.files.download("room", &hash(b"mesh"), 4, "token").await;
        assert!(matches!(
            download,
            Err(VenueFileError::Sync(SyncError::Network(_)))
        ));
    }

    #[tokio::test]
    async fn a_stranger_gets_neither_the_record_nor_the_bytes() {
        let storage = FakeStorage::start(None).await;
        let device = device("alice", &storage).await;
        let hash = device
            .files
            .import("room", "stage.glb", MESH, &b"mesh"[..], Attribution::PERSON)
            .await
            .unwrap()
            .hash;
        auth::arm_write_admission(&device.files.pool, Some("mallory"))
            .await
            .unwrap();
        let refused = |error| matches!(error, VenueFileError::Refused(Refusal::NotFound));
        let files = &device.files;
        assert!(refused(files.resolve("room", &hash).await.unwrap_err()));
        assert!(refused(files.fetch("room", &hash).await.unwrap_err()));
        assert!(refused(files.list("room").await.unwrap_err()));
        assert!(refused(files.remove("room", &hash).await.unwrap_err()));
        let import = files
            .import("room", "a.glb", MESH, &b"theirs"[..], Attribution::PERSON)
            .await;
        assert!(refused(import.unwrap_err()));
    }

    /// Rows come from other people's devices.
    #[tokio::test]
    async fn a_record_cannot_name_a_path_outside_the_store() {
        let storage = FakeStorage::start(None).await;
        let bob = device("bob", &storage).await;
        let venue = "../../evil";
        bob.run(&format!(
            "INSERT INTO venues (id, uid, name) VALUES ('{venue}', 'bob', 'Evil')"
        ))
        .await;
        let hash = bob.receive(venue, b"mesh", true).await;
        let fetched = bob.files.fetch(venue, &hash).await;
        assert!(matches!(fetched, Err(VenueFileError::Invalid(_))));
        let imported = bob
            .files
            .import(venue, "a.glb", MESH, &b"mesh"[..], Attribution::PERSON)
            .await;
        assert!(matches!(imported, Err(VenueFileError::Invalid(_))));
        assert_eq!(storage.count("GET"), 0);
        for name in ["../a", "", &"A".repeat(64), &"a".repeat(63)] {
            assert!(name.parse::<FileHash>().is_err(), "{name:?}");
        }
        assert_eq!(plain_name("../../etc/passwd\n"), "passwd");
        assert_eq!(plain_name(".."), "file");
    }

    #[tokio::test]
    async fn switching_between_two_editors_during_import_publishes_nothing() {
        struct Switch(SqlitePool);
        impl std::io::Read for Switch {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                tokio::runtime::Handle::current()
                    .block_on(auth::arm_write_admission(&self.0, Some("alice")))
                    .unwrap();
                Ok(0)
            }
        }

        let storage = FakeStorage::start(None).await;
        let bob = device("bob", &storage).await;
        let source = std::io::Read::chain(&b"mesh"[..], Switch(bob.files.pool.clone()));
        let result = bob
            .files
            .import("room", "stage.glb", MESH, source, Attribution::PERSON)
            .await;
        assert!(result.is_err());
        assert!(bob.files.list("room").await.unwrap().is_empty());
        assert!(!bob.files.disk.path("room", &hash(b"mesh")).exists());
    }

    #[tokio::test]
    async fn switching_accounts_during_a_download_keeps_nothing() {
        let storage = FakeStorage::start(None).await;
        let mut bob = device("bob", &storage).await;
        let hash = bob.receive("room", b"mesh", true).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        bob.files.remote = Storage::new(
            format!("http://{}", listener.local_addr().unwrap()),
            "test-key".into(),
        );
        let switch = async {
            use tokio::io::AsyncReadExt;
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            auth::arm_write_admission(&bob.files.pool, Some("alice"))
                .await
                .unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nmesh")
                .await
                .unwrap();
        };
        let (fetched, ()) = tokio::join!(bob.files.fetch("room", &hash), switch);
        assert!(fetched.is_err());
        let file = bob.files.resolve("room", &hash).await.unwrap();
        assert_eq!(file.availability, Availability::Remote);
    }

    /// Importing again is what the app asks for when a file has rotted, and
    /// damaged bytes never become the object everyone downloads.
    #[tokio::test]
    async fn a_damaged_local_file_is_not_uploaded_and_importing_replaces_it() {
        let storage = FakeStorage::start(None).await;
        let alice = device("alice", &storage).await;
        let import = || {
            alice
                .files
                .import("room", "stage.glb", MESH, &b"mesh"[..], Attribution::PERSON)
        };
        let file = import().await.unwrap();
        alice.rows_uploaded().await;
        std::fs::write(local(&file), b"mess").unwrap();
        assert_eq!(alice.upload().await.errors.len(), 1);
        assert_eq!(storage.count("POST"), 0);
        assert_eq!(
            std::fs::read(local(&import().await.unwrap())).unwrap(),
            b"mesh"
        );
    }

    #[tokio::test]
    async fn only_the_last_placement_releases_a_backed_up_model() {
        let storage = FakeStorage::start(None).await;
        let alice = device("alice", &storage).await;
        let files = &alice.files;
        let file = files
            .import("room", "tree.glb", MESH, &b"tree"[..], Attribution::PERSON)
            .await
            .unwrap();
        let disk = local(&file);
        files.sweep().await.unwrap();
        assert!(disk.exists(), "pending upload");
        let hash = &file.hash;
        alice.rows_uploaded().await;
        assert_eq!(alice.upload().await.venue_files_uploaded, 1);
        let placed = format!("INSERT INTO venue_nodes (id,venue_id,kind,parent_id,my_socket,their_socket,roll,catalog_ref)
            VALUES ('copy','room','piece','root','origin','floor',0,'glb:{hash}@2,0,0,0,2,0,0,0,2,0,0,0')");
        alice.run(&format!("INSERT INTO venue_nodes(id,venue_id,kind) VALUES ('root','room','venue');
            INSERT INTO venue_nodes(id,venue_id,kind,parent_id,my_socket,their_socket,roll,catalog_ref)
            VALUES ('tree','room','piece','root','origin','floor',0,'glb:{hash}');
            {placed}")).await;
        alice.run("DELETE FROM venue_nodes WHERE id='tree'").await;
        files.sweep().await.unwrap();
        assert!(disk.exists(), "the placed copy still uses it");
        alice.run("DELETE FROM venue_nodes WHERE id='copy'").await;
        files.sweep().await.unwrap();
        assert!(disk.with_extension(ORPHAN).exists());
        alice.run(&placed).await;
        assert_eq!(files.fetch("room", hash).await.unwrap(), disk);
        assert_eq!(std::fs::read(disk).unwrap(), b"tree");
        alice.run("DELETE FROM venue_nodes WHERE id='copy'").await;
        files.sweep().await.unwrap();
        files
            .sweep_at(SystemTime::now() + KEEP_ORPHANS * 2)
            .await
            .unwrap();
        assert!(!disk.exists() && !disk.with_extension(ORPHAN).exists());
        alice.run(&placed).await;
        assert_eq!(
            files.resolve("room", hash).await.unwrap().availability,
            Availability::Remote
        );
    }

    /// A resync takes every row away and brings it back, and a file not yet
    /// uploaded has no other copy.
    #[tokio::test]
    async fn a_file_no_row_names_is_kept_a_while_and_then_deleted() {
        let storage = FakeStorage::start(None).await;
        let alice = device("alice", &storage).await;
        let file = alice
            .files
            .import("room", "stage.glb", MESH, &b"mesh"[..], Attribution::PERSON)
            .await
            .unwrap();
        std::fs::write(alice.files.disk.0.join(".DS_Store"), b"Finder's").unwrap();
        alice.files.remove("room", &file.hash).await.unwrap();
        let gone = alice.files.resolve("room", &file.hash).await;
        assert!(matches!(gone, Err(VenueFileError::Refused(_))));
        alice.files.sweep().await.unwrap();
        alice.receive("room", b"mesh", false).await;
        let back = alice.files.resolve("room", &file.hash).await.unwrap();
        assert_eq!(std::fs::read(local(&back)).unwrap(), b"mesh");

        alice.files.remove("room", &file.hash).await.unwrap();
        alice.files.sweep().await.unwrap();
        let folder = alice.files.disk.0.join("room");
        assert_eq!(entries(&folder).unwrap().len(), 1);
        let much_later = SystemTime::now() + KEEP_ORPHANS * 2;
        alice.files.disk.sweep(&HashSet::new(), much_later).unwrap();
        assert_eq!(entries(&folder).unwrap(), Vec::<PathBuf>::new());
    }

    #[test]
    fn each_refusal_waits_longer_up_to_a_bound() {
        let mut retries = Retries::default();
        let mut now = Instant::now();
        let mut last = Duration::ZERO;
        assert!(retries.due("a", now));
        for _ in 0..40 {
            retries.failed("a".into(), now);
            assert!(!retries.due("a", now) && retries.due("b", now));
            let wait = retries.0["a"].1 - now;
            assert!(wait >= last && wait <= LAST_RETRY);
            last = wait;
            now += wait;
            assert!(retries.due("a", now));
        }
    }
}
