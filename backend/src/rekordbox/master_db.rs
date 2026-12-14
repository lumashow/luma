//! Rekordbox 6 and 7 keep the library in `master.db`, a SQLCipher 4 database
//! whose key is the same on every install. `options.json`, which Rekordbox's
//! agent writes, says where that database and its `share` directory are.
//!
//! Every read opens the database again and closes it: Rekordbox may be running
//! and writing, and nothing here is called often enough to keep a handle for.
//! The connection is read-only, so a read cannot change the user's library.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use sqlx::sqlite::{SqliteConnectOptions, SqliteRow};
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, Row, SqliteConnection};

use super::types::{RekordboxLibraryInfo, RekordboxPlaylist, RekordboxTrack};

/// The SQLCipher key of every Rekordbox 6 and 7 `master.db`.
const KEY: &str = "402fd482c38817c35ffa8ffb8c7d93143b749e7d315df7a81732a1ff43608497";

const TRACKS: &str = "\
    SELECT content.ID, content.UUID, content.FolderPath, content.Title, \
           artist.Name, album.Name, content.BPM, content.Length, \
           content.FileSize, content.SampleRate, content.ImagePath \
    FROM djmdContent AS content \
    LEFT JOIN djmdArtist AS artist ON artist.ID = content.ArtistID \
    LEFT JOIN djmdAlbum AS album ON album.ID = content.AlbumID";

const SEARCH_LIMIT: usize = 200;

/// Where Rekordbox keeps its library, from its agent's `options.json`.
struct Location {
    database: PathBuf,
    /// The directory `ImagePath` is rooted at.
    share: Option<PathBuf>,
}

impl Location {
    fn installed() -> Result<Self, String> {
        let options = dirs::data_dir()
            .ok_or("no application data directory")?
            .join("Pioneer/rekordboxAgent/storage/options.json");
        let text = std::fs::read_to_string(&options)
            .map_err(|error| format!("{}: {error}", options.display()))?;
        Self::from_options(&text)
    }

    fn from_options(text: &str) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Options {
            /// Pairs of a name and its value.
            options: Vec<Vec<String>>,
        }
        let options: Options = serde_json::from_str(text)
            .map_err(|error| format!("Rekordbox's options are not readable: {error}"))?;
        let value = |name: &str| {
            options
                .options
                .iter()
                .find(|option| option.first().is_some_and(|key| key == name))
                .and_then(|option| option.get(1))
                .map(PathBuf::from)
        };
        Ok(Self {
            database: value("db-path").ok_or("Rekordbox's options name no database")?,
            share: value("analysis-data-root-path"),
        })
    }
}

struct MasterDb {
    connection: SqliteConnection,
    share: Option<PathBuf>,
}

impl MasterDb {
    async fn installed() -> Result<Self, String> {
        let open = async { Self::open(Location::installed()?).await };
        open.await
            .map_err(|error| format!("Failed to open Rekordbox DB: {error}"))
    }

    async fn open(location: Location) -> Result<Self, String> {
        let connection = SqliteConnectOptions::new()
            .filename(&location.database)
            .read_only(true)
            .pragma("key", format!("'{KEY}'"))
            .connect()
            .await
            .map_err(|error| error.to_string())?;
        Ok(Self {
            connection,
            share: location.share,
        })
    }

    async fn close(self) {
        // Nothing was written, so there is nothing a failed close can lose.
        let _ = self.connection.close().await;
    }

    async fn finish<T>(self, read: Result<T, sqlx::Error>) -> Result<T, String> {
        self.close().await;
        read.map_err(|error| error.to_string())
    }

    async fn track_count(&mut self) -> Result<usize, sqlx::Error> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM djmdContent")
            .fetch_one(&mut self.connection)
            .await?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    async fn tracks(&mut self) -> Result<Vec<RekordboxTrack>, sqlx::Error> {
        let rows = sqlx::query(TRACKS).fetch_all(&mut self.connection).await?;
        rows.iter().map(|row| self.track(row)).collect()
    }

    async fn playlist_tracks(
        &mut self,
        playlist: &str,
    ) -> Result<Vec<RekordboxTrack>, sqlx::Error> {
        // Only constants are spliced; the playlist is bound.
        let rows = sqlx::query(AssertSqlSafe(format!(
            "{TRACKS} \
             JOIN djmdSongPlaylist AS entry ON entry.ContentID = content.ID \
             WHERE entry.PlaylistID = ? \
             ORDER BY entry.TrackNo"
        )))
        .bind(playlist)
        .fetch_all(&mut self.connection)
        .await?;
        rows.iter().map(|row| self.track(row)).collect()
    }

