//! Read-only access to the user's Rekordbox library.
//!
//! Every one of these reopens the SQLCipher `master.db` from scratch:
//! `rekordbox::master_db` keeps no handle between reads.
//!
use std::path::PathBuf;

use crate::dispatch::AppServices;
use crate::error::CommandError;
use crate::models::tracks::{ImportRejection, TrackImportFailure, TrackImportResult};
use crate::rekordbox::master_db;
use crate::rekordbox::types::{RekordboxLibraryInfo, RekordboxPlaylist, RekordboxTrack};
use crate::services::tracks::{ImportRequest, LibraryTrack};

use super::tracks::importer;

/// Track count of the auto-discovered library. The DB path is not caller
/// selectable, so this doubles as the existence probe.
pub async fn rekordbox_open_library(
    _services: &AppServices,
) -> Result<RekordboxLibraryInfo, CommandError> {
    master_db::library_info()
        .await
        .map_err(CommandError::Internal)
}

pub async fn rekordbox_list_tracks(
    _services: &AppServices,
) -> Result<Vec<RekordboxTrack>, CommandError> {
    master_db::list_tracks()
        .await
        .map_err(CommandError::Internal)
}

/// Flat playlist list with `parent_id` back-references; the tree is assembled
/// by the caller.
pub async fn rekordbox_list_playlists(
    _services: &AppServices,
) -> Result<Vec<RekordboxPlaylist>, CommandError> {
    master_db::list_playlists()
        .await
        .map_err(CommandError::Internal)
}

pub async fn rekordbox_get_playlist_tracks(
    _services: &AppServices,
    playlist_id: String,
) -> Result<Vec<RekordboxTrack>, CommandError> {
    master_db::playlist_tracks(&playlist_id)
        .await
        .map_err(CommandError::Internal)
}

pub async fn rekordbox_search_tracks(
    _services: &AppServices,
    query: String,
) -> Result<Vec<RekordboxTrack>, CommandError> {
    master_db::search_tracks(&query)
        .await
        .map_err(CommandError::Internal)
}

pub async fn rekordbox_import_tracks(
    services: &AppServices,
    track_uuids: Vec<String>,
) -> Result<TrackImportResult, CommandError> {
    let principal = services.require_session().await?;
    let rows = master_db::list_tracks()
        .await
        .map_err(CommandError::Internal)?;
    let requests = track_uuids.into_iter().map(|uuid| {
        let Some(row) = rows.iter().find(|row| row.uuid == uuid) else {
            return Err(TrackImportFailure {
                message: format!("Rekordbox track with UUID {uuid} not found"),
                source_id: uuid,
                name: None,
                reason: ImportRejection::Missing,
            });
        };
        Ok(ImportRequest::Library(LibraryTrack {
            audio_path: row
                .file_path
                .as_ref()
                .map(PathBuf::from)
                .ok_or_else(|| format!("No file path for Rekordbox track {uuid}")),
            source_id: uuid,
            title: row.title.clone(),
            artist: row.artist.clone(),
            album: row.album.clone(),
            filename: row.filename.clone(),
        }))
    });
    Ok(importer(services)
        .import(principal, "rekordbox", requests.collect())
        .await?)
}
