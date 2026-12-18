use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::{Analysis, ImportHandles, ImportRequest, Importer, LibraryHost, Shown, Turn};
use crate::agent::Page;
use crate::agent_execution::track_host::TrackScope;
use crate::dispatch::{dispatch, AppServices};
use crate::events::{Event, EventSink, Events, Show};
use crate::preprocessing::WorkerEnvironment;
use crate::sync::triggers::TurnAttribution;
use crate::test_support::TEST_OWNER;

/// What a host would have been asked to show.
#[derive(Clone, Default)]
struct Shows(Arc<Mutex<Vec<Show>>>);

impl EventSink for Shows {
    fn emit(&self, event: Event) {
        if let Event::AgentShows(show) = event {
            self.0.lock().unwrap().push(show);
        }
    }
}

impl Shows {
    fn taken(&self) -> Vec<Show> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

struct Library {
    directory: tempfile::TempDir,
    services: AppServices,
    venue: String,
    shows: Shows,
    shown: Shown,
}

impl Library {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        let services = crate::test_support::signed_in(directory.path(), repo).await;
        let venue = dispatch(
            &services,
            "create_venue",
            &json!({ "name": "Room", "description": null }),
        )
        .await
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        Self {
            directory,
            services,
            venue,
            shows: Shows::default(),
            shown: Shown::default(),
        }
    }

    /// The host turn `turn` of the person's conversation gets.
    fn host(&self) -> LibraryHost {
        self.host_in(Some(Turn {
            shown: self.shown.clone(),
            thread: "thread".into(),
            message: "turn".into(),
            tabs: vec![Page::Songs],
        }))
    }

    /// The host a cell in `turn` gets: `None` for a subagent's. Its workers
    /// have no Python to run, so an import's analysis ends at once instead of
    /// starting the real one.
    fn host_in(&self, turn: Option<Turn>) -> LibraryHost {
        LibraryHost::new(
            tokio::runtime::Handle::current(),
            self.services.db.0.clone(),
            self.services.storage.clone(),
            ImportHandles {
                workers: WorkerEnvironment::new(self.directory.path().join("no-python"), None),
                events: Events::new(self.shows.clone()),
                tasks: self.services.analysis_tasks.clone(),
                usage: self.services.usage.clone(),
            },
            TEST_OWNER.to_owned(),
            self.venue.clone(),
            turn,
            TurnAttribution::turn(Some("test-model"), "thread", Some("turn")),
        )
    }

    async fn track(&self, id: &str, title: &str) {
        sqlx::query(
            "INSERT INTO tracks (id, uid, track_hash, title, duration_seconds, file_path)
             VALUES (?, ?, ?, ?, 180.0, ?)",
        )
        .bind(id)
        .bind(TEST_OWNER)
        .bind(format!("hash-{id}"))
        .bind(title)
        .bind(format!("{id}.wav"))
        .execute(&self.services.db.0)
        .await
        .unwrap();
    }

    /// Let go of the analysis an import queued before the library's
    /// directory goes.
    async fn settle(&self) {
        drop(
            self.services
                .analysis_tasks
                .suspend_for_identity_switch()
                .await
                .unwrap(),
        );
    }
}

fn to_track(id: &str) -> Value {
    json!({ "kind": "track", "id": id })
}

/// The score a `library.show` of a track showed.
fn score_of(answer: &Value) -> String {
    answer["page"]["scoreId"].as_str().unwrap().to_owned()
}

fn listed<'a>(answer: &'a Value, id: &str) -> &'a Value {
    answer["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|track| track["id"] == id)
        .unwrap_or_else(|| panic!("{id} is not listed in {answer}"))
}

