use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::{Analysis, Here, ImportHandles, ImportRequest, Importer, LibraryHost};
use crate::agent::Page;
use crate::dispatch::{dispatch, AppServices};
use crate::events::{Event, EventSink, Events, Handoff};
use crate::models::agent_threads::AgentThread;
use crate::preprocessing::WorkerEnvironment;
use crate::sync::triggers::TurnAttribution;
use crate::test_support::TEST_OWNER;

/// What a host would have been asked to show.
#[derive(Clone, Default)]
struct Handoffs(Arc<Mutex<Vec<Handoff>>>);

impl EventSink for Handoffs {
    fn emit(&self, event: Event) {
        if let Event::AgentHandoff(handoff) = event {
            self.0.lock().unwrap().push(handoff);
        }
    }
}

impl Handoffs {
    fn taken(&self) -> Vec<Handoff> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

struct Library {
    directory: tempfile::TempDir,
    services: AppServices,
    venue: String,
    handoffs: Handoffs,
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
            handoffs: Handoffs::default(),
        }
    }

    /// The host a chat at `here` gets. Its workers have no Python to run, so
    /// an import's analysis ends at once instead of starting the real one.
    fn host(&self, here: Here) -> LibraryHost {
        LibraryHost::new(
            tokio::runtime::Handle::current(),
            self.services.db.0.clone(),
            self.services.storage.clone(),
            ImportHandles {
                workers: WorkerEnvironment::new(self.directory.path().join("no-python"), None),
                events: Events::new(self.handoffs.clone()),
                tasks: self.services.analysis_tasks.clone(),
                usage: self.services.usage.clone(),
            },
            TEST_OWNER.to_owned(),
            self.venue.clone(),
            here,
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

/// The score a `library.go` to a track went to.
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
    let host = library.host(Here::On(Page::Rig));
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
    assert!(library.handoffs.taken().is_empty());

    let opened = host
        .call(
            "library.go",
            json!({ "to": to_track(&id), "brief": "  Make a light show for this track.  " }),
        )
        .await
        .unwrap();
    let score = score_of(&opened);
    assert_eq!(opened["created"], true);
    assert_eq!(
        library.handoffs.taken(),
        [Handoff {
            venue_id: library.venue.clone(),
            page: score_page(&id, &score),
            brief: Some("Make a light show for this track.".into()),
        }]
    );

    // The score is the track's on this venue from then on: listed, and opened
    // again rather than made again.
    let tracks = host.call("library.tracks", json!({})).await.unwrap();
    assert_eq!(listed(&tracks, &id)["score"]["id"], score.as_str());
    let again = host
        .call("library.go", json!({ "to": to_track(&id) }))
        .await
        .unwrap();
    assert_eq!(score_of(&again), score);
    assert_eq!(again["created"], false);
    assert_eq!(
        library.handoffs.taken(),
        [Handoff {
            venue_id: library.venue.clone(),
            page: score_page(&id, &score),
            brief: None,
        }],
        "without a brief the page is shown and nothing is asked there"
    );
    library.settle().await;
}

/// On one thread the analysis has had no turn to run when the import answers.
#[tokio::test]
async fn an_imported_track_is_queued_by_the_time_the_import_answers() {
    let library = Library::new().await;
    let host = library.host(Here::On(Page::Rig));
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
    let host = library.host(Here::On(Page::Rig));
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
async fn a_turn_on_a_track_goes_to_another_track_but_sends_no_brief_to_its_own() {
    let library = Library::new().await;
    library.track("one", "One").await;
    library.track("two", "Two").await;
    let rig = library.host(Here::On(Page::Rig));
    let own = score_of(
        &rig.call("library.go", json!({ "to": to_track("one") }))
            .await
            .unwrap(),
    );
    library.handoffs.taken();

    let chat = library.host(Here::On(score_page("one", &own)));
    let error = chat
        .call(
            "library.go",
            json!({ "to": to_track("one"), "brief": "more" }),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "refused");
    assert!(library.handoffs.taken().is_empty());

    chat.call(
        "library.go",
        json!({ "to": to_track("two"), "brief": "more" }),
    )
    .await
    .unwrap();
    let handed = library.handoffs.taken();
    assert!(
        matches!(&handed[..], [Handoff { page: Page::Score { track_id, .. }, .. }] if track_id == "two"),
        "{handed:?}"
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
    let host = library.host(Here::On(Page::Rig));

    let opened = host
        .call("library.go", json!({ "to": to_track("one") }))
        .await
        .unwrap();

    assert_eq!(opened["created"], true);
    assert_ne!(score_of(&opened), "theirs");
}

#[tokio::test]
async fn every_page_can_be_gone_to_and_sent_a_request() {
    let library = Library::new().await;
    for (kind, page) in [("tracks", Page::Songs), ("rig", Page::Rig)] {
        let went = library
            .host(Here::On(Page::Live))
            .call("library.go", json!({ "to": { "kind": kind } }))
            .await
            .unwrap();
        assert_eq!(went["handed"], false);
        assert_eq!(
            library.handoffs.taken(),
            [Handoff {
                venue_id: library.venue.clone(),
                page,
                brief: None,
            }]
        );
    }

    let handed = library
        .host(Here::On(Page::Rig))
        .call(
            "library.go",
            json!({ "to": { "kind": "live" }, "brief": "Store four static looks as pads." }),
        )
        .await
        .unwrap();
    assert_eq!(handed["handed"], true);
    assert_eq!(
        library.handoffs.taken(),
        [Handoff {
            venue_id: library.venue.clone(),
            page: Page::Live,
            brief: Some("Store four static looks as pads.".into()),
        }]
    );

    let error = library
        .host(Here::On(Page::Live))
        .call(
            "library.go",
            json!({ "to": { "kind": "live" }, "brief": "again" }),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "refused");
    assert!(library.handoffs.taken().is_empty());
}

#[tokio::test]
async fn a_subagent_reads_the_library_and_moves_nobody() {
    let library = Library::new().await;
    library.track("one", "One").await;
    let host = library.host(Here::Delegated);

    let tracks = host.call("library.tracks", json!({})).await.unwrap();
    assert_eq!(listed(&tracks, "one")["title"], "One");

    for to in [to_track("one"), json!({ "kind": "live" })] {
        let error = host
            .call("library.go", json!({ "to": to, "brief": "go" }))
            .await
            .unwrap_err();
        assert_eq!(error.code, "refused", "{to}");
    }
    assert!(library.handoffs.taken().is_empty());
    let scores: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM scores")
        .fetch_one(&library.services.db.0)
        .await
        .unwrap();
    assert_eq!(scores, 0, "a refused hand-off made a score");
}

#[tokio::test]
async fn an_unknown_track_is_not_found() {
    let library = Library::new().await;
    let error = library
        .host(Here::On(Page::Rig))
        .call(
            "library.go",
            json!({ "to": to_track("nope"), "brief": "go" }),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "not_found");
    assert!(library.handoffs.taken().is_empty());
}

fn thread(kind: &str, subject: Option<(&str, &str)>, score: Option<&str>) -> AgentThread {
    AgentThread {
        id: "thread".into(),
        owner_user_id: "owner".into(),
        agent_kind: kind.into(),
        subject_kind: subject.map(|(kind, _)| kind.into()),
        subject_id: subject.map(|(_, id)| id.into()),
        venue_id: subject.map(|_| "venue".into()),
        score_id: score.map(Into::into),
        forked_from_thread_id: None,
        forked_at_message_id: None,
        parent_thread_id: None,
        parent_call_id: None,
        title: None,
        actor: None,
        engine: "api".into(),
        model: None,
        provider: None,
        effort: None,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

#[test]
fn every_turn_with_a_venue_can_reach_the_library() {
    let venue = Some(("venue", "venue"));
    let at = |thread: &AgentThread| Here::of(thread, None).unwrap().map(|(_, here)| here);

    assert_eq!(
        at(&thread("venue_rig", venue, None)),
        Some(Here::On(Page::Rig))
    );
    assert_eq!(
        at(&thread("perform_set", venue, None)),
        Some(Here::On(Page::Live))
    );
    assert_eq!(
        at(&thread(
            "track_copilot",
            Some(("track", "track")),
            Some("score")
        )),
        Some(Here::On(score_page("track", "score")))
    );
    assert_eq!(at(&thread("unbound", None, None)), None);
    // The track list sends with its venue in scope, and is the page it is on.
    assert_eq!(
        Here::of(&thread("venue_rig", venue, None), Some(Page::Songs))
            .unwrap()
            .map(|(_, here)| here),
        Some(Here::On(Page::Songs))
    );

    let mut child = thread("venue_rig", venue, None);
    child.parent_thread_id = Some("parent".into());
    assert_eq!(at(&child), Some(Here::Delegated));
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
    let host = library.host(Here::On(Page::Rig));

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
