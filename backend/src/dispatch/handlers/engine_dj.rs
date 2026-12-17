//! Read-only access to an Engine DJ (Denon) library.
//!
//! `library_path` is the Engine Library *root folder*; `open_engine_db` appends
//! `Database2/m.db`. Each command opens a read-only, single-connection pool and
//! closes it again, so Luma never holds a lock on the user's library.
//!
use std::future::Future;

use sqlx::SqlitePool;

use crate::database::local::settings::{delete_setting, get_all_settings, update_setting};
use crate::dispatch::AppServices;
use crate::engine_dj;
use crate::engine_dj::types::{EngineDjLibraryInfo, EngineDjPlaylist, EngineDjTrack};
use crate::error::CommandError;
use crate::models::tracks::{ImportRejection, TrackImportFailure, TrackImportResult};
use crate::services::tracks::{ImportRequest, LibraryTrack};
use crate::settings::key;

use super::tracks::importer;

/// Open the library, run one read against it, close it.
///
/// The close runs on the failure path too, so a failed read never leaves the
/// pool holding a lock on the user's library until drop.
pub(crate) async fn with_library<T, F, Fut>(library_path: &str, read: F) -> Result<T, CommandError>
where
    F: FnOnce(SqlitePool) -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    let pool = engine_dj::db::open_engine_db(library_path).await?;
    let result = read(pool.clone()).await;
    pool.close().await;
    result.map_err(CommandError::Internal)
}

/// Library identity and size. A library that opens is the one
/// [`engine_dj_library_path`] names from then on; a folder that holds none is
/// refused and changes nothing, so a wrong pick is never remembered.
pub async fn engine_dj_open_library(
    services: &AppServices,
    library_path: String,
) -> Result<EngineDjLibraryInfo, CommandError> {
    // `get_library_info` echoes the path back in its result, so this is the one
    // read that needs it inside the closure as well as outside.
    let echoed = library_path.clone();
    let library = with_library(&library_path, |pool| async move {
        engine_dj::db::get_library_info(&pool, &echoed).await
    })
    .await?;
    let settings = &services.db.0;
    // The default is not stored, so it follows the Music folder if that moves.
    let remembered = if library_path == default_library_path() {
        delete_setting(settings, key::ENGINE_DJ_LIBRARY).await
    } else {
        update_setting(settings, key::ENGINE_DJ_LIBRARY, &library_path).await
    };
    if let Err(error) = remembered {
        log::warn!("Could not remember the Engine DJ library: {error}");
    }
    Ok(library)
}

/// Flat playlist list ordered by title; `parent_id` back-references let the
/// caller assemble the tree.
pub async fn engine_dj_list_playlists(
    _services: &AppServices,
    library_path: String,
) -> Result<Vec<EngineDjPlaylist>, CommandError> {
    with_library(&library_path, |pool| async move {
        engine_dj::db::list_playlists(&pool).await
    })
    .await
}

pub async fn engine_dj_list_tracks(
    _services: &AppServices,
    library_path: String,
) -> Result<Vec<EngineDjTrack>, CommandError> {
    with_library(&library_path, |pool| async move {
        engine_dj::db::list_tracks(&pool).await
    })
    .await
}

/// One playlist's tracks, ordered by title rather than by the DJ's manual
/// order, and non-recursive: child playlists are not included.
pub async fn engine_dj_get_playlist_tracks(
    _services: &AppServices,
    library_path: String,
    playlist_id: i64,
) -> Result<Vec<EngineDjTrack>, CommandError> {
    with_library(&library_path, |pool| async move {
        engine_dj::db::get_playlist_tracks(&pool, playlist_id).await
    })
    .await
}

/// Substring search across title/artist/filename over the whole library,
/// silently capped at 200 rows by the query.
pub async fn engine_dj_search_tracks(
    _services: &AppServices,
    library_path: String,
    query: String,
) -> Result<Vec<EngineDjTrack>, CommandError> {
    with_library(&library_path, |pool| async move {
        engine_dj::db::search_tracks(&pool, &query).await
    })
    .await
}