    async fn playlists(&mut self) -> Result<Vec<RekordboxPlaylist>, sqlx::Error> {
        let rows = sqlx::query(
            "SELECT playlist.ID, playlist.Name, playlist.ParentID, \
                    (SELECT COUNT(*) FROM djmdSongPlaylist AS entry \
                     JOIN djmdContent AS content ON content.ID = entry.ContentID \
                     WHERE entry.PlaylistID = playlist.ID) \
             FROM djmdPlaylist AS playlist",
        )
        .fetch_all(&mut self.connection)
        .await?;
        rows.iter()
            .map(|row| {
                let parent: String = row.try_get(2)?;
                let tracks: i64 = row.try_get(3)?;
                Ok(RekordboxPlaylist {
                    id: row.try_get(0)?,
                    name: row.try_get(1)?,
                    parent_id: (parent != "root").then_some(parent),
                    track_count: usize::try_from(tracks).unwrap_or(0),
                })
            })
            .collect()
    }

    fn track(&self, row: &SqliteRow) -> Result<RekordboxTrack, sqlx::Error> {
        let file_path: Option<String> = row.try_get(2)?;
        let filename = file_path
            .as_deref()
            .and_then(|path| Path::new(path).file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let bpm_hundredths: Option<i64> = row.try_get(6)?;
        let seconds: Option<i64> = row.try_get(7)?;
        let file_size: Option<i64> = row.try_get(8)?;
        let sample_rate: Option<i64> = row.try_get(9)?;
        let image_path: Option<String> = row.try_get(10)?;
        Ok(RekordboxTrack {
            id: row.try_get(0)?,
            uuid: row.try_get(1)?,
            file_path,
            filename,
            title: row.try_get(3)?,
            artist: row.try_get(4)?,
            album: row.try_get(5)?,
            bpm: bpm_hundredths.map(|bpm| bpm as f64 / 100.0),
            duration_seconds: seconds.map(|seconds| seconds as f64),
            file_size: file_size.and_then(|size| i32::try_from(size).ok()),
            sample_rate: sample_rate.and_then(|rate| i32::try_from(rate).ok()),
            artwork_path: artwork_path(self.share.as_deref(), image_path.as_deref()),
        })
    }
}

/// `image_path` is rooted at Rekordbox's `share` directory
/// (`/PIONEER/Artwork/00001/a1.jpg`), not the file system.
fn artwork_path(share: Option<&Path>, image_path: Option<&str>) -> Option<String> {
    let image_path = image_path.filter(|path| !path.is_empty())?;
    let path = share?.join(image_path.trim_start_matches('/'));
    Some(path.to_string_lossy().into_owned())
}

fn matches(track: &RekordboxTrack, query: &str) -> bool {
    [&track.title, &track.artist, &track.file_path]
        .into_iter()
        .flatten()
        .any(|text| text.to_lowercase().contains(query))
}

pub async fn library_info() -> Result<RekordboxLibraryInfo, String> {
    let mut db = MasterDb::installed().await?;
    let track_count = db.track_count().await;
    let track_count = db.finish(track_count).await?;
    Ok(RekordboxLibraryInfo { track_count })
}

pub async fn list_tracks() -> Result<Vec<RekordboxTrack>, String> {
    let mut db = MasterDb::installed().await?;
    let tracks = db.tracks().await;
    db.finish(tracks).await
}

pub async fn list_playlists() -> Result<Vec<RekordboxPlaylist>, String> {
    let mut db = MasterDb::installed().await?;
    let playlists = db.playlists().await;
    db.finish(playlists).await
}

pub async fn playlist_tracks(playlist_id: &str) -> Result<Vec<RekordboxTrack>, String> {
    let mut db = MasterDb::installed().await?;
    let tracks = db.playlist_tracks(playlist_id).await;
    db.finish(tracks).await
}

pub async fn search_tracks(query: &str) -> Result<Vec<RekordboxTrack>, String> {
    let query = query.to_lowercase();
    let mut tracks = list_tracks().await?;
    tracks.retain(|track| matches(track, &query));
    tracks.truncate(SEARCH_LIMIT);
    Ok(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn library(directory: &Path) -> Location {
        let database = directory.join("master.db");
        let mut connection = SqliteConnectOptions::new()
            .filename(&database)
            .create_if_missing(true)
            .pragma("key", format!("'{KEY}'"))
            .connect()
            .await
            .unwrap();
        for statement in [
            "CREATE TABLE djmdArtist (ID VARCHAR(255) PRIMARY KEY, Name VARCHAR(255))",
            "CREATE TABLE djmdAlbum (ID VARCHAR(255) PRIMARY KEY, Name VARCHAR(255))",
            "CREATE TABLE djmdContent (ID VARCHAR(255) PRIMARY KEY, UUID VARCHAR(255), \
             FolderPath VARCHAR(255), Title VARCHAR(255), ArtistID VARCHAR(255), \
             AlbumID VARCHAR(255), BPM INTEGER, Length INTEGER, FileSize INTEGER, \
             SampleRate INTEGER, ImagePath VARCHAR(255))",
            "CREATE TABLE djmdPlaylist (ID VARCHAR(255) PRIMARY KEY, Name VARCHAR(255), \
             ParentID VARCHAR(255))",
            "CREATE TABLE djmdSongPlaylist (ID VARCHAR(255) PRIMARY KEY, \
             PlaylistID VARCHAR(255), ContentID VARCHAR(255), TrackNo INTEGER)",
            "INSERT INTO djmdArtist VALUES ('a1', 'Überzone')",
            "INSERT INTO djmdAlbum VALUES ('b1', 'Faith in the Future')",
            "INSERT INTO djmdContent VALUES ('1', 'uuid-1', '/Music/Octopus.mp3', 'Octopus', \
             'a1', 'b1', 12850, 301, 9000000, 44100, '/PIONEER/Artwork/00001/a1.jpg')",
            "INSERT INTO djmdContent VALUES ('2', 'uuid-2', NULL, NULL, NULL, NULL, NULL, \
             NULL, NULL, NULL, '')",
            "INSERT INTO djmdContent VALUES ('3', 'uuid-3', '/Music/Botz.flac', 'Botz', 'a1', \
             NULL, 13000, 240, 30000000, 48000, NULL)",
            "INSERT INTO djmdPlaylist VALUES ('p1', 'Folder', 'root')",
            "INSERT INTO djmdPlaylist VALUES ('p2', 'Set', 'p1')",
            "INSERT INTO djmdSongPlaylist VALUES ('e1', 'p2', '3', 1)",
            "INSERT INTO djmdSongPlaylist VALUES ('e2', 'p2', '1', 2)",
            "INSERT INTO djmdSongPlaylist VALUES ('e3', 'p2', 'gone', 3)",
        ] {
            sqlx::query(statement)
                .execute(&mut connection)
                .await
                .unwrap();
        }
        connection.close().await.unwrap();
        Location {
            database,
            share: Some(PathBuf::from("/share")),
        }
    }

    #[tokio::test]
    async fn reads_an_encrypted_library() {
        let directory = tempfile::tempdir().unwrap();
        let location = library(directory.path()).await;
        let header = std::fs::read(&location.database).unwrap();
        assert!(
            !header.starts_with(b"SQLite format 3"),
            "the library must be encrypted for this to test the key"
        );

        let mut db = MasterDb::open(location).await.unwrap();
        assert_eq!(db.track_count().await.unwrap(), 3);

        let tracks = db.tracks().await.unwrap();
        let octopus = tracks.iter().find(|track| track.id == "1").unwrap();
        assert_eq!(octopus.uuid, "uuid-1");
        assert_eq!(octopus.filename.as_deref(), Some("Octopus.mp3"));
        assert_eq!(octopus.artist.as_deref(), Some("Überzone"));
        assert_eq!(octopus.album.as_deref(), Some("Faith in the Future"));
        assert_eq!(octopus.bpm, Some(128.5));
        assert_eq!(octopus.duration_seconds, Some(301.0));
        assert_eq!(octopus.sample_rate, Some(44100));
        assert_eq!(
            octopus.artwork_path.as_deref(),
            Some("/share/PIONEER/Artwork/00001/a1.jpg")
        );

        let bare = tracks.iter().find(|track| track.id == "2").unwrap();
        assert_eq!(bare.title, None);
        assert_eq!(bare.artist, None);
        assert_eq!(bare.bpm, None);
        assert_eq!(bare.artwork_path, None);

        let found: Vec<_> = tracks
            .iter()
            .filter(|track| matches(track, "überzone"))
            .map(|track| track.id.as_str())
            .collect();
        assert_eq!(found, ["1", "3"]);
        assert!(matches(octopus, "music/octo"));

        let playlists = db.playlists().await.unwrap();
        let folder = playlists
            .iter()
            .find(|playlist| playlist.id == "p1")
            .unwrap();
        assert_eq!((folder.parent_id.as_deref(), folder.track_count), (None, 0));
        let set = playlists
            .iter()
            .find(|playlist| playlist.id == "p2")
            .unwrap();
        assert_eq!((set.parent_id.as_deref(), set.track_count), (Some("p1"), 2));

        let in_order: Vec<_> = db
            .playlist_tracks("p2")
            .await
            .unwrap()
            .into_iter()
            .map(|track| track.id)
            .collect();
        assert_eq!(in_order, ["3", "1"]);
        db.close().await;
    }

    #[tokio::test]
    async fn refuses_a_library_with_another_key() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("master.db");
        let mut connection = SqliteConnectOptions::new()
            .filename(&database)
            .create_if_missing(true)
            .pragma("key", "'another key'")
            .connect()
            .await
            .unwrap();
        sqlx::query("CREATE TABLE djmdContent (ID VARCHAR(255) PRIMARY KEY)")
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();

        let opened = MasterDb::open(Location {
            database,
            share: None,
        })
        .await;
        let refused = match opened {
            Ok(mut db) => db.track_count().await.is_err(),
            Err(_) => true,
        };
        assert!(refused);
    }

    #[test]
    fn finds_the_library_in_the_options() {
        let location = Location::from_options(
            r#"{"options": [["db-path", "/rb/master.db"], ["port", "1"],
                ["analysis-data-root-path", "/rb/share"], []]}"#,
        )
        .unwrap();
        assert_eq!(location.database, Path::new("/rb/master.db"));
        assert_eq!(location.share.as_deref(), Some(Path::new("/rb/share")));

        assert!(Location::from_options(r#"{"options": [["port", "1"]]}"#).is_err());
    }
}
