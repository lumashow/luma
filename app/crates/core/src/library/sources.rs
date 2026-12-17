use std::future::Future;

use luma_lib::dispatch::{
    ArtworkRef, EngineDjPlaylist, EngineDjTrack, RekordboxPlaylist, RekordboxTrack, handlers,
};

use super::{Cause, Library, LibraryError};

/// Source-specific identifiers remain opaque strings above this seam.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrackSource {
    EngineDj { library_path: String },
    Rekordbox,
}

impl TrackSource {
    /// The Engine DJ library a person means by the folder they picked.
    pub fn engine_dj_in(chosen: &std::path::Path) -> Self {
        Self::EngineDj {
            library_path: luma_lib::dispatch::engine_library_in(chosen)
                .to_string_lossy()
                .into_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SourceLibrary {
    pub identity: Option<String>,
    pub track_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcePlaylist {
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub track_count: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SourceTrack {
    pub id: String,
    /// Absolute: a source with relative paths has them resolved on the way in.
    pub file_path: Option<String>,
    pub filename: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub bpm: Option<f64>,
    pub duration_seconds: Option<f64>,
    /// The file's own tags are the fallback — see [`Library::source_artwork`].
    pub art: Option<ArtworkRef>,
}

impl From<EngineDjPlaylist> for SourcePlaylist {
    fn from(row: EngineDjPlaylist) -> Self {
        Self {
            id: row.id.to_string(),
            name: row.title,
            parent_id: row.parent_id.map(|id| id.to_string()),
            track_count: row.track_count.try_into().unwrap_or(0),
        }
    }
}

impl From<RekordboxPlaylist> for SourcePlaylist {
    fn from(row: RekordboxPlaylist) -> Self {
        Self {
            id: row.id,
            name: row.name,
            parent_id: row.parent_id,
            track_count: row.track_count,
        }
    }
}

fn engine_root(source: &TrackSource) -> String {
    match source {
        TrackSource::EngineDj { library_path } => library_path.clone(),
        TrackSource::Rekordbox => String::new(),
    }
}

/// Engine stores paths relative to the
/// library folder (`../../Music/x.mp3`), so they are resolved here, once,
/// rather than by every consumer that wants to open the file — a preview,
/// a cover read.
fn engine_source_track(library_path: &str, row: EngineDjTrack) -> SourceTrack {
    let file_path = luma_lib::dispatch::resolve_engine_path(library_path, &row.path);
    SourceTrack {
        id: row.id.to_string(),
        file_path: Some(file_path.to_string_lossy().into_owned()),
        filename: Some(row.filename),
        title: row.title,
        artist: row.artist,
        album: row.album,
        bpm: row.bpm_analyzed,
        duration_seconds: row.length,
        art: row.album_art_id.map(|album_art_id| ArtworkRef::EngineDj {
            library_path: library_path.to_string(),
            album_art_id,
        }),
    }
}

impl From<RekordboxTrack> for SourceTrack {
    fn from(row: RekordboxTrack) -> Self {
        Self {
            id: row.uuid,
            file_path: row.file_path,
            filename: row.filename,
            title: row.title,
            artist: row.artist,
            album: row.album,
            bpm: row.bpm,
            duration_seconds: row.duration_seconds,
            art: row.artwork_path.map(ArtworkRef::File),
        }
    }
}

impl Library {
    /// The Engine DJ library to open. The source picker owns no
    /// product-specific path rules; it asks the adapter for the path and
    /// carries the opaque result in [`TrackSource`].
    pub fn engine_dj_source(
        &self,
    ) -> impl Future<Output = Result<TrackSource, LibraryError>> + use<> {
        let path = self.call("engine_dj_library_path", |services| async move {
            handlers::engine_dj::engine_dj_library_path(&services).await
        });
        async move {
            Ok(TrackSource::EngineDj {
                library_path: path.await?,
            })
        }
    }

    pub fn source_library(
        &self,
        source: TrackSource,
    ) -> impl Future<Output = Result<SourceLibrary, LibraryError>> + use<> {
        let engine = match &source {
            TrackSource::EngineDj { library_path } => {
                let library_path = library_path.clone();
                Some(self.call("engine_dj_open_library", |services| async move {
                    handlers::engine_dj::engine_dj_open_library(&services, library_path).await
                }))
            }
            TrackSource::Rekordbox => None,
        };
        let rekordbox = match &source {
            TrackSource::Rekordbox => {
                Some(self.call("rekordbox_open_library", |services| async move {
                    handlers::rekordbox::rekordbox_open_library(&services).await
                }))
            }
            TrackSource::EngineDj { .. } => None,
        };
        async move {
            match (engine, rekordbox) {
                (Some(opened), None) => {
                    let opened = opened.await?;
                    Ok(SourceLibrary {
                        identity: Some(opened.database_uuid),
                        track_count: opened.track_count.try_into().unwrap_or(0),
                    })
                }
                (None, Some(opened)) => {
                    let opened = opened.await?;
                    Ok(SourceLibrary {
                        identity: None,
                        track_count: opened.track_count,
                    })
                }
                _ => unreachable!("one source produces exactly one call"),
            }
        }
    }

    /// Flat source playlists; `parent_id` is enough for the dialog to build a
    /// shared tree without knowing which DJ product produced it.
    pub fn source_playlists(
        &self,
        source: TrackSource,
    ) -> impl Future<Output = Result<Vec<SourcePlaylist>, LibraryError>> + use<> {
        let engine = match &source {
            TrackSource::EngineDj { library_path } => {
                let library_path = library_path.clone();
                Some(
                    self.call("engine_dj_list_playlists", |services| async move {
                        handlers::engine_dj::engine_dj_list_playlists(&services, library_path).await
                    }),
                )
            }
            TrackSource::Rekordbox => None,
        };
        let rekordbox = match &source {
            TrackSource::Rekordbox => Some(
                self.call("rekordbox_list_playlists", |services| async move {
                    handlers::rekordbox::rekordbox_list_playlists(&services).await
                }),
            ),
            TrackSource::EngineDj { .. } => None,
        };
        async move {
            match (engine, rekordbox) {
                (Some(rows), None) => {
                    Ok(rows.await?.into_iter().map(SourcePlaylist::from).collect())
                }
                (None, Some(rows)) => {
                    Ok(rows.await?.into_iter().map(SourcePlaylist::from).collect())
                }
                _ => unreachable!("one source produces exactly one call"),
            }
        }
    }

    /// The whole selected source library in its native stable ordering.
    pub fn source_tracks(
        &self,
        source: TrackSource,
    ) -> impl Future<Output = Result<Vec<SourceTrack>, LibraryError>> + use<> {
        let engine = match &source {
            TrackSource::EngineDj { library_path } => {
                let library_path = library_path.clone();
                Some(self.call("engine_dj_list_tracks", |services| async move {
                    handlers::engine_dj::engine_dj_list_tracks(&services, library_path).await
                }))
            }
            TrackSource::Rekordbox => None,
        };
        let rekordbox = match &source {
            TrackSource::Rekordbox => {
                Some(self.call("rekordbox_list_tracks", |services| async move {
                    handlers::rekordbox::rekordbox_list_tracks(&services).await
                }))
            }
            TrackSource::EngineDj { .. } => None,
        };
        let engine_root = engine_root(&source);
        async move {
            match (engine, rekordbox) {
                (Some(rows), None) => Ok(rows
                    .await?
                    .into_iter()
                    .map(|row| engine_source_track(&engine_root, row))
                    .collect()),
                (None, Some(rows)) => Ok(rows.await?.into_iter().map(SourceTrack::from).collect()),
                _ => unreachable!("one source produces exactly one call"),
            }
        }
    }

    pub fn source_playlist_tracks(
        &self,
        source: TrackSource,
        playlist_id: &str,
    ) -> impl Future<Output = Result<Vec<SourceTrack>, LibraryError>> + use<> {
        let engine_id = match &source {
            TrackSource::EngineDj { .. } => playlist_id.parse::<i64>().ok(),
            TrackSource::Rekordbox => None,
        };
        let invalid_engine_id =
            matches!(&source, TrackSource::EngineDj { .. }) && engine_id.is_none();
        let engine = match (&source, engine_id) {
            (TrackSource::EngineDj { library_path }, Some(playlist_id)) => {
                let library_path = library_path.clone();
                Some(self.call(
                    "engine_dj_get_playlist_tracks",
                    move |services| async move {
                        handlers::engine_dj::engine_dj_get_playlist_tracks(
                            &services,
                            library_path,
                            playlist_id,
                        )
                        .await
                    },
                ))
            }
            _ => None,
        };
        let rekordbox = match &source {
            TrackSource::Rekordbox => {
                let playlist_id = playlist_id.to_owned();
                Some(
                    self.call("rekordbox_get_playlist_tracks", |services| async move {
                        handlers::rekordbox::rekordbox_get_playlist_tracks(&services, playlist_id)
                            .await
                    }),
                )
            }
            TrackSource::EngineDj { .. } => None,
        };
        let engine_root = engine_root(&source);
        async move {
            if invalid_engine_id {
                return Err(LibraryError::at(
                    "engine_dj_get_playlist_tracks",
                    Cause::Shape("playlist id was not an Engine DJ integer".into()),
                ));
            }
            match (engine, rekordbox) {
                (Some(rows), None) => Ok(rows
                    .await?
                    .into_iter()
                    .map(|row| engine_source_track(&engine_root, row))
                    .collect()),
                (None, Some(rows)) => Ok(rows.await?.into_iter().map(SourceTrack::from).collect()),
                _ => unreachable!("one source produces exactly one call"),
            }
        }
    }

    pub fn search_source_tracks(
        &self,
        source: TrackSource,
        query: &str,
    ) -> impl Future<Output = Result<Vec<SourceTrack>, LibraryError>> + use<> {
        let engine = match &source {
            TrackSource::EngineDj { library_path } => {
                let (library_path, query) = (library_path.clone(), query.to_owned());
                Some(self.call("engine_dj_search_tracks", |services| async move {
                    handlers::engine_dj::engine_dj_search_tracks(&services, library_path, query)
                        .await
                }))
            }
            TrackSource::Rekordbox => None,
        };
        let rekordbox = match &source {
            TrackSource::Rekordbox => {
                let query = query.to_owned();
                Some(self.call("rekordbox_search_tracks", |services| async move {
                    handlers::rekordbox::rekordbox_search_tracks(&services, query).await
                }))
            }
            TrackSource::EngineDj { .. } => None,
        };
        let engine_root = engine_root(&source);
        async move {
            match (engine, rekordbox) {
                (Some(rows), None) => Ok(rows
                    .await?
                    .into_iter()
                    .map(|row| engine_source_track(&engine_root, row))
                    .collect()),
                (None, Some(rows)) => Ok(rows.await?.into_iter().map(SourceTrack::from).collect()),
                _ => unreachable!("one source produces exactly one call"),
            }
        }
    }

    /// A source row's cover as encoded image bytes: its library's own image,
    /// else the one embedded in the file. `Ok(None)` when it has neither.
    pub fn source_artwork(
        &self,
        track: &SourceTrack,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, LibraryError>> + use<> {
        let art = track.art.clone();
        let audio = track.file_path.clone();
        self.call("source_track_artwork", move |_| async move {
            handlers::tracks::source_track_artwork(art, audio).await
        })
    }
}