/// The library to open: the last one that opened on this computer, or where
/// Engine DJ puts one by default. It may not be there, when its drive is
/// unplugged: callers probe with [`engine_dj_open_library`].
pub async fn engine_dj_library_path(services: &AppServices) -> Result<String, CommandError> {
    let chosen = get_all_settings(&services.db.0)
        .await?
        .remove(key::ENGINE_DJ_LIBRARY);
    Ok(chosen.unwrap_or_else(default_library_path))
}

fn default_library_path() -> String {
    engine_dj::default_library_path()
        .to_string_lossy()
        .into_owned()
}

pub async fn engine_dj_import_tracks(
    services: &AppServices,
    library_path: String,
    track_ids: Vec<i64>,
) -> Result<TrackImportResult, CommandError> {
    let principal = services.require_session().await?;
    let path = library_path.as_str();
    let (database_uuid, rows) = with_library(path, |pool| async move {
        let info = engine_dj::db::get_library_info(&pool, path).await?;
        let tracks = engine_dj::db::list_tracks(&pool).await?;
        Ok((info.database_uuid, tracks))
    })
    .await?;
    let requests = track_ids.into_iter().map(|id| {
        let row = rows
            .iter()
            .find(|row| row.id == id)
            .ok_or_else(|| TrackImportFailure {
                source_id: id.to_string(),
                name: None,
                reason: ImportRejection::Missing,
                message: format!("Engine DJ track {id} not found"),
            })?;
        Ok(ImportRequest::Library(LibraryTrack {
            source_id: format!("{database_uuid}:{}", row.id),
            title: row.title.clone(),
            artist: row.artist.clone(),
            album: row.album.clone(),
            filename: Some(row.filename.clone()),
            audio_path: Ok(engine_dj::resolve_engine_path(&library_path, &row.path)),
        }))
    });
    Ok(importer(services)
        .import(principal, "engine_dj", requests.collect())
        .await?)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use sqlx::sqlite::SqliteConnectOptions;

    use super::*;
    use crate::test_support;

    /// An empty Engine Library under `root`, as its path.
    async fn library(root: &Path) -> String {
        let library = root.join("Engine Library");
        let database = library.join("Database2");
        std::fs::create_dir_all(&database).unwrap();
        let options = SqliteConnectOptions::new()
            .filename(database.join("m.db"))
            .create_if_missing(true);
        let pool = SqlitePool::connect_with(options).await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE Information (uuid TEXT);
             INSERT INTO Information VALUES ('a-library');
             CREATE TABLE Track (id INTEGER PRIMARY KEY);",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
        library.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn the_last_library_that_opened_is_the_one_to_open() {
        let luma = tempfile::tempdir().unwrap();
        let drive = tempfile::tempdir().unwrap();
        let services =
            test_support::signed_in(luma.path(), test_support::resources_with(luma.path(), &[]))
                .await;
        let to_open = || async { engine_dj_library_path(&services).await.unwrap() };
        assert_eq!(to_open().await, default_library_path());

        let chosen = library(drive.path()).await;
        engine_dj_open_library(&services, chosen.clone())
            .await
            .unwrap();
        assert_eq!(to_open().await, chosen);

        let wrong = drive.path().join("Photos").to_string_lossy().into_owned();
        assert!(matches!(
            engine_dj_open_library(&services, wrong).await,
            Err(CommandError::NotFound(_))
        ));
        assert_eq!(to_open().await, chosen);

        // Its drive is unplugged: still the one to open, and it says so.
        std::fs::remove_dir_all(&chosen).unwrap();
        assert!(matches!(
            engine_dj_open_library(&services, chosen.clone()).await,
            Err(CommandError::NotFound(_))
        ));
        assert_eq!(to_open().await, chosen);
    }
}
