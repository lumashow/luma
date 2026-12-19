//! Bytes go through Supabase Storage rather than the row protocol, so this is a
//! second, slower loop: while a session exists, upload what has a local file
//! and no `storage_path`, download what has a `storage_path` and no local file.
//!
//! It writes `storage_path` through the app pool, so those writes are logged
//! and uploaded like any other edit — which is what tells the other device
//! where the bytes are.

use std::sync::Arc;
use std::time::Duration;

use sqlx::SqlitePool;
use tokio::sync::watch;

use crate::events::{Event, Events};
use crate::storage::StorageRoot;
use crate::sync::supabase::Storage;

use super::files::{self, FileSyncStats};
use super::legacy_audio;
use super::progress::Progress;
use super::venue_files::VenueFiles;
use crate::fixtures::imported;

/// Media is bulk, not interactive.
const INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct Media {
    pool: SqlitePool,
    state_pool: SqlitePool,
    remote: Arc<Storage>,
    progress: Arc<Progress>,
    storage: StorageRoot,
    venue_files: Arc<VenueFiles>,
    events: Events,
}

impl Media {
    #[must_use]
    pub fn new(
        pool: SqlitePool,
        state_pool: SqlitePool,
        storage: StorageRoot,
        events: Events,
    ) -> Self {
        Self {
            venue_files: Arc::new(VenueFiles::new(pool.clone(), state_pool.clone(), &storage)),
            pool,
            state_pool,
            remote: Arc::new(Storage::from_config()),
            progress: Arc::default(),
            storage,
            events,
        }
    }

    /// What the current transfer is doing, for the signed-in account only.
    #[must_use]
    pub fn progress(&self, uid: &str) -> Option<crate::models::sync::SyncProgress> {
        self.progress.snapshot(uid)
    }

