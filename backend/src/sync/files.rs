//! An upload writes the bytes first and `storage_path` second, so a row never
//! claims bytes that are not there. A download lands in a temp file and is
//! renamed atomically, for the same reason.

use sqlx::SqlitePool;

use super::error::SyncError;
use crate::storage::StorageRoot;
use crate::sync::supabase::Storage;
use crate::sync::triggers::{AttributedWrite, Attribution};

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct FileSyncStats {
    pub audio_uploaded: usize,
    pub stems_uploaded: usize,
    pub art_uploaded: usize,
    pub figures_uploaded: usize,
    pub stems_downloaded: usize,
    pub art_downloaded: usize,
    pub errors: Vec<String>,
}

fn stem_content_type(ext: &str) -> &'static str {
    match ext {
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "mp3" => "audio/mpeg",
        _ => "audio/wav",
    }
}

/// Write bytes to a temp file alongside `dest`, then atomically rename.
/// This prevents partial/corrupt files if the process is interrupted.
fn atomic_write(dest: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = dest.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

/// Put one object, then `record` where it landed: the row claims the bytes
/// only once they are there. `false` with the cause in `errors`, under
/// `what`, when either half fails — one row's failure must not skip the rest.
async fn upload<Record, Recorded>(
    remote: &Storage,
    token: &str,
    (bucket, object): (&str, &str),
    (bytes, content_type): (Vec<u8>, &str),
    what: &str,
    errors: &mut Vec<String>,
    record: Record,
) -> bool
where
    Record: FnOnce(String) -> Recorded,
    Recorded: std::future::Future<Output = Result<(), String>>,
{
    match remote
        .upload_file(bucket, object, bytes, content_type, token)
        .await
    {
        Ok(full_path) => match record(full_path).await {
            Ok(()) => true,
            Err(e) => {
                errors.push(format!("db update {what}: {e}"));
                false
            }
        },
        Err(e) => {
            errors.push(format!("upload {what}: {e}"));
            false
        }
    }
}

/// Write down where an upload landed. Nobody edited the row: the app moved
/// its bytes, so the change uploads as `app:media-sync` and the server's
/// history does not put it on the person.
pub(super) async fn record_upload(
    pool: &SqlitePool,
    query: sqlx::query::Query<'_, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
) -> Result<(), String> {
    let mut write = AttributedWrite::begin(pool, Attribution::MEDIA_SYNC).await?;
    query
        .execute(write.connection())
        .await
        .map_err(|error| error.to_string())?;
    write.commit().await
}

async fn download(
    remote: &Storage,
    token: &str,
    storage_path: &str,
    what: &str,
    errors: &mut Vec<String>,
    dest: impl FnOnce(&str) -> std::io::Result<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    let (bucket, object) = storage_path.split_once('/')?;
    let bytes = match remote.download_file(bucket, object, token).await {
        Ok(bytes) => bytes,
        Err(e) => {
            errors.push(format!("download {what}: {e}"));
            return None;
        }
    };
    match dest(object).and_then(|dest| atomic_write(&dest, &bytes).map(|()| dest)) {
        Ok(dest) => Some(dest),
        Err(e) => {
            errors.push(format!("write {what}: {e}"));
            None
        }
    }
}

#[derive(sqlx::FromRow)]
struct PendingAudioUpload {
    id: String,
    track_hash: String,
    file_path: String,
}

pub async fn upload_pending_audio(
    pool: &SqlitePool,
    remote: &Storage,
    uid: &str,
    token: &str,
    stats: &mut FileSyncStats,
    progress: &super::progress::Progress,
) -> Result<(), SyncError> {
    let rows = sqlx::query_as::<_, PendingAudioUpload>(
        "SELECT id, track_hash, file_path FROM tracks
         WHERE uid = ? AND storage_path IS NULL AND file_path LIKE ?",
    )
    .bind(uid)
    .bind(format!("%.{}", crate::audio::stored::EXTENSION))
    .fetch_all(pool)
    .await?;

    progress.upload_phase("Uploading audio", Some(rows.len()), "files");
    for row in &rows {
        let _item = progress.item();
        let file_path = std::path::Path::new(&row.file_path);
        if !file_path.exists() {
            continue;
        }

        let bytes = match std::fs::read(file_path) {
            Ok(bytes) => bytes,
            Err(e) => {
                stats.errors.push(format!("read audio {}: {e}", row.id));
                continue;
            }
        };
        let storage_path = format!("{uid}/{}/audio.ogg", row.track_hash);

        let recorded = upload(
            remote,
            token,
            ("track-audio", &storage_path),
            (bytes, "audio/ogg"),
            &format!("audio {}", row.id),
            &mut stats.errors,
            |full_path| async move {
                record_upload(
                    pool,
                    sqlx::query("UPDATE tracks SET storage_path = ? WHERE id = ?")
                        .bind(full_path)
                        .bind(&row.id),
                )
                .await
            },
        )
        .await;
        stats.audio_uploaded += usize::from(recorded);
    }

    Ok(())
}

#[derive(sqlx::FromRow)]
struct PendingStemUpload {
    track_id: String,
    track_hash: String,
    stem_name: String,
    stem_file_path: String,
}

pub async fn upload_pending_stems(
    pool: &SqlitePool,
    remote: &Storage,
    uid: &str,
    token: &str,
    stats: &mut FileSyncStats,
    progress: &super::progress::Progress,
) -> Result<(), SyncError> {
    let rows = sqlx::query_as::<_, PendingStemUpload>(
        "SELECT ts.track_id, t.track_hash, ts.stem_name, ts.file_path AS stem_file_path
         FROM track_stems ts
         JOIN tracks t ON ts.track_id = t.id
         WHERE t.uid = ? AND ts.storage_path IS NULL",
    )
    .bind(uid)
    .fetch_all(pool)
    .await?;

    progress.upload_phase("Uploading stems", Some(rows.len()), "files");
    for row in &rows {
        let _item = progress.item();
        let file_path = std::path::Path::new(&row.stem_file_path);
        if !file_path.exists() {
            continue;
        }

        let ext = file_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("wav");
        let storage_path = format!("{uid}/{}/stems/{}.{ext}", row.track_hash, row.stem_name);
        let content_type = stem_content_type(ext);

        let bytes = match std::fs::read(file_path) {
            Ok(b) => b,
            Err(e) => {
                stats
                    .errors
                    .push(format!("read stem {}/{}: {e}", row.track_id, row.stem_name));
                continue;
            }
        };

        let recorded = upload(
            remote,
            token,
            ("track-stems", &storage_path),
            (bytes, content_type),
            &format!("stem {}/{}", row.track_id, row.stem_name),
            &mut stats.errors,
            |full_path| async move {
                record_upload(
                    pool,
                    sqlx::query(
                        "UPDATE track_stems SET storage_path = ?
                          WHERE track_id = ? AND stem_name = ?",
                    )
                    .bind(full_path)
                    .bind(&row.track_id)
                    .bind(&row.stem_name),
                )
                .await
            },
        )
        .await;
        stats.stems_uploaded += usize::from(recorded);
    }

    Ok(())
}

#[derive(sqlx::FromRow)]
struct PendingArtUpload {
    id: String,
    track_hash: String,
    album_art_path: String,
    album_art_mime: String,
}

pub async fn upload_pending_album_art(
    pool: &SqlitePool,
    remote: &Storage,
    uid: &str,
    token: &str,
    stats: &mut FileSyncStats,
    progress: &super::progress::Progress,
) -> Result<(), SyncError> {
    let rows = sqlx::query_as::<_, PendingArtUpload>(
        "SELECT id, track_hash, album_art_path, album_art_mime FROM tracks
         WHERE uid = ? AND album_art_storage_path IS NULL
           AND album_art_path IS NOT NULL AND album_art_path != ''",
    )
    .bind(uid)
    .fetch_all(pool)
    .await?;

    progress.upload_phase("Uploading cover art", Some(rows.len()), "files");
    for row in &rows {
        let _item = progress.item();
        let file_path = std::path::Path::new(&row.album_art_path);
        if !file_path.exists() {
            continue;
        }

        let ext = crate::storage::art_extension(Some(&row.album_art_mime));
        let storage_path = format!("{uid}/{}/cover.{ext}", row.track_hash);

        let bytes = match std::fs::read(file_path) {
            Ok(b) => b,
            Err(e) => {
                stats.errors.push(format!("read art {}: {e}", row.id));
                continue;
            }
        };

        let recorded = upload(
            remote,
            token,
            ("track-audio", &storage_path),
            (bytes, &row.album_art_mime),
            &format!("art {}", row.id),
            &mut stats.errors,
            |full_path| async move {
                record_upload(
                    pool,
                    sqlx::query("UPDATE tracks SET album_art_storage_path = ? WHERE id = ?")
                        .bind(full_path)
                        .bind(&row.id),
                )
                .await
            },
        )
        .await;
        stats.art_uploaded += usize::from(recorded);
    }

    Ok(())
}

/// The queued figures under a path prefix that a message outside every held
/// conversation shows. A message names its figure by path.
const PENDING_FIGURES: &str = "SELECT path FROM agent_figure_uploads AS queued
     WHERE path LIKE ? AND EXISTS (
         SELECT 1 FROM agent_thread_messages AS message
         WHERE instr(message.parts_json, queued.path) > 0
           AND message.created_in_thread_id NOT IN (SELECT thread_id FROM held_threads))";

/// Upload the python figures this device queued for `uid`. A figure's row
/// says where it goes and the cache holds its bytes; the row goes once the
/// object is there. A figure goes with a message that shows it: one that
/// only a conversation held on this device ([`super::chats`]) shows stays
/// queued.
pub async fn upload_pending_agent_figures(
    pool: &SqlitePool,
    remote: &Storage,
    uid: &str,
    token: &str,
    stats: &mut FileSyncStats,
    storage: &StorageRoot,
    progress: &super::progress::Progress,
) -> Result<(), SyncError> {
    use crate::agent::figures;

    let paths: Vec<String> = sqlx::query_scalar(PENDING_FIGURES)
        .bind(format!("{}/{uid}/%", figures::BUCKET))
        .fetch_all(pool)
        .await?;

    progress.upload_phase("Uploading figures", Some(paths.len()), "files");
    for path in &paths {
        let _item = progress.item();
        let object = &path[figures::BUCKET.len() + 1..];
        let bytes = match std::fs::read(figures::cached(&storage, path)) {
            Ok(bytes) => bytes,
            Err(e) => {
                // A cache file that is gone can never be uploaded from here.
                if e.kind() == std::io::ErrorKind::NotFound {
                    sqlx::query("DELETE FROM agent_figure_uploads WHERE path = ?")
                        .bind(path)
                        .execute(pool)
                        .await?;
                }
                stats.errors.push(format!("read figure {path}: {e}"));
                continue;
            }
        };
        let recorded = upload(
            remote,
            token,
            (figures::BUCKET, object),
            (bytes, "image/png"),
            &format!("figure {path}"),
            &mut stats.errors,
            |_| async move {
                sqlx::query("DELETE FROM agent_figure_uploads WHERE path = ?")
                    .bind(path)
                    .execute(pool)
                    .await
                    .map(drop)
                    .map_err(|error| error.to_string())
            },
        )
        .await;
        stats.figures_uploaded += usize::from(recorded);
    }

    Ok(())
}

/// Downloaded metadata can belong to another principal, just like pulled rows.
/// Keep admission inside the database transaction and outside the network/file
/// work so failures roll it back without exposing it to ordinary local edits.
async fn apply_download_metadata(
    pool: &SqlitePool,
    query: sqlx::query::Query<'_, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
) -> Result<u64, SyncError> {
    use crate::database::local::write_admission::{enter_remote_writes, leave_remote_writes};

    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    enter_remote_writes(&mut transaction)
        .await
        .map_err(SyncError::Local)?;
    let changed = query.execute(&mut *transaction).await?.rows_affected();
    leave_remote_writes(&mut transaction)
        .await
        .map_err(SyncError::Local)?;
    transaction.commit().await?;
    Ok(changed)
}

#[derive(sqlx::FromRow)]
struct PendingStemDownload {
    track_id: String,
    track_hash: String,
    stem_name: String,
    file_path: String,
    storage_path: String,
}

pub async fn download_pending_stems(
    pool: &SqlitePool,
    remote: &Storage,
    storage: &StorageRoot,
    token: &str,
    stats: &mut FileSyncStats,
    progress: &super::progress::Progress,
) -> Result<(), SyncError> {
    let rows = sqlx::query_as::<_, PendingStemDownload>(
        "SELECT ts.track_id, t.track_hash, ts.stem_name, ts.file_path, ts.storage_path
         FROM track_stems ts JOIN tracks t ON t.id = ts.track_id
         WHERE ts.storage_path IS NOT NULL AND t.file_path NOT LIKE '%.stub'
         ORDER BY ts.track_id, ts.stem_name",
    )
    .fetch_all(pool)
    .await?;
    let pending: Vec<_> = rows
        .into_iter()
        .filter(|row| !std::path::Path::new(&row.file_path).is_file())
        .collect();
    progress.phase("Downloading stems", Some(pending.len()), "files");
    for row in pending {
        let _item = progress.item();
        let Some(dest) = download(
            remote,
            token,
            &row.storage_path,
            &format!("stem {}/{}", row.track_id, row.stem_name),
            &mut stats.errors,
            |object| {
                let stems_dir = storage.stems_dir(&row.track_hash);
                std::fs::create_dir_all(&stems_dir)?;
                let ext = object.rsplit('.').next().unwrap_or("wav");
                Ok(stems_dir.join(format!("{}.{ext}", row.stem_name)))
            },
        )
        .await
        else {
            continue;
        };
        match apply_download_metadata(
            pool,
            sqlx::query(
                "UPDATE track_stems SET file_path = ?
             WHERE track_id = ? AND stem_name = ? AND storage_path = ?",
            )
            .bind(dest.to_string_lossy().as_ref())
            .bind(&row.track_id)
            .bind(&row.stem_name)
            .bind(&row.storage_path),
        )
        .await
        {
            Ok(0) => continue,
            Ok(_) => stats.stems_downloaded += 1,
            Err(error) => stats.errors.push(format!(
                "db update stem {}/{}: {error}",
                row.track_id, row.stem_name
            )),
        }
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct PendingArtDownload {
    id: String,
    track_hash: String,
    album_art_storage_path: String,
    album_art_mime: Option<String>,
}

pub async fn download_pending_album_art(
    pool: &SqlitePool,
    remote: &Storage,
    storage: &StorageRoot,
    token: &str,
    stats: &mut FileSyncStats,
    progress: &super::progress::Progress,
) -> Result<(), SyncError> {
    let rows = sqlx::query_as::<_, PendingArtDownload>(
        "SELECT id, track_hash, album_art_storage_path, album_art_mime FROM tracks
         WHERE album_art_storage_path IS NOT NULL
           AND (album_art_path IS NULL OR album_art_path = '')",
    )
    .fetch_all(pool)
    .await?;

    let art_dir = storage.art_dir();

    progress.phase("Downloading cover art", Some(rows.len()), "files");
    for row in &rows {
        let _item = progress.item();
        let Some(dest) = download(
            remote,
            token,
            &row.album_art_storage_path,
            &format!("art {}", row.id),
            &mut stats.errors,
            |_| {
                std::fs::create_dir_all(&art_dir)?;
                let ext = crate::storage::art_extension(row.album_art_mime.as_deref());
                Ok(art_dir.join(format!("{}.{ext}", row.track_hash)))
            },
        )
        .await
        else {
            continue;
        };

        if let Err(e) = apply_download_metadata(
            pool,
            sqlx::query("UPDATE tracks SET album_art_path = ? WHERE id = ?")
                .bind(dest.to_string_lossy().as_ref())
                .bind(&row.id),
        )
        .await
        {
            stats.errors.push(format!("db update art {}: {e}", row.id));
            continue;
        }

        stats.art_downloaded += 1;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::local::{auth, database};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A device that only syncs has never imported or analyzed a track, so
    /// nothing else has made `tracks/art` yet. Its cover art lands anyway.
    #[tokio::test]
    async fn album_art_downloads_into_fresh_storage() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nart")
                .await
                .unwrap();
        });
        let directory = tempfile::tempdir().unwrap();
        let pool = database::init_app_db_at(directory.path()).await.unwrap().0;
        sqlx::query(
            "INSERT INTO tracks (id, uid, track_hash, title, file_path, album_art_storage_path, album_art_mime)
             VALUES ('track', 'alice', 'hash', 'Remote track', 'hash.stub', 'track-audio/alice/hash/cover.jpg', 'image/jpeg')",
        )
        .execute(&pool)
        .await
        .unwrap();
        auth::arm_write_admission(&pool, Some("alice"))
            .await
            .unwrap();
        let storage = StorageRoot::from_path(directory.path().join("library"));
        assert!(!storage.art_dir().exists());
        let mut stats = FileSyncStats::default();

        download_pending_album_art(
            &pool,
            &Storage::new(url, "test-key".into()),
            &storage,
            "token",
            &mut stats,
            &crate::sync::progress::Progress::default(),
        )
        .await
        .unwrap();
        server.await.unwrap();

        assert_eq!(stats.errors, Vec::<String>::new());
        assert_eq!(stats.art_downloaded, 1);
        let path: String =
            sqlx::query_scalar("SELECT album_art_path FROM tracks WHERE id = 'track'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(std::path::Path::new(&path).starts_with(storage.art_dir()));
        assert_eq!(std::fs::read(&path).unwrap(), b"art");
    }

    /// A figure uploads for a message that syncs: not for one in a held
    /// conversation, and not once no message shows it.
    #[tokio::test]
    async fn a_figure_waits_for_a_message_outside_every_held_conversation() {
        let directory = tempfile::tempdir().unwrap();
        let pool = database::init_app_db_at(directory.path()).await.unwrap().0;
        let figure = |name: &str| format!("agent-figures/alice/{name}.png");
        for name in ["held", "both", "open", "shown-nowhere"] {
            sqlx::query("INSERT INTO agent_figure_uploads (path) VALUES (?)")
                .bind(figure(name))
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO held_threads (thread_id, uid) VALUES ('kept', 'alice')")
            .execute(&pool)
            .await
            .unwrap();
        for (id, thread, shown) in [
            ("m1", "kept", ["held", "both"]),
            ("m2", "out", ["both", "open"]),
        ] {
            let parts = serde_json::json!([{ "figures": shown.map(figure) }]);
            sqlx::query(
                "INSERT INTO agent_thread_messages
                     (id, uid, principal_key, created_in_thread_id, depth, role, parts_json)
                 VALUES (?, 'alice', 'signed-in:alice', ?, 0, 'assistant', ?)",
            )
            .bind(id)
            .bind(thread)
            .bind(parts.to_string())
            .execute(&pool)
            .await
            .unwrap();
        }

        let mut pending: Vec<String> = sqlx::query_scalar(PENDING_FIGURES)
            .bind("agent-figures/alice/%")
            .fetch_all(&pool)
            .await
            .unwrap();
        pending.sort();

        assert_eq!(pending, [figure("both"), figure("open")]);
    }
}