fn score_page(track: &str, score: &str) -> Page {
    Page::Score {
        track_id: track.to_owned(),
        score_id: score.to_owned(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_from_a_path_is_imported_then_opened_on_this_venue() {
    let library = Library::new().await;
    let host = library.host();
    let audio = library.directory.path().join("My Track.wav");
    crate::test_support::write_wav(&audio, 1);

    let imported = host
        .call("library.import", json!({ "path": audio.to_string_lossy() }))
        .await
        .unwrap();
    let id = imported["track"]["id"].as_str().unwrap().to_owned();
    assert_eq!(imported["track"]["title"], "My Track");

    let tracks = host.call("library.tracks", json!({})).await.unwrap();
    assert!(
        listed(&tracks, &id)["score"].is_null(),
        "a track new to the venue has no score yet: {tracks}"
    );
    assert!(library.shows.taken().is_empty());

    let opened = host
        .call("library.show", json!({ "to": to_track(&id) }))
        .await
        .unwrap();
    let score = score_of(&opened);
    assert_eq!(opened["created"], true);
    assert_eq!(
        library.shows.taken(),
        [Show {
            venue_id: library.venue.clone(),
            page: score_page(&id, &score),
        }]
    );

    // The score is the track's on this venue from then on: listed, and opened
    // again rather than made again.
    let tracks = host.call("library.tracks", json!({})).await.unwrap();
    assert_eq!(listed(&tracks, &id)["score"]["id"], score.as_str());
    let again = host
        .call("library.show", json!({ "to": to_track(&id) }))
        .await
        .unwrap();
    assert_eq!(score_of(&again), score);
    assert_eq!(again["created"], false);
    assert_eq!(library.shows.taken().len(), 1);
    library.settle().await;
}

/// On one thread the analysis has had no turn to run when the import answers.
#[tokio::test]
async fn an_imported_track_is_queued_by_the_time_the_import_answers() {
    let library = Library::new().await;
    let host = library.host();
    let audio = library.directory.path().join("track.wav");
    crate::test_support::write_wav(&audio, 1);

    let imported = Importer {
        pool: &host.pool,
        storage: &host.storage,
        workers: &host.import.workers,
        events: &host.import.events,
        tasks: &host.import.tasks,
        usage: &host.import.usage,
    }
    .import(
        TEST_OWNER.to_owned(),
        "file",
        vec![Ok(ImportRequest::File(
            audio.to_string_lossy().into_owned(),
        ))],
    )
    .await
    .unwrap();

    let queued = host.import.tasks.activity().snapshot().tracks;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].track_id, imported.tracks[0].id);
    library.settle().await;
}

#[tokio::test]
async fn a_path_that_is_not_a_track_is_refused_with_the_reason() {
    let library = Library::new().await;
    let host = library.host();
    let missing = library.directory.path().join("gone.wav");

    let error = host
        .call(
            "library.import",
            json!({ "path": missing.to_string_lossy() }),
        )
        .await
        .unwrap_err();

    assert_eq!(error.code, "refused");
    assert!(
        error.message.contains("gone.wav") && error.message.contains("no longer there"),
        "{}",
        error.message
    );
    let tracks = host.call("library.tracks", json!({})).await.unwrap();
    assert_eq!(tracks["tracks"], json!([]));
}

#[tokio::test]
async fn a_track_shown_is_the_score_its_turn_edits() {
    let library = Library::new().await;
    library.track("one", "One").await;
    library.track("two", "Two").await;
    let host = library.host();
    assert_eq!(library.shown.get("thread", "turn"), None);

    let one = score_of(
        &host
            .call("library.show", json!({ "to": to_track("one") }))
            .await
            .unwrap(),
    );
    let two = score_of(
        &host
            .call("library.show", json!({ "to": to_track("two") }))
            .await
            .unwrap(),
    );
    host.call("library.show", json!({ "to": { "kind": "rig" } }))
        .await
        .unwrap();
    assert_ne!(one, two);
    assert_eq!(
        library.shown.get("thread", "turn"),
        Some(TrackScope {
            score_id: two,
            track_id: "two".into(),
            venue_id: library.venue.clone(),
        }),
        "the last track shown is the one edited; another page leaves it"
    );
    assert_eq!(
        library.shown.get("thread", "next turn"),
        None,
        "the next message is sent from where the person is"
    );
}

#[tokio::test]
async fn a_score_someone_else_wrote_is_left_alone() {
    let library = Library::new().await;
    library.track("one", "One").await;
    sqlx::query(
        "INSERT INTO scores (id, uid, track_id, venue_id, name)
         VALUES ('theirs', '99999999-2222-3333-4444-555555555555', 'one', ?, 'Theirs')",
    )
    .bind(&library.venue)
    .execute(&library.services.db.0)
    .await
    .unwrap();
    let host = library.host();

    let opened = host
        .call("library.show", json!({ "to": to_track("one") }))
        .await
        .unwrap();

    assert_eq!(opened["created"], true);
    assert_ne!(score_of(&opened), "theirs");
}

#[tokio::test]
async fn every_page_can_be_shown() {
    let library = Library::new().await;
    for (kind, page) in [
        ("tracks", Page::Songs),
        ("rig", Page::Rig),
        ("live", Page::Live),
    ] {
        library
            .host()
            .call("library.show", json!({ "to": { "kind": kind } }))
            .await
            .unwrap();
        assert_eq!(
            library.shows.taken(),
            [Show {
                venue_id: library.venue.clone(),
                page,
            }]
        );
    }
}

#[tokio::test]
async fn a_subagent_reads_the_library_and_moves_nobody() {
    let library = Library::new().await;
    library.track("one", "One").await;
    let host = library.host_in(None);

    let tracks = host.call("library.tracks", json!({})).await.unwrap();
    assert_eq!(listed(&tracks, "one")["title"], "One");

    for to in [to_track("one"), json!({ "kind": "live" })] {
        let error = host
            .call("library.show", json!({ "to": to }))
            .await
            .unwrap_err();
        assert_eq!(error.code, "refused", "{to}");
    }
    assert!(library.shows.taken().is_empty());
    let scores: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM scores")
        .fetch_one(&library.services.db.0)
        .await
        .unwrap();
    assert_eq!(scores, 0, "a refused show made a score");
}

#[tokio::test]
async fn an_unknown_track_is_not_found() {
    let library = Library::new().await;
    let error = library
        .host()
        .call("library.show", json!({ "to": to_track("nope") }))
        .await
        .unwrap_err();
    assert_eq!(error.code, "not_found");
    assert!(library.shows.taken().is_empty());
}

/// What a finished analysis leaves, as far as whether it is there.
async fn analysed(library: &Library, id: &str) {
    let pool = &library.services.db.0;
    for sql in [
        "INSERT INTO track_beats (id, track_id, uid, beats_json, downbeats_json, bpm, beats_per_bar)
         VALUES ('grid-' || ?1, ?1, ?2, '[0.5,1.0]', '[0.5]', 120.0, 4)",
        "INSERT INTO track_mert (track_id, file_path) VALUES (?1, 'm.npy')",
        "INSERT INTO track_drum_onsets (track_id, uid, onsets_json) VALUES (?1, ?2, '{}')",
        "INSERT INTO track_bar_classifications (track_id, uid, classifications_json, tag_order_json)
         VALUES (?1, ?2, '[]', '[]')",
    ] {
        sqlx::query(sql).bind(id).bind(TEST_OWNER).execute(pool).await.unwrap();
    }
    for stem in ["drums", "bass", "vocals", "other"] {
        sqlx::query(
            "INSERT INTO track_stems (track_id, uid, stem_name, file_path)
             VALUES (?1, ?2, ?3, ?3)",
        )
        .bind(id)
        .bind(TEST_OWNER)
        .bind(stem)
        .execute(pool)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn only_a_track_never_analysed_before_waits_for_its_analysis() {
    let library = Library::new().await;
    library.track("new", "New").await;
    library.track("again", "Again").await;
    analysed(&library, "again").await;
    let activity = library.services.analysis_tasks.activity().clone();
    let _batch = activity.batch(&["new".to_string(), "again".to_string()]);
    let host = library.host();

    let tracks = host.call("library.tracks", json!({})).await.unwrap();
    assert_eq!(listed(&tracks, "new")["analysis"]["state"], "analysing");
    assert_eq!(listed(&tracks, "again")["analysis"]["state"], "ready");
    let again = host
        .call("library.track", json!({ "id": "again", "wait_s": 5 }))
        .await
        .unwrap();
    assert_eq!(again["waited_s"], 0.0);
}

#[test]
fn a_track_is_ready_once_nothing_it_needs_is_to_come() {
    let failed = ["stems".to_string()];
    assert!(matches!(
        Analysis::of(Some(&["stems"]), true, &[]),
        Analysis::Analysing { .. }
    ));
    assert_eq!(Analysis::of(None, true, &[]), Analysis::Ready);
    assert_eq!(
        Analysis::of(None, true, &failed),
        Analysis::Incomplete {
            failed: failed.to_vec()
        }
    );
    // Its analysis failed a while ago or never ran, and none is queued.
    assert_eq!(Analysis::of(None, false, &[]), Analysis::Missing);
    assert!(Analysis::of(None, false, &[]).settled());
}

#[tokio::test]
async fn the_tabs_are_those_the_message_was_sent_with_then_the_one_opened() {
    let library = Library::new().await;
    library.track("one", "One").await;
    library.track("two", "Two").await;
    let one = score_of(
        &library
            .host()
            .call("library.show", json!({ "to": to_track("one") }))
            .await
            .unwrap(),
    );
    let host = library.host_in(Some(Turn {
        shown: library.shown.clone(),
        thread: "thread".into(),
        message: "later".into(),
        tabs: vec![Page::Songs, score_page("one", &one)],
    }));
    let ids = |answer: &Value| -> Vec<Value> {
        answer["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tab| tab["track"]["id"].clone())
            .collect()
    };

    let before = host.call("library.tabs", json!({})).await.unwrap();
    assert_eq!(ids(&before), [Value::Null, json!("one")]);
    assert_eq!(before["tabs"][1]["track"]["title"], "One");

    host.call("library.show", json!({ "to": to_track("one") }))
        .await
        .unwrap();
    let again = host.call("library.tabs", json!({})).await.unwrap();
    assert_eq!(
        ids(&again),
        [Value::Null, json!("one")],
        "an open tab is not opened twice"
    );

    host.call("library.show", json!({ "to": to_track("two") }))
        .await
        .unwrap();
    let after = host.call("library.tabs", json!({})).await.unwrap();
    assert_eq!(ids(&after), [Value::Null, json!("one"), json!("two")]);
}