    /// One pass per [`INTERVAL`], skipped while
    /// signed out — there is no bucket to talk to without a token.
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                () = tokio::time::sleep(INTERVAL) => {}
            }
            if *shutdown.borrow() {
                break;
            }
            match self.pass().await {
                Ok(stats) if !stats.errors.is_empty() => {
                    for error in &stats.errors {
                        log::warn!("[media] {error}");
                    }
                }
                Ok(_) => {}
                Err(error) => log::debug!("[media] {error}"),
            }
        }
    }

    /// Public so a test can drive it without the timer.
    ///
    /// A per-file failure is
    /// collected into [`FileSyncStats::errors`] — one unreadable stem
    /// must not stop the rest.
    pub async fn pass(&self) -> Result<FileSyncStats, super::error::SyncError> {
        let auth = crate::database::local::auth::get_current_auth(&self.state_pool)
            .await?
            .ok_or(super::error::SyncError::AuthRequired)?;
        let (token, uid) = (auth.access_token, auth.principal.user_id);
        let _activity = self.progress.start(&uid);
        let mut stats = FileSyncStats::default();
        let remote = self.remote.as_ref();
        legacy_audio::convert(&self.pool, &self.storage, &uid, &mut stats.errors).await?;
        // First, because the people in a venue build it together, and a first
        // import of songs can take hours.
        self.venue_files
            .upload_pending(&uid, &token, &mut stats, &self.progress)
            .await?;
        // Imported fixtures are drawn and driven by code that cannot wait.
        self.venue_files
            .download_missing(imported::MEDIA_TYPE, &uid, &token, &mut stats)
            .await?;
        // Patch rows that came earlier were read without them, so they are as
        // good as changed.
        if stats.venue_files_downloaded > 0 {
            self.events.emit(Event::ReplicaChanged {
                tables: vec!["fixtures".into()],
            });
        }
        files::upload_pending_audio(&self.pool, remote, &uid, &token, &mut stats, &self.progress)
            .await?;
        files::upload_pending_stems(&self.pool, remote, &uid, &token, &mut stats, &self.progress)
            .await?;
        files::upload_pending_album_art(
            &self.pool,
            remote,
            &uid,
            &token,
            &mut stats,
            &self.progress,
        )
        .await?;
        files::upload_pending_agent_figures(
            &self.pool,
            remote,
            &uid,
            &token,
            &mut stats,
            &self.storage,
            &self.progress,
        )
        .await?;
        files::download_pending_stems(
            &self.pool,
            remote,
            &self.storage,
            &token,
            &mut stats,
            &self.progress,
        )
        .await?;
        files::download_pending_album_art(
            &self.pool,
            remote,
            &self.storage,
            &token,
            &mut stats,
            &self.progress,
        )
        .await?;
        if let Err(error) = self.venue_files.sweep().await {
            stats.errors.push(format!("sweep venue files: {error}"));
        }
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::super::fake_storage::FakeStorage;
    use super::super::venue_files::FileHash;
    use super::*;
    use crate::database::local::auth::arm_write_admission;
    use crate::database::local::database::open_app_db_at;
    use crate::database::local::venue_graph::RIG_TABLES;
    use crate::dispatch::dispatch;
    use crate::events::EventSink;
    use crate::test_support::{signed_in, TEST_OWNER};

    /// The tables said to have changed.
    #[derive(Clone, Default)]
    struct Changed(Arc<Mutex<Vec<String>>>);

    impl EventSink for Changed {
        fn emit(&self, event: Event) {
            if let Event::ReplicaChanged { tables } = event {
                self.0.lock().unwrap().extend(tables);
            }
        }
    }

    #[tokio::test]
    async fn a_missing_fixture_is_not_waited_for_and_is_announced_when_it_comes() {
        let directory = tempfile::tempdir().unwrap();
        let resources = crate::resources::source_resources_root().expect("the shipped bundle");
        let mut services = signed_in(directory.path(), resources).await;
        // A pass reads the upload queue, which only a library that syncs has.
        services.db.0.close().await;
        let (db, _connections) = open_app_db_at(directory.path()).await.unwrap();
        arm_write_admission(&db.0, Some(TEST_OWNER)).await.unwrap();
        services.db = db;
        let storage = FakeStorage::start(None).await;
        let files = || {
            VenueFiles::new(
                services.db.0.clone(),
                services.state_db.0.clone(),
                &services.storage,
            )
            .with_remote(storage.url.clone())
        };
        let changed = Changed::default();
        let media = Media {
            venue_files: Arc::new(files()),
            ..Media::new(
                services.db.0.clone(),
                services.state_db.0.clone(),
                services.storage.clone(),
                Events::new(changed.clone()),
            )
        };
        services.venue_files = Arc::clone(&media.venue_files);

        let args = json!({ "name": "Room", "description": null });
        let venue = dispatch(&services, "create_venue", &args).await.unwrap();
        let venue = venue["id"].as_str().unwrap();
        let file = imported::test_file("Remote", &[("Only", 1)]);
        let hash = FileHash::of(&file);
        let object = format!("venue-files/{venue}/{hash}");
        storage.put(&object, &file);
        sqlx::query(
            "INSERT INTO venue_files
                 (id, uid, venue_id, sha256, byte_size, name, media_type, storage_path)
             VALUES (?, ?, ?, ?, ?, 'remote.gdtf', ?, ?)",
        )
        .bind(format!("{venue}:{hash}"))
        .bind(TEST_OWNER)
        .bind(venue)
        .bind(hash.as_str())
        .bind(i64::try_from(file.len()).unwrap())
        .bind(imported::MEDIA_TYPE)
        .bind(object)
        .execute(&services.db.0)
        .await
        .unwrap();

        let ask = json!({ "path": imported::fixture_path(venue, &hash, "Only") });
        let definition = || dispatch(&services, "get_fixture_definition", &ask);
        assert!(definition().await.is_err());
        assert_eq!(storage.count("GET"), 0, "a page waited for the network");

        for _ in 0..2 {
            let stats = media.pass().await.unwrap();
            assert_eq!(stats.errors, Vec::<String>::new());
            let changed = changed.0.lock().unwrap();
            assert_eq!(changed.len(), 1, "once for one download: {changed:?}");
            assert!(RIG_TABLES.contains(&changed[0].as_str()));
        }
        assert_eq!(definition().await.unwrap()["model"], "Remote");
    }
}
