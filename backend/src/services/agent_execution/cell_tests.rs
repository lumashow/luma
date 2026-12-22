use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::SqlitePool;

use crate::agent_execution::workspace::{PythonWorkspaceService, WorkerEnv};
use crate::models::agent_execution::{PythonCellResult, PythonScopeInput};
use crate::models::agent_threads::{
    AppendAgentThreadMessagesInput, CreateAgentThreadInput, NewAgentThreadMessage,
};
use crate::services::agent_execution::{
    cancel_python_cell_inner, run_python_cell_inner, LiveHandles,
};
use crate::storage::StorageRoot;

const TRACK_ID: &str = "trk-cell";
const TRACK_HASH: &str = "hashcell";
const SCORE_ID: &str = "score-cell";
const ANALYSIS_SCORE_ID: &str = "analysis-score-cell";
const SAMPLE_RATE: u32 = 48_000;
/// Absolute seconds; the values the assertions below are computed from.
const KICKS: [f64; 3] = [0.5, 1.5, 2.5];
const BEATS: [f64; 4] = [0.5, 1.0, 1.5, 2.0];

fn venv_python() -> Option<PathBuf> {
    crate::runtime::python::find_existing_venv_python(&crate::storage::cache_dir().ok()?)
}

fn worker_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("python")
        .join("luma_exec")
        .join("worker.py")
}

/// The bundled fixture definitions, so a venue fixture expands to real heads.
fn repo_resources_root() -> PathBuf {
    crate::resources::source_resources_root().expect("the repository has a fixture library")
}

async fn test_pool(dir: &Path) -> SqlitePool {
    let db_path = dir.join("luma-test.db");
    let migrate_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&db_path)
                .journal_mode(SqliteJournalMode::Wal)
                .create_if_missing(true)
                .foreign_keys(false),
        )
        .await
        .expect("migrate pool");
    sqlx::migrate!("./migrations")
        .run(&migrate_pool)
        .await
        .expect("migrations");
    migrate_pool.close().await;

    SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&db_path)
                .journal_mode(SqliteJournalMode::Wal)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .expect("pool")
}

/// The pages turns showed, as a host would hear them.
#[derive(Clone, Default)]
struct Shows(Arc<std::sync::Mutex<Vec<crate::events::Show>>>);

impl crate::events::EventSink for Shows {
    fn emit(&self, event: crate::events::Event) {
        if let crate::events::Event::AgentShows(show) = event {
            self.0.lock().unwrap().push(show);
        }
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    shows: Shows,
    pool: SqlitePool,
    storage: StorageRoot,
    resources_root: PathBuf,
    service: PythonWorkspaceService,
    live: LiveHandles,
    venue_id: String,
}

impl Fixture {
    async fn new(name: &str) -> Option<Self> {
        let Some(python_bin) = venv_python() else {
            eprintln!("[skip] {name}: no managed python env in the app cache directory");
            return None;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let pool = test_pool(dir.path()).await;
        let storage = StorageRoot::from_path(dir.path().join("config"));
        let env = WorkerEnv::new(python_bin, worker_script());
        let service = PythonWorkspaceService::with_env(storage.agent_workspaces_dir(), env);

        let controls = Arc::new(crate::controls::ControlBanks::default());
        let shows = Shows::default();
        let live = LiveHandles {
            auditions: None,
            perform: Arc::new(crate::perform::PerformSession::new(
                crate::render_engine::RenderEngine::default(),
                controls.clone(),
                pool.clone(),
                storage.clone(),
                repo_resources_root(),
                crate::host_audio::HostAudioState::default(),
                None,
            )),
            inputs: Arc::new(crate::inputs::InputHub::new(
                pool.clone(),
                controls.clone(),
                false,
            )),
            controls,
            // Importing never asks who is signed in, so any pool does for state.
            venue_files: Arc::new(crate::sync::venue_files::VenueFiles::new(
                pool.clone(),
                pool.clone(),
                &storage,
            )),
            usage: crate::usage::Usage::off(),
            import: crate::agent_execution::library_host::ImportHandles {
                workers: crate::preprocessing::worker_environment::WorkerEnvironment::new(
                    dir.path().join("cache"),
                    None,
                ),
                events: crate::events::Events::new(shows.clone()),
                tasks: crate::preprocessing::AnalysisTaskGroup::new(),
                usage: crate::usage::Usage::off(),
            },
            shown: Default::default(),
        };
        let f = Self {
            _dir: dir,
            shows,
            pool,
            storage,
            resources_root: repo_resources_root(),
            service,
            live,
            // Unique per test: `services::groups` keeps a process-wide cache.
            venue_id: format!("ven-{}", uuid::Uuid::new_v4()),
        };
        f.seed().await;
        Some(f)
    }

    async fn seed(&self) {
        std::fs::create_dir_all(self.storage.tracks_dir()).unwrap();
        sqlx::query(
            "INSERT INTO tracks (id, track_hash, title, artist, duration_seconds, file_path)
             VALUES (?, ?, 'Hex', 'Surgeon', 8.0, ?)",
        )
        .bind(TRACK_ID)
        .bind(TRACK_HASH)
        .bind(
            self.storage
                .tracks_dir()
                .join("hex.wav")
                .to_string_lossy()
                .to_string(),
        )
        .execute(&self.pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO track_beats
                (id, track_id, beats_json, downbeats_json, bpm, beats_per_bar)
             VALUES (lower(hex(randomblob(16))), ?, ?, '[0.5,2.5]', 120.0, 4)",
        )
        .bind(TRACK_ID)
        .bind(json!(BEATS).to_string())
        .execute(&self.pool)
        .await
        .unwrap();

        sqlx::query("INSERT INTO track_drum_onsets (track_id, onsets_json) VALUES (?, ?)")
            .bind(TRACK_ID)
            .bind(json!({ "kick": KICKS, "snare": [1.0], "hat": [] }).to_string())
            .execute(&self.pool)
            .await
            .unwrap();

        // A 4-second mono mix: a 1 Hz sine at 0.75 peak, so `max(|x|)` is known.
        let samples: Vec<f32> = (0..SAMPLE_RATE * 4)
            .map(|i| (i as f32 / SAMPLE_RATE as f32 * std::f32::consts::TAU).sin() * 0.75)
            .collect();
        crate::audio::cache::write_pcm_file(
            &self.storage.mix_pcm_path(TRACK_HASH),
            &samples,
            SAMPLE_RATE,
            1,
        )
        .unwrap();

        let root = seed_venue(&self.pool, &self.venue_id, "Basement").await;
        for (i, id) in ["fix-a", "fix-b"].iter().enumerate() {
            sqlx::query(
                "INSERT INTO fixtures (id, venue_id, universe, address, num_channels,
                    manufacturer, model, mode_name, fixture_path, label)
                 VALUES (?, ?, 1, ?, 7, 'Chauvet', 'SlimPAR 64', '7ch',
                    'lib:chauvet/slimpar-64', ?)",
            )
            .bind(id)
            .bind(&self.venue_id)
            .bind(1 + i as i64 * 8)
            .bind(format!("PAR {}", i + 1))
            .execute(&self.pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO venue_nodes
                     (id, venue_id, kind, catalog_ref, label, parent_id, my_socket, their_socket, roll)
                 VALUES (?, ?, 'fixture', 'lib:chauvet/slimpar-64', ?, ?, 'clamp', 'rig', 0.0)",
            )
            .bind(id)
            .bind(&self.venue_id)
            .bind(format!("PAR {}", i + 1))
            .bind(&root)
            .execute(&self.pool)
            .await
            .unwrap();
            for (key, value) in [("u", i as f64), ("v", 0.0), ("trim", 2.0)] {
                sqlx::query(
                    "INSERT INTO venue_node_params (id, node_id, venue_id, key, value)
                     VALUES (?, ?, ?, ?, ?)",
                )
                .bind(uuid::Uuid::new_v4().to_string())
                .bind(id)
                .bind(&self.venue_id)
                .bind(key)
                .bind(value)
                .execute(&self.pool)
                .await
                .unwrap();
            }
        }
    }

    /// Its durable venue and score
    /// are one indivisible scope of the owner's, who may edit it, so its cells
    /// attach to that session's turn ([`session_turn`]). Mutation
    /// authorization is exercised separately; these tests care only about
    /// analysis and namespace behavior.
    async fn thread(&self) -> String {
        sqlx::query(
            "INSERT OR IGNORE INTO scores (id, uid, track_id, venue_id, name)
             VALUES (?, 'owner', ?, ?, 'Analysis')",
        )
        .bind(ANALYSIS_SCORE_ID)
        .bind(TRACK_ID)
        .bind(&self.venue_id)
        .execute(&self.pool)
        .await
        .unwrap();
        crate::database::local::auth::arm_write_admission(&self.pool, Some("owner"))
            .await
            .unwrap();
        let thread = crate::database::local::agent_threads::create_thread(
            &self.pool,
            CreateAgentThreadInput {
                agent_kind: "track_copilot".to_string(),
                subject_kind: Some("track".into()),
                subject_id: Some(TRACK_ID.into()),
                venue_id: Some(self.venue_id.clone()),
                score_id: Some(ANALYSIS_SCORE_ID.to_string()),
                ..Default::default()
            },
            "owner",
        )
        .await
        .expect("create thread")
        .id;
        self.open_session(&thread).await;
        thread
    }

    /// Open `thread`'s session turn, which its cells attach to.
    async fn open_session(&self, thread: &str) {
        crate::database::local::agent_threads::append_messages(
            &self.pool,
            thread,
            AppendAgentThreadMessagesInput {
                operation_id: session_turn(thread),
                expected_head_message_id: None,
                messages: vec![NewAgentThreadMessage {
                    id: Some(session_turn(thread)),
                    role: "session".into(),
                    parts: json!([{ "type": "text", "text": "Session opened." }]),
                }],
            },
            "owner",
        )
        .await
        .expect("open the thread's session");
    }

    async fn editable_thread(&self) -> String {
        sqlx::query(
            "INSERT INTO scores (id, uid, track_id, venue_id, name)
             VALUES (?, 'owner', ?, ?, 'Main')",
        )
        .bind(SCORE_ID)
        .bind(TRACK_ID)
        .bind(&self.venue_id)
        .execute(&self.pool)
        .await
        .unwrap();

        for table in ["venues", "fixtures", "track_beats", "track_drum_onsets"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {table} SET uid = 'owner'"
            )))
            .execute(&self.pool)
            .await
            .unwrap();
        }
        crate::database::local::auth::arm_write_admission(&self.pool, Some("owner"))
            .await
            .unwrap();

        crate::database::local::agent_threads::create_thread(
            &self.pool,
            CreateAgentThreadInput {
                agent_kind: "track_copilot".into(),
                subject_kind: Some("track".into()),
                subject_id: Some(TRACK_ID.into()),
                venue_id: Some(self.venue_id.clone()),
                score_id: Some(SCORE_ID.into()),
                ..Default::default()
            },
            "owner",
        )
        .await
        .unwrap()
        .id
    }

    fn scope(&self) -> PythonScopeInput {
        PythonScopeInput {
            track_id: Some(TRACK_ID.into()),
            venue_id: Some(self.venue_id.clone()),
            window: Some((0.0, 4.0)),
            ..Default::default()
        }
    }

    async fn run(&self, thread_id: &str, code: &str) -> PythonCellResult {
        self.run_telling(thread_id, code, &|_| {}).await
    }

    async fn run_telling(
        &self,
        thread_id: &str,
        code: &str,
        waiting: &(dyn Fn(bool) + Sync),
    ) -> PythonCellResult {
        self.run_scoped(
            thread_id,
            code,
            self.scope(),
            Some(session_turn(thread_id)),
            waiting,
        )
        .await
    }

    async fn run_scoped(
        &self,
        thread_id: &str,
        code: &str,
        scope: PythonScopeInput,
        turn: Option<String>,
        waiting: &(dyn Fn(bool) + Sync),
    ) -> PythonCellResult {
        run_python_cell_inner(
            &self.pool,
            &self.storage,
            &self.resources_root,
            &self.service,
            &self.live,
            thread_id.to_string(),
            code.to_string(),
            scope,
            turn,
            "owner",
            None,
            None,
            waiting,
        )
        .await
        .expect("run_python_cell")
    }
}

#[track_caller]
fn expect_ok(result: &PythonCellResult, what: &str) {
    assert_eq!(
        result.status, "ok",
        "{what}\nstdout: {}\nstderr: {}\ntraceback: {:?}\nnotices: {:?}",
        result.stdout, result.stderr, result.traceback, result.notices
    );
}

#[track_caller]
fn repr_f64(result: &PythonCellResult, what: &str) -> f64 {
    expect_ok(result, what);
    result
        .repr
        .as_deref()
        .unwrap_or_else(|| panic!("{what}: no repr"))
        .parse()
        .unwrap_or_else(|e| panic!("{what}: repr {:?} is not a float: {e}", result.repr))
}

#[tokio::test]
async fn auditions_require_a_capability_even_with_a_saved_python_reference() {
    let Some(mut f) = Fixture::new("auditions").await else {
        return;
    };
    let thread = f.thread().await;
    let clips = crate::agent_execution::cell_host::Auditions::default();
    f.live.auditions = Some(clips.clone());
    let result = f
        .run(&thread, "saved = luma.audio.listen\nsaved('1-2')")
        .await;
    expect_ok(&result, "audition");
    assert!(!result.stdout.contains("UklGR"));
    let audio = clips.take();
    assert_eq!(audio.len(), 1);
    use base64::Engine as _;
    let wav = base64::engine::general_purpose::STANDARD
        .decode(&audio[0])
        .unwrap();
    assert_eq!(wav.len(), 44 + 2 * 24_000 * 2);
    let result = f.run(&thread, "luma.audio.compare([(0., .01)] * 9)").await;
    assert_eq!(result.status, "error");
    assert!(result.traceback.unwrap().contains("at most 8 excerpts"));
    assert_eq!(clips.take().len(), 8);
    f.live.auditions = None;
    let result = f
        .run(
            &thread,
            "assert not hasattr(luma.audio, 'listen')\nsaved('1-2')",
        )
        .await;
    assert_eq!(result.status, "error");
    assert!(result
        .traceback
        .unwrap()
        .contains("audio input is unavailable"));
    assert!(clips.take().is_empty());
}

#[tokio::test]
async fn a_track_cell_opens_a_conversation_image() {
    let Some(f) = Fixture::new("a_track_cell_opens_a_conversation_image").await else {
        return;
    };
    let thread = f.thread().await;
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(7, 9)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let sha = crate::agent::attachment::keep(&f.storage, png.get_ref()).unwrap();
    let attachment = crate::agent::Attachment::Image {
        name: "plot.png".into(),
        path: crate::agent::figures::path("owner", &sha),
        width: 7,
        height: 9,
        original: Some(sha),
    };
    crate::database::local::agent_threads::append_messages(
        &f.pool,
        &thread,
        AppendAgentThreadMessagesInput {
            operation_id: "add-image".into(),
            expected_head_message_id: Some(session_turn(&thread)),
            messages: vec![NewAgentThreadMessage {
                id: Some("plot".into()),
                role: "user".into(),
                parts: json!([{"type":"data-attachment", "data": attachment}]),
            }],
        },
        "owner",
    )
    .await
    .unwrap();
    let out = f.run(&thread, "plot, = luma.files.list()\nassert plot.name == 'plot.png'\nluma.files.open(plot.address)").await;
    expect_ok(&out, "read a photo attached to the conversation");
    let [image] = out.figures.as_slice() else {
        panic!("expected one image")
    };
    assert_eq!((image.width, image.height), (7, 9));
    assert!(image.local);
}

#[tokio::test]
async fn a_thread_computes_over_its_track_and_keeps_its_namespace() {
    let Some(f) = Fixture::new("a_thread_computes_over_its_track_and_keeps_its_namespace").await
    else {
        return;
    };
    let thread = f.thread().await;

    let out = f
        .run(
            &thread,
            "kicks = luma.features.drum_onsets[\"kick\"].values\nfloat(kicks.mean())",
        )
        .await;
    let expected = KICKS.iter().sum::<f64>() / KICKS.len() as f64;
    assert!(
        (repr_f64(&out, "kick mean") - expected).abs() < 1e-4,
        "kick mean: {:?}",
        out.repr
    );

    let out = f
        .run(
            &thread,
            "import numpy as np\nfloat(np.abs(luma.audio.mix.values).max())",
        )
        .await;
    assert!(
        (repr_f64(&out, "mix peak") - 0.75).abs() < 0.02,
        "mix peak: {:?}",
        out.repr
    );

    expect_ok(
        &f.run(
            &thread,
            "def gaps(times):\n    return [round(float(b - a), 3) for a, b in zip(times, times[1:])]\n",
        )
        .await,
        "define helper",
    );
    let out = f.run(&thread, "gaps(luma.features.beats.values)").await;
    expect_ok(&out, "use helper");
    assert_eq!(out.repr.as_deref(), Some("[0.5, 0.5, 0.5]"));

    let reanalysed = crate::models::beat_grid::BeatGrid {
        beats: vec![0.0, 2.0, 4.0],
        downbeats: vec![0.5, 2.5],
        bpm: 120.0,
        downbeat_offset: 0.5,
        beats_per_bar: 4,
    };
    crate::database::local::tracks::record_track_beats(
        &mut *f.pool.acquire().await.unwrap(),
        TRACK_ID,
        &reanalysed,
        1,
    )
    .await
    .unwrap();
    sqlx::query(
        "UPDATE scores SET grid_id = (SELECT id FROM track_beats WHERE track_id = ?1
                                      ORDER BY julianday(created_at) DESC, rowid DESC LIMIT 1)
         WHERE track_id = ?1",
    )
    .bind(TRACK_ID)
    .execute(&f.pool)
    .await
    .unwrap();
    let out = f
        .run(
            &thread,
            "(gaps(luma.features.beats.values), len(kicks), float(luma.features.beats.values[-1]))",
        )
        .await;
    expect_ok(&out, "refreshed binding");
    assert_eq!(out.repr.as_deref(), Some("([2.0, 2.0], 3, 4.0)"));

    let out = f
        .run(
            &thread,
            "import matplotlib.pyplot as plt\n\
             plt.figure(figsize=(4, 2), dpi=100)\n\
             plt.plot(luma.features.beats.values)\n",
        )
        .await;
    expect_ok(&out, "figure");
    assert_eq!(out.figures.len(), 1, "figures: {}", out.figures.len());
    let figure = &out.figures[0];
    assert_eq!((figure.width, figure.height), (400, 200));
    assert!(figure.artifact_rel.starts_with("outputs/"));
    assert!(figure.base64_png.len() > 1000, "base64 png looks empty");
    let png = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        &figure.base64_png,
    )
    .expect("base64");
    assert!(png.starts_with(b"\x89PNG"), "figure is not a PNG");

    let other = f.thread().await;
    let out = f.run(&other, "kicks").await;
    assert_eq!(out.status, "error", "second thread saw {:?}", out.repr);
    assert!(out.traceback.unwrap_or_default().contains("NameError"));

    f.service.shutdown_all();
}

#[tokio::test]
async fn a_cold_kernel_says_python_is_starting_and_a_warm_one_does_not() {
    let Some(f) =
        Fixture::new("a_cold_kernel_says_python_is_starting_and_a_warm_one_does_not").await
    else {
        return;
    };
    let thread = f.thread().await;
    let told = std::sync::Mutex::new(Vec::new());
    let waiting = |waiting: bool| told.lock().unwrap().push(waiting);

    expect_ok(
        &f.run_telling(&thread, "1 + 1", &waiting).await,
        "cold cell",
    );
    assert_eq!(
        *told.lock().unwrap(),
        [true, false],
        "the first cell starts the kernel"
    );

    expect_ok(
        &f.run_telling(&thread, "2 + 2", &waiting).await,
        "warm cell",
    );
    assert_eq!(
        *told.lock().unwrap(),
        [true, false],
        "a cell on a running kernel waits for nothing"
    );
}

#[tokio::test]
async fn python_execution_rejects_a_thread_owned_by_another_principal() {
    let Some(f) =
        Fixture::new("python_execution_rejects_a_thread_owned_by_another_principal").await
    else {
        return;
    };
    let thread = f.editable_thread().await;
    let mut scope = f.scope();
    scope.score_id = Some(SCORE_ID.into());

    let error = run_python_cell_inner(
        &f.pool,
        &f.storage,
        &f.resources_root,
        &f.service,
        &f.live,
        thread.clone(),
        "1 + 1".into(),
        scope,
        None,
        "another-user",
        None,
        None,
        &|_| {},
    )
    .await
    .unwrap_err();

    assert!(error.contains("not available"), "{error}");
    assert!(error.contains("not found"), "{error}");
    assert!(
        !f.storage.agent_workspaces_dir().join(thread).exists(),
        "an unauthorized request must not create or touch the owner's workspace"
    );
}

#[tokio::test]
async fn editable_python_accepts_only_its_own_durable_turn() {
    let Some(f) = Fixture::new("editable_python_accepts_only_its_own_durable_turn").await else {
        return;
    };
    let thread = f.editable_thread().await;
    // A real assistant row to point at: a cell may only attach to a turn a
    // principal opened, and an assistant's answer is not one.
    crate::database::local::agent_threads::append_messages(
        &f.pool,
        &thread,
        AppendAgentThreadMessagesInput {
            operation_id: "test-assistant-turn".into(),
            expected_head_message_id: None,
            messages: vec![NewAgentThreadMessage {
                id: Some("assistant-turn".into()),
                role: "assistant".into(),
                parts: json!([{ "type": "text", "text": "Done." }]),
            }],
        },
        "owner",
    )
    .await
    .expect("an assistant row appends like any other");
    let mut scope = f.scope();
    scope.score_id = Some(SCORE_ID.into());

    for turn_message_id in ["unpersisted-turn", "foreign-user-turn"] {
        let error = run_python_cell_inner(
            &f.pool,
            &f.storage,
            &f.resources_root,
            &f.service,
            &f.live,
            thread.clone(),
            "1 + 1".into(),
            scope.clone(),
            Some(turn_message_id.into()),
            "owner",
            None,
            None,
            &|_| {},
        )
        .await
        .unwrap_err();
        assert!(
            error.contains("not durable in this agent thread"),
            "{error}"
        );
    }
    let assistant_error = run_python_cell_inner(
        &f.pool,
        &f.storage,
        &f.resources_root,
        &f.service,
        &f.live,
        thread.clone(),
        "1 + 1".into(),
        scope,
        Some("assistant-turn".into()),
        "owner",
        None,
        None,
        &|_| {},
    )
    .await
    .unwrap_err();
    assert!(
        assistant_error.contains("must be a durable user or session turn"),
        "{assistant_error}"
    );
    assert!(
        !f.storage.agent_workspaces_dir().join(&thread).exists(),
        "an unbound turn must not create or touch the thread workspace"
    );

    // A client that runs cells without speaking opens a *session* turn, and
    // it is as attributable as a user's: this is what lets the MCP host stop
    // fabricating a user message just to have something to attach to.
    crate::database::local::agent_threads::append_messages(
        &f.pool,
        &thread,
        AppendAgentThreadMessagesInput {
            operation_id: "test-session-turn".into(),
            expected_head_message_id: Some("assistant-turn".into()),
            messages: vec![NewAgentThreadMessage {
                id: Some("session-turn".into()),
                role: "session".into(),
                parts: json!([{ "type": "text", "text": "Session opened on Aurora." }]),
            }],
        },
        "owner",
    )
    .await
    .expect("a session turn appends like any other row — no trigger gates it");
    let mut session_scope = f.scope();
    session_scope.score_id = Some(SCORE_ID.into());
    let outcome = run_python_cell_inner(
        &f.pool,
        &f.storage,
        &f.resources_root,
        &f.service,
        &f.live,
        thread.clone(),
        "1 + 1".into(),
        session_scope,
        Some("session-turn".into()),
        "owner",
        None,
        None,
        &|_| {},
    )
    .await
    .expect("an editable cell attaches to a session turn");
    assert_eq!(outcome.status, "ok", "{outcome:?}");
    assert_eq!(outcome.repr.as_deref(), Some("2"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_a_thread_interrupts_its_busy_cell() {
    let Some(f) = Fixture::new("cancelling_a_thread_interrupts_its_busy_cell").await else {
        return;
    };
    let thread = f.thread().await;
    // Warm the kernel, so the cancel below races the loop and not the startup.
    expect_ok(&f.run(&thread, "keep = 5").await, "warm up");

    let canceller = async {
        // The cell must actually be running before the cancel lands.
        for _ in 0..200 {
            if cancel_python_cell_inner(&f.service, &thread) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    };

    let (out, cancelled) = tokio::join!(f.run(&thread, "while True:\n    pass\n"), canceller);
    assert!(cancelled, "nothing was in flight to cancel");
    assert_eq!(out.status, "interrupted", "{out:?}");
    assert!(
        out.duration_ms < 30_000,
        "cancel took {}ms",
        out.duration_ms
    );

    let out = f.run(&thread, "keep").await;
    expect_ok(&out, "after interrupt");
    assert_eq!(out.repr.as_deref(), Some("5"));
    assert!(!cancel_python_cell_inner(&f.service, &thread));

    f.service.shutdown_all();
}

/// Stopping a turn drops the cell's future mid-run. The blocking kernel call
/// must not carry on unseen until its 90 s limit: that holds the thread's cell
/// slot, and the next turn's first cell would find it still busy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_a_running_cell_interrupts_it() {
    let Some(f) = Fixture::new("dropping_a_running_cell_interrupts_it").await else {
        return;
    };
    let thread = f.thread().await;
    expect_ok(&f.run(&thread, "keep = 5").await, "warm up");

    let dropped = tokio::time::timeout(
        Duration::from_secs(2),
        f.run(&thread, "while True:\n    pass\n"),
    )
    .await;
    assert!(dropped.is_err(), "the busy cell finished on its own");

    let mut freed = false;
    for _ in 0..600 {
        if f.service.claim_cell(&thread).is_ok() {
            freed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(freed, "the dropped cell still holds the slot after 30 s");

    let out = f.run(&thread, "keep").await;
    expect_ok(&out, "after the dropped cell");
    assert_eq!(out.repr.as_deref(), Some("5"));

    f.service.shutdown_all();
}

/// A real definition, because `distribute` reads its dimensions: two Rogue R2
/// Spots claim twice the head's width and a 3 m tower face holds them with
/// room to spare.
const MOVER: &str = "lib:chauvet/rogue-r2-spot";
const MOVER_MODE: &str = "18ch";

impl Fixture {
    /// Empty on purpose: the acceptance is that a *program* builds the rig, so
    /// anything seeded here would be a piece the program did not put there.
    async fn empty_venue(&self) -> (String, String) {
        let venue_id = format!("ven-empty-{}", uuid::Uuid::new_v4());
        seed_venue(&self.pool, &venue_id, "Empty Room").await;
        crate::database::local::auth::arm_write_admission(&self.pool, Some("owner"))
            .await
            .unwrap();
        let thread = crate::database::local::agent_threads::create_thread(
            &self.pool,
            CreateAgentThreadInput {
                agent_kind: "venue_rig".to_string(),
                subject_kind: Some("venue".into()),
                subject_id: Some(venue_id.clone()),
                venue_id: Some(venue_id.clone()),
                ..Default::default()
            },
            "owner",
        )
        .await
        .expect("create venue thread")
        .id;
        self.open_session(&thread).await;
        (venue_id, thread)
    }

    async fn run_in_venue(&self, thread_id: &str, venue_id: &str, code: &str) -> PythonCellResult {
        self.run_scoped(
            thread_id,
            code,
            PythonScopeInput {
                venue_id: Some(venue_id.to_string()),
                ..Default::default()
            },
            Some(session_turn(thread_id)),
            &|_| {},
        )
        .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_on_the_rig_opens_a_track_and_edits_its_score() {
    let Some(f) = Fixture::new("open a track").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;
    // The library lists the reader's own tracks.
    sqlx::query("UPDATE tracks SET uid = 'owner' WHERE id = ?")
        .bind(TRACK_ID)
        .execute(&f.pool)
        .await
        .unwrap();
    let before = f.run_in_venue(&thread, &venue_id, "luma.track").await;
    assert!(
        before
            .repr
            .as_deref()
            .is_some_and(|repr| repr.contains("no track is open")),
        "{:?}",
        before.repr
    );

    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"
tracks = luma.tracks("hex")
print(tracks)
luma.views.arrange.open(tracks[0])
"#,
        )
        .await;
    expect_ok(&out, "open the track");
    assert!(out.stdout.contains("Hex — Surgeon"), "{}", out.stdout);
    assert!(out.stdout.contains("no score here yet"), "{}", out.stdout);

    let shown = std::mem::take(&mut *f.shows.0.lock().unwrap());
    let [show] = &shown[..] else {
        panic!("one page shown, got {shown:?}");
    };
    assert_eq!(show.venue_id, venue_id);
    let crate::agent::Page::Score { track_id, score_id } = &show.page else {
        panic!("a track's score, got {:?}", show.page);
    };
    assert_eq!(track_id, TRACK_ID);

    // The same turn's next cell edits the score it put on screen.
    let track = f
        .run_in_venue(&thread, &venue_id, "(luma.track.id, luma.track.editable)")
        .await;
    expect_ok(&track, "read the opened score");
    assert_eq!(
        track.repr.as_deref(),
        Some(format!("('{TRACK_ID}', True)").as_str())
    );
    let opened: String =
        sqlx::query_scalar("SELECT id FROM scores WHERE track_id = ? AND venue_id = ?")
            .bind(TRACK_ID)
            .bind(&venue_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(&opened, score_id);
    f.service.shutdown_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_light_snaps_to_a_real_model_face() {
    use luma_scene::mesh::{box_mesh, export::glb, Material};
    let Some(f) = Fixture::new("venue surface").await else {
        return;
    };
    let (venue, thread) = f.empty_venue().await;
    let path = f._dir.path().join("riser.glb");
    std::fs::write(
        &path,
        glb(&box_mesh(glam::vec3(4., 2., 1.)), &Material::default()),
    )
    .unwrap();
    let code = format!(
        r#"
from math import dist
v = luma.venue
box = v.import_glb({}, at=(2, -3, 1), yaw=90)
side = v.surface(box,near=(4,-3,1))
assert dist(side.point,(2.5,-3,1)) < 1e-8 and dist(side.normal,(1,0,0)) < 1e-8, side
head = v.fixture_library("rogue r2 spot")[0]
v.place(head.path, mode=head.mode(18), at=(0,0))
light = v.fixtures[-1]
v.snap(light, on=box, near=(2,-3,4))
standing, = v.nodes(ids=[light])
assert standing.at == (2,-3) and standing.trim == 2 and standing.host != box.id, standing
for near in [(4,-3,1), (2,-3,-1)]:
    try:
        v.snap(light, on=box, near=near)
        raise AssertionError("stood on a side or the underside")
    except luma.VenueRefused as e:
        assert "top face" in str(e), e
    same, = v.nodes(ids=[light])
    assert (same.at,same.trim,same.host) == (standing.at,standing.trim,standing.host)
v.snap(light, on=box, near=(4,-3,1), attach=True)
mounted, = v.nodes(on=box)
assert mounted.id == light.id and dist(mounted.face,side.normal) < 1e-8, mounted
assert mounted.at[0] >= side.point[0]
v.remove(box)
assert not v.fixtures
"#,
        json!(path)
    );
    let out = f.run_in_venue(&thread, &venue, &code).await;
    expect_ok(&out, "snap to a model");
    f.service.shutdown_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_python_program_places_two_copies_of_one_glb() {
    use luma_scene::mesh::{box_mesh, export::glb, Material};
    let Some(f) = Fixture::new("venue GLB import").await else {
        return;
    };
    let (venue, thread) = f.empty_venue().await;
    let path = f._dir.path().join("stage box.glb");
    let bytes = glb(&box_mesh(glam::Vec3::ONE), &Material::default());
    std::fs::write(&path, &bytes).unwrap();
    let code = format!(
        r#"
from pathlib import Path
v = luma.venue
src = Path({})
a = v.import_glb(src, at=(2, -3, 1), yaw=90, label="Left")
copy = Path("right.glb")
copy.write_bytes(src.read_bytes())
b = v.import_glb(copy, at=(-2, 3))
copy.write_bytes(b"broken")
try:
    v.import_glb(copy)
    raise AssertionError("accepted a broken GLB")
except luma.VenueRefused as e:
    assert "right.glb" in str(e)
left, = v.nodes(label="Left")
right, = v.nodes(label="right.glb")
assert (left.id, right.id) == (a.id, b.id) and a.id != b.id
assert left.at == (2, -3) and left.z == 1
assert right.at == (-2, 3) and right.z == 0
assert left.catalog_ref == right.catalog_ref
assert left.origin == (2, -3, 1) and left.size == (1, 1, 1)
from math import dist
assert dist(v.extent(a).min, (1.5, -3.5, 0.5)) < 1e-9, v.extent(a).min
assert not v.nodes(overlapping=a)
touch = v.import_glb(src, at=(3, -3, 1))
assert not v.nodes(overlapping=a)
inside = v.import_glb(src, at=(2.4, -3, 1))
assert [n.id for n in v.nodes(overlapping=a)] == [inside.id]
v.remove([touch, inside])
v.remove(b)
assert [n.id for n in v.nodes(kind="piece")] == [a.id]
"#,
        json!(path)
    );
    let out = f.run_in_venue(&thread, &venue, &code).await;
    expect_ok(&out, "place a GLB twice");
    let files = f.live.venue_files.list(&venue).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].hash, luma_scene::asset::FileHash::of(&bytes));
    let scene = crate::stage_render::VenueGeometry::load(
        &f.pool,
        &f.live.venue_files,
        &f.resources_root,
        &venue,
    )
    .await
    .unwrap();
    let pose = scene
        .venue
        .poses()
        .find(|p| p.label.as_deref() == Some("Left"))
        .unwrap();
    let right = pose.world.transform_vector3(glam::DVec3::X);
    assert!(luma_scene::build::facade_from_three(right).abs_diff_eq(glam::DVec3::Y, 1e-9));
    f.service.shutdown_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_model_and_its_floor_lights_move_and_copy_as_one() {
    use luma_scene::mesh::{box_mesh, export::glb, Material};
    let Some(f) = Fixture::new("venue assembly").await else {
        return;
    };
    let (venue, thread) = f.empty_venue().await;
    let path = f._dir.path().join("tree.glb");
    std::fs::write(&path, glb(&box_mesh(glam::Vec3::ONE), &Material::default())).unwrap();
    let code = format!(
        r#"
from math import dist
v=luma.venue
tree=v.import_glb({}, at=(1,-2,1))
head=v.fixture_library("rogue r2 spot")[0]
v.place(head.path, mode=head.mode(18), at=(2,-2),trim=2)
lamp, = v.fixtures
def check(node, u, v_, z):
    row, = v.nodes(ids=[node])
    assert dist(row.at, (u,v_)) < 1e-8 and abs(row.trim-z)<1e-8, row
tree2, lamp2 = v.assembly(tree, at=(5,0,3), lights=[lamp], yaw=90, copy=True)
assert tree2 != tree.id and lamp2 != lamp.id and len(v.fixtures)==2
check(tree2,5,0,3)
check(lamp2,5,1,4)
check(lamp,2,-2,2)
assert v.assembly(tree2, at=(-2,0),lights=[lamp2],yaw=180) == (tree2,lamp2)
check(lamp2,-3,0,1)
try:
    v.assembly(tree,at=(6,1),lights=[lamp,lamp])
    raise AssertionError("duplicate light")
except luma.VenueRefused:
    pass
check(tree,1,-2,1)
check(lamp,2,-2,2)
v.assembly(tree,at=(7,7))
check(tree,7,7,0)
"#,
        json!(path)
    );
    let out = f.run_in_venue(&thread, &venue, &code).await;
    expect_ok(&out, "move an assembly");
    f.service.shutdown_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_python_program_imports_the_gdtf_it_wrote_and_patches_it_as_its_turn() {
    let Some(f) = Fixture::new("venue import").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;
    // The upload queue on every pooled connection, over one shared table.
    sqlx::query(
        "CREATE TABLE powersync_crud
             (seq INTEGER PRIMARY KEY AUTOINCREMENT, op TEXT, id TEXT, type TEXT, data TEXT,
              metadata TEXT)",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let mut connections = Vec::new();
    for _ in 0..4 {
        let mut connection = f.pool.acquire().await.unwrap();
        crate::sync::triggers::install(&mut connection)
            .await
            .unwrap();
        connections.push(connection);
    }
    drop(connections);

    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"
import zipfile

def mode(name, geometry):
    channels = "".join(
        f'<DMXChannel Offset="{slot}" Geometry="Beam"><LogicalChannel Attribute="{a}">'
        f'<ChannelFunction Attribute="{a}" Default="0/1"/></LogicalChannel></DMXChannel>'
        for slot, a in enumerate(["Dimmer", "Mystery"], 1))
    return f'<DMXMode Name="{name}" Geometry="{geometry}"><DMXChannels>{channels}</DMXChannels></DMXMode>'

with zipfile.ZipFile("probe.gdtf", "w") as archive:
    archive.writestr("description.xml",
        '<GDTF DataVersion="1.2"><FixtureType Name="Probe" Manufacturer="Synthetic">'
        '<Geometries><Geometry Name="Base"><Beam Name="Beam" BeamAngle="20"/></Geometry></Geometries>'
        f'<DMXModes>{mode("Two/2", "Base")}{mode("Broken", "Missing")}</DMXModes></FixtureType></GDTF>')

v = luma.venue
assert not v.fixture_library("synthetic probe")
added = v.import_gdtf("probe.gdtf")
print(added)
found = v.fixture_library("synthetic probe")[0]
beam = v.place("truss", at=(0.0, 2.0), length=4, direction=(1, 0, 0), trim=4.0)
row = v.distribute(found.path, 2, on=beam, face=(0, 0, -1))
shot = v.render(highlight=row.fixtures, focus=row.fixtures)
side = v.render(highlight=row.fixtures, camera=shot.camera.orbit(right=90))
try:
    v.import_gdtf("missing.gdtf")
    refused = False
except Exception as error:
    refused = "missing.gdtf" in str(error)
(found.path == added[0].path, [m.name for m in found.modes],
 [(f.mode, f.num_channels) for f in v.fixtures], shot.width > 0 and side.width > 0, refused)
"#,
        )
        .await;
    expect_ok(&out, "import a fixture");
    assert_eq!(
        out.repr.as_deref(),
        Some("(True, ['Two/2'], [('Two/2', 2), ('Two/2', 2)], True, True)"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("Broken: not imported"),
        "{}",
        out.stdout
    );
    assert!(out.stdout.contains("Two/2: "), "{}", out.stdout);

    let kept: Vec<String> = sqlx::query_scalar("SELECT venue_id FROM venue_files")
        .fetch_all(&f.pool)
        .await
        .unwrap();
    assert_eq!(kept, [venue_id]);
    let uploads = |table| crate::sync::triggers::installed::attributions(&f.pool, table);
    let file = uploads("venue_files").await;
    let patched = uploads("fixtures").await;
    assert_eq!(patched.len(), 2);
    assert_eq!(file.len(), 1);
    let turn = file[0].1.as_ref().expect("an attributed upload");
    assert_eq!(turn["thread"], thread);
    assert_eq!(turn["message"], session_turn(&thread));
    assert!(patched.iter().all(|(_, by)| by.as_ref() == Some(turn)));
    f.service.shutdown_all();
}

fn session_turn(thread: &str) -> String {
    format!("{thread}-session")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_python_program_moves_a_light_and_it_stays_the_same_light() {
    let Some(f) = Fixture::new("venue move").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;
    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"
v = luma.venue
def where(id):
    node = v.nodes(ids=[id])[0]
    return (round(node.at[0], 2), round(node.at[1], 2), round(node.z, 1))
def patch(id):
    return [(f.universe, f.address) for f in v.fixtures if f.id == id]

beam = v.place("truss", at=(0.0, 2.0), length=6, direction=(1, 0, 0), trim=4.0)
light = v.place(MOVER, at=(3.0, 4.0), mode=MODE).fixtures[0]
other = v.place(MOVER, on=beam, at=-2.0, face=(0, 0, -1), mode=MODE).fixtures[0]
v.group("movers", [light])
before = patch(light.id)

v.move(light, at=(-1.0, 5.0))
on_floor = where(light.id)
v.move(light, on=beam, at=1.5, face=(0, 0, -1))
hung = where(light.id)
v.move(light, at=0.5)
slid = where(light.id)
try:
    v.move(light, at=-2.0)
    taken = False
except luma.VenueRefused:
    taken = True

grouped = [g.split() for g in str(v.groups()).splitlines() if g.strip().startswith("movers")]
(on_floor[:2], hung[:2], hung[2] > 3, slid[:2], taken, patch(light.id) == before,
 grouped[0][1], where(other.id)[:2])
"#
            .replace("MOVER", &format!("{MOVER:?}"))
            .replace("MODE", &format!("{MOVER_MODE:?}"))
            .as_str(),
        )
        .await;
    expect_ok(&out, "move a light");
    let repr = out.repr.clone().unwrap_or_default();
    assert_eq!(
        repr, "((-1.0, 5.0), (1.5, 2.0), True, (0.5, 2.0), True, True, '1', (-2.0, 2.0))",
        "{}",
        out.stdout
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_python_program_sizes_the_room_and_hangs_lights_on_its_walls() {
    let Some(f) = Fixture::new("venue room").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;
    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"
v = luma.venue
def where(light):
    node = v.nodes(ids=[light.fixtures[0].id])[0]
    return (round(node.at[0], 1), round(node.at[1], 1), round(node.z, 1))

said = v.room(width=10, depth=8, height=6)
back = where(v.place(MOVER, at=(2.0, 1.0), face=(0, 1, 0), mode=MODE))
side = where(v.place(MOVER, at=(-1.0, -2.0), face=(1, 0, 0), mode=MODE))
try:
    v.room()
    cleared = True
except luma.VenueRefused:
    cleared = False
(said, back[0], back[1] < -3.5, back[2] > 3.5,
 side[0] < -4.5, side[1], side[2] < 1.5, cleared)
"#
            .replace("MOVER", &format!("{MOVER:?}"))
            .replace("MODE", &format!("{MOVER_MODE:?}"))
            .as_str(),
        )
        .await;
    expect_ok(&out, "size the room");
    let repr = out.repr.clone().unwrap_or_default();
    assert_eq!(
        repr, "('the room is 10 x 8 x 6 m', 2.0, True, True, True, -1.0, True, False)",
        "{}",
        out.stdout
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_python_program_places_lights_at_points_of_the_room() {
    let Some(f) = Fixture::new("venue points").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;
    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"
v = luma.venue
def where(row):
    node = v.nodes(ids=[row.fixtures[0].id])[0]
    return (round(node.at[0], 2), round(node.at[1], 2), round(node.z, 1))

floor = where(v.place(MOVER, at=(3.0, 4.0), mode=MODE))
hung = where(v.place(MOVER, at=(-2.0, 5.0), face=(0, 0, -1), trim=5.0, mode=MODE))
decks = [v.place("deck", at=(0.0, -3.0)),
         v.place("deck", at=(4.0, -3.0), direction=(0, 1, 0))]
on_deck = [where(v.place(MOVER, on=deck, at=(0.3, 0.2), mode=MODE)) for deck in decks]
beam = v.place("truss", at=(0.0, 2.0), length=4, direction=(1, 0, 0), trim=4.0)
refused = []
for at in ((1.0, 0.8), (0.0, 3.0)):
    try:
        v.place(MOVER, on=beam if at[1] < 1 else decks[0], at=at, face=(0, 0, -1) if at[1] < 1 else None, mode=MODE)
    except luma.VenueRefused:
        refused.append(at)

(floor[:2], hung[:2], hung[2] > floor[2] + 4,
 [(round(x - deck.at[0], 2), round(y - deck.at[1], 2)) for (x, y, _), deck in zip(on_deck, decks)],
 len(refused))
"#
            .replace("MOVER", &format!("{MOVER:?}"))
            .replace("MODE", &format!("{MOVER_MODE:?}"))
            .as_str(),
        )
        .await;
    expect_ok(&out, "place lights at points");
    let repr = out.repr.clone().unwrap_or_default();
    assert_eq!(
        repr, "((3.0, 4.0), (-2.0, 5.0), True, [(0.3, 0.2), (0.3, 0.2)], 2)",
        "{}",
        out.stdout
    );
}

/// Nothing below is mocked: the manifest is assembled from this database, the
/// worker loads it, and every verb is one call into `services::stage_ops` —
/// the module `dispatch::handlers::stage` calls for the human page.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_python_program_builds_a_rig_from_an_empty_venue() {
    let Some(f) = Fixture::new("venue facade").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;

    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"
catalog = luma.venue.catalog()

# A portal, stated as a chain: a tower up, a corner, the beam across, a corner,
# a tower back down. Nothing here names a socket and nothing does arithmetic
# against a pose — the cursor carries the truth forward.
t = luma.venue.place("truss", at=(-5.5, 0.0), length=8, direction=(0, 0, 1),
                     label="left leg")
t = t.add("corner")
beam = t = t.add("truss", length=11, direction=(1, 0, 0), label="beam")
t = t.add("corner")
right = t.add("truss", length=8, direction=(0, 0, -1), label="right leg")

# Movers under the beam, hung by pointing at the face rather than naming it.
row = luma.venue.distribute(MOVER, 6, on=beam, face=(0, 0, -1), mode=MODE,
                            label="wash")

portal = luma.venue.extent(luma.venue.nodes())
legs = luma.venue.nodes(label="*leg")

(
    len(catalog.pieces) > 0,
    round(beam.size[0], 2),
    abs(portal.centre[0]) < 0.5,
    round(right.at[0] - beam.at[0], 2) > 0,
    row.ok and len(row.fixtures) == 6,
    len(legs),
)
"#
            .replace("MOVER", &format!("{MOVER:?}"))
            .replace("MODE", &format!("{MOVER_MODE:?}"))
            .as_str(),
        )
        .await;
    expect_ok(&out, "build the rig");
    let repr = out.repr.clone().unwrap_or_default();
    assert!(
        repr.starts_with("(True, 11.0, True, True, True, 2)"),
        "the rig did not come out as asked: {repr}\n{}",
        out.stdout
    );

    // The tree names the relations, and the map draws the room. Two channels,
    // one solve apiece — and the four movers exist only because `distribute`
    // put them there.
    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            "tree = luma.venue.describe(detail=True)\n\
             plan = luma.venue.tiles()\n\
             (tree.count('truss/straight'), tree.count('fixture'), \
              len(plan.splitlines()) > 3, \
              '+v toward the crowd' in tree)",
        )
        .await;
    expect_ok(&out, "describe the rig");
    assert_eq!(
        out.repr.as_deref(),
        Some("(3, 6, True, True)"),
        "{}",
        out.stdout
    );

    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            "before = len(luma.venue.groups())\n\
             g = luma.venue.generate_groups()\n\
             (before, len(g) > 0, any(len(n) == 6 for n in g), \
             all(n.name for n in g), \
             [n.name for n in luma.venue.groups()] == [n.name for n in g])",
        )
        .await;
    expect_ok(&out, "generate the group tree");
    assert_eq!(
        out.repr.as_deref(),
        Some("(0, True, True, True, True)"),
        "{}",
        out.stdout
    );

    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            "v = luma.venue\n\
             before = v.groups().names()\n\
             v.group('scratch', [])\n\
             said = v.remove_group('scratch')\n\
             (said, v.groups().names() == before)",
        )
        .await;
    expect_ok(&out, "remove a group");
    assert_eq!(
        out.repr.as_deref(),
        Some("('removed group scratch', True)"),
        "{}",
        out.stdout
    );

    f.service.shutdown_all();
}

/// `describe()` says which way each light points, and the word tracks the way
/// its host is hung — which is the half of a patch a tree of relations cannot
/// say and the reason "hang it on the underside" is not advice a caller can act
/// on without checking.
///
/// The same face name on the same piece means the same side of it whether the
/// piece stands on the floor or hangs from the rig — a stick flown from the
/// grid keeps the underside it had on the ground — and an aim turns the word
/// again. Measured through the facade, not restated.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn describe_says_which_way_each_light_points() {
    let Some(f) = Fixture::new("venue beam words").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;

    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            &r#"
head = luma.venue.fixture_library("rogue r2 spot")[0]

def beam(node_id, tree):
    line = [l for l in tree.splitlines() if node_id in l][0]
    return line.rsplit("beam=", 1)[1].split()[0]

# The same stick, once standing on the floor and once hung from the grid — the
# grid is the room's other face and is named by pointing at it. A piece hangs
# *under* a down-facing surface rather than turning over, so its underside is
# its underside either way and both rows point at the floor.
standing = luma.venue.place("truss", at=(-4.0, 0.0), length=2.0, trim=3.0)
hanging = luma.venue.place("truss", at=(4.0, 0.0), length=2.0,
                           face=(0, 0, -1), trim=6.0)
on_floor = luma.venue.distribute(head.path, 1, on=standing, face=(0, 0, -1),
                                 mode=head.mode(18))
flown = luma.venue.distribute(head.path, 1, on=hanging, face=(0, 0, -1),
                              mode=head.mode(18))

tree = luma.venue.describe(detail=True)
rest = (beam(on_floor.fixtures[0].id, tree),
        beam(flown.fixtures[0].id, tree))

# An aim is stated, not dialled: point it at the crowd and read the word back.
luma.venue.aim(flown.fixtures[0], direction=(0, 1, 0))
(rest, beam(flown.fixtures[0].id, luma.venue.describe(detail=True)))
"#,
        )
        .await;
    expect_ok(&out, "beam words");
    let repr = out.repr.clone().unwrap_or_default();
    assert_eq!(
        repr, "(('down', 'down'), 'house')",
        "the beam word did not follow the mount or the aim: {repr}\n{}",
        out.stdout
    );

    f.service.shutdown_all();
}

/// A component is a function over the same verbs, run somewhere that is not the
/// venue yet — and stamping it is copies, not a second kind of node.
///
/// The lights the component asked for are recorded and patched at the
/// stamp, because a draft has no patch to address them in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draft_previews_a_component_and_stamps_copies_of_it() {
    let Some(f) = Fixture::new("venue drafts").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;

    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            &r#"
def portal(s, width=11, height=8):
    t = s.place("truss", at=(-width / 2, 0), length=height, direction=(0, 0, 1))
    t = t.add("corner")
    beam = t = t.add("truss", length=width, direction=(1, 0, 0))
    t = t.add("corner")
    t.add("truss", length=height, direction=(0, 0, -1))
    s.distribute(MOVER, 4, on=beam, face=(0, 0, -1), mode=MODE)

gate = luma.venue.draft(portal, width=11)

# The venue is untouched while the draft is being looked at.
untouched = len(luma.venue.nodes()) == 0
span = gate.extent
preview = gate.render(width=320, height=180)

# Three stamps, six metres apart. Each one is ordinary rows.
for i in range(3):
    luma.venue.stamp(gate, at=(0.0, 4.0 + 6.0 * i))

rig = luma.venue.extent(luma.venue.nodes())
rows = luma.venue.nodes(kind="fixture")
(untouched, span.count, round(span.size[0], 1), round(rig.size[1], 1),
 len(rows))
"#
            .replace("MOVER", &format!("{MOVER:?}"))
            .replace("MODE", &format!("{MOVER_MODE:?}")),
        )
        .await;
    expect_ok(&out, "draft and stamp");
    let repr = out.repr.clone().unwrap_or_default();
    assert!(
        repr.starts_with("(True, 5, 11.7, 12.3,"),
        "the draft did not preview as asked: {repr}\n{}",
        out.stdout
    );
    assert!(repr.ends_with(", 12)"), "the stamps did not land: {repr}");

    f.service.shutdown_all();
}

/// A piece the catalog does not have is refused at the call that named it, with
/// the near misses in the message — not placed as a node with no geometry that
/// the renderer discovers later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_the_catalog_does_not_have_is_refused() {
    let Some(f) = Fixture::new("venue unknown piece").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;

    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            "try:\n\
            \x20   luma.venue.place(\"trusss\", at=(0, 0))\n\
            \x20   refusal = None\n\
             except luma.VenueRefused as error:\n\
            \x20   refusal = str(error)\n\
             (refusal, len(luma.venue.nodes()))",
        )
        .await;
    expect_ok(&out, "unknown piece");
    let repr = out.repr.clone().unwrap_or_default();
    assert!(
        repr.contains("neither a catalog piece nor a fixture") && repr.contains("truss"),
        "the refusal did not name what the catalog has: {repr}"
    );
    assert!(
        repr.ends_with(", 0)"),
        "a refused place left rows behind: {repr}"
    );

    f.service.shutdown_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_perform_thread_changes_the_set_and_any_page_reaches_it() {
    let Some(f) = Fixture::new("perform facade").await else {
        return;
    };
    let (venue_id, venue_thread) = f.empty_venue().await;
    let thread = crate::database::local::agent_threads::create_thread(
        &f.pool,
        CreateAgentThreadInput {
            agent_kind: "perform_set".to_string(),
            subject_kind: Some("venue".into()),
            subject_id: Some(venue_id.clone()),
            venue_id: Some(venue_id.clone()),
            ..Default::default()
        },
        "owner",
    )
    .await
    .expect("create Perform thread")
    .id;
    f.open_session(&thread).await;

    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"
wash = luma.perform.add(preset("Wash"), name="Warm wash", at=(2, 1))
graph = color(brightness=curve(control("speed"), [[0, 0], [1, 1]]))
pulse = luma.perform.add(graph, name="Pulse", size=(1, 2))
fader = luma.perform.place("fader", label="Speeds", targets=[wash, pulse.control("speed")])
try:
    luma.perform.move(pulse, at=(2, 1))
    refused = None
except luma.PerformRefused as error:
    refused = str(error)
(wash.cell.at, [p.name for p in luma.perform.patterns], len(fader.targets), refused)
"#,
        )
        .await;
    expect_ok(&out, "the Perform cell");
    let repr = out.repr.as_deref().unwrap_or_default();
    assert!(
        repr.starts_with("((2, 1), ['Pulse', 'Warm wash'], 2, 'cells "),
        "{repr}"
    );
    assert!(repr.contains("overlap"), "{repr}");

    let mut access = crate::database::local::venue_access::VenueAccess::<
        crate::database::local::venue_access::Read,
    >::read(
        &f.pool,
        crate::database::local::venue_access::VenueResource::Venue(&venue_id),
    )
    .await
    .unwrap();
    let set = crate::services::perform_set::read(&mut access)
        .await
        .unwrap();
    drop(access);
    assert_eq!(set.patterns.len(), 2);
    let pulse = set.patterns.iter().find(|p| p.name == "Pulse").unwrap();
    let cell = set.layout.cells_of(&pulse.id).next().unwrap();
    assert_ne!(
        (cell.column, cell.row),
        (2, 1),
        "the refused move saved nothing"
    );

    let elsewhere = f
        .run_in_venue(&venue_thread, &venue_id, "luma.perform")
        .await;
    expect_ok(&elsewhere, "a venue thread");
    assert!(
        elsewhere
            .repr
            .as_deref()
            .is_some_and(|repr| repr.contains("patterns=2")),
        "the same set from the rig: {:?}",
        elsewhere.repr
    );
    f.service.shutdown_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_nudge_lands_where_a_placement_would() {
    let Some(f) = Fixture::new("venue nudge").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;
    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"
v = luma.venue
deck = v.place("deck", at=(2.0, 1.0))
tower = v.place("truss", on=deck, at=(0.2, -0.25), length=1.5, direction=(0, 0, 1), label="Totem L")
placed = v.nodes(label="Totem")[0].at
v.trim(tower, u=-0.3, v=0.25)
nudged = v.nodes(label="Totem")[0].at
head = v.fixture_library("rogue r2 spot")[0]
bar = v.place("truss", at=(0.0, 4.0), length=6.0, direction=(1, 0, 0), trim=4.0)
v.distribute(head, 1, on=bar, face=(0, 0, -1), mode=head.mode(18), label="solo")
v.trim(v.fixtures[-1].id, label="Solo Spot")
(tuple(round(c, 3) for c in placed), tuple(round(c, 3) for c in nudged),
 [x.label for x in v.fixtures])
"#,
        )
        .await;
    expect_ok(&out, "nudge");
    let repr = out.repr.clone().unwrap_or_default();
    assert_eq!(
        repr, "((2.2, 0.75), (1.7, 1.25), ['Solo Spot'])",
        "{}",
        out.stdout
    );
    f.service.shutdown_all();
}

/// Two verbs, one program, because they are two halves of the same sentence:
/// pick a head out of the library, hang a row of them, point one somewhere its
/// mount does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_library_names_a_head_and_an_aim_points_it() {
    let Some(f) = Fixture::new("venue library and aim").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;

    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            &r#"
# The library, searched the way a person says the name.
found = luma.venue.fixture_library("rogue r2 spot")
head = found[0]

# A tower, and a row of that head down its downstage face.
tower = luma.venue.place("truss", at=(-3.0, -2.0), length=3.0, direction=(0, 0, 1))
row = luma.venue.distribute(head, 4, on=tower, face=(0, 1, 0), mode=head.mode(18))
along = [f.along_m for f in row.fixtures]

# Point the whole row at one place in the room. Each head gets its own turn,
# solved from where that head actually hangs.
aimed = luma.venue.aim(row.fixtures, at=(0.0, 6.0, 0.0))
tree = luma.venue.describe(detail=True)
line = [l for l in tree.splitlines() if row.fixtures[0].id in l][0]

# The row comes back in face order, which is what indexing it means.
(head.path, head.moves, head.mode(18), row.ok, along == sorted(along),
 len(aimed) == 4, "beam=house" in line)
"#,
        )
        .await;
    expect_ok(&out, "library and aim");
    let repr = out.repr.clone().unwrap_or_default();
    assert!(
        repr.starts_with(&format!(
            "('{MOVER}', True, '{MOVER_MODE}', True, True, True, True)"
        )),
        "the library or the aim did not answer as asked: {repr}\n{}",
        out.stdout
    );

    f.service.shutdown_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_python_laser_clip_draws_beams_on_the_stage() {
    let Some(f) = Fixture::new("a python laser clip").await else {
        return;
    };
    crate::database::local::auth::arm_write_admission(&f.pool, Some("owner"))
        .await
        .unwrap();
    let rig = crate::database::local::agent_threads::create_thread(
        &f.pool,
        CreateAgentThreadInput {
            agent_kind: "venue_rig".to_string(),
            subject_kind: Some("venue".into()),
            subject_id: Some(f.venue_id.clone()),
            venue_id: Some(f.venue_id.clone()),
            ..Default::default()
        },
        "owner",
    )
    .await
    .expect("create venue thread")
    .id;
    f.open_session(&rig).await;
    let built = f
        .run_in_venue(
            &rig,
            &f.venue_id,
            r#"
v = luma.venue
v.haze(enabled=True, density=0.4)
projector = v.fixture_library("laser projector")[0]
tower = v.place("truss", at=(0.0, -2.0), length=2.0, direction=(0, 0, 1))
row = v.distribute(projector, 1, on=tower, face=(0, 1, 0), mode=projector.mode("ILDA"))
v.group("lasers", row.fixtures)
projector.path
"#,
        )
        .await;
    expect_ok(&built, "laser rig");
    assert_eq!(built.repr.as_deref(), Some("'builtin:laser-projector'"));
    let track = f.editable_thread().await;
    crate::database::local::agent_threads::append_messages(
        &f.pool,
        &track,
        AppendAgentThreadMessagesInput {
            operation_id: "laser-session".into(),
            expected_head_message_id: None,
            messages: vec![NewAgentThreadMessage {
                id: Some("laser-session".into()),
                role: "session".into(),
                parts: json!([{ "type": "text", "text": "Session opened." }]),
            }],
        },
        "owner",
    )
    .await
    .unwrap();
    let mut scope = f.scope();
    scope.score_id = Some(SCORE_ID.into());
    let out = run_python_cell_inner(
        &f.pool,
        &f.storage,
        &f.resources_root,
        &f.service,
        &f.live,
        track,
        r#"
import io
import matplotlib.image as image
edit = luma.track.edit()
fan = laser(count=5, size=1)
fan.expose(fan.output, "size", label="Size")
edit.add_clip(fan, name="Fan", seconds=(0, 4), selection="lasers")
def light(shot):
    pixels = image.imread(io.BytesIO(shot.read_bytes()))[..., :3]
    return int((pixels.max(axis=-1) > 0.95).sum())
v = luma.venue
lit, dark = light(v.render(edit=edit, t=1.0)), light(v.render(t=1.0))
(lit > dark + 100, lit, dark)
"#
        .into(),
        scope,
        Some("laser-session".into()),
        "owner",
        None,
        None,
        &|_| {},
    )
    .await
    .expect("run_python_cell");
    expect_ok(&out, "laser clip");
    let repr = out.repr.clone().unwrap_or_default();
    assert!(
        repr.starts_with("(True"),
        "the laser clip did not light the stage: {repr}\n{}",
        out.stdout
    );

    f.service.shutdown_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_extend_past_the_measured_gap_is_refused() {
    let Some(f) = Fixture::new("venue refusal").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;

    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            &r#"
a = luma.venue.place("truss", at=(-3.0, 0.0), length=2.0, label="A")
b = luma.venue.place("truss", at=(3.0, 0.0), length=2.0, label="B")
gap = luma.venue.reach(a, "end_b").gap_m
before = luma.venue.describe(detail=True)
try:
    luma.venue.extend(a, "end_b", gap + 1.0)
    refusal = None
except luma.VenueRefused as error:
    refusal = str(error)
(gap, refusal, luma.venue.describe(detail=True) == before)
"#,
        )
        .await;
    expect_ok(&out, "refused extend");
    let repr = out.repr.clone().unwrap_or_default();
    assert!(
        repr.starts_with("(4.0, '5.00 m is longer than the 4.00 m gap"),
        "the refusal did not measure the room: {repr}"
    );
    assert!(
        repr.ends_with("True)"),
        "a refused extend changed the rig: {repr}"
    );

    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            "bridge = luma.venue.extend(a, \"end_b\")\n\
             open_ends = {f'{d.node}.{d.socket}' for d in luma.venue.dangling()}\n\
             (bridge.parent_id == a.id, f'{a.id}.end_b' in open_ends, \
              f'{b.id}.end_a' in open_ends, 'satisfied' in bridge.describe())",
        )
        .await;
    expect_ok(&out, "bridging extend");
    assert_eq!(
        out.repr.as_deref(),
        Some("(True, False, False, True)"),
        "{}",
        out.stdout
    );

    f.service.shutdown_all();
}

#[tokio::test]
async fn venue_summary_and_standard_speaker_hang_are_spatially_consistent() {
    let Some(f) = Fixture::new("venue spatial summary").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;
    let out = f.run_in_venue(&thread, &venue_id, r#"
v = luma.venue
hang = v.hanging_speaker_array(count=4, at=(-7, -2), trim=5, label="left_pa")
boxes = v.nodes(label="left_pa_*")
assert len(boxes) == 4
assert all(abs(n.at[0] + 7) < 0.001 and abs(n.at[1] + 2) < 0.001 for n in boxes)
ordered = sorted(boxes, key=lambda n: n.z)
assert all(b.z - b.size[2]/2 >= a.z + a.size[2]/2 for a,b in zip(ordered, ordered[1:]))
assert abs(ordered[0].z - ordered[0].size[2]/2 - 5) < 0.001
for row in range(7):
    v.place("truss", at=(0, row * 6), length=10, trim=8, label=f"lighting_row_{row}")
summary = v.describe()
assert len(summary) < 8000
assert all(f"lighting_row_{i}" in summary for i in range(7))
assert [summary.index(f"lighting_row_{i}") for i in range(7)] == sorted(summary.index(f"lighting_row_{i}") for i in range(7))
print("speaker clearances and seven spatial rows verified")
"#).await;
    expect_ok(&out, "spatial summary and speaker helper");
    assert!(out
        .stdout
        .contains("speaker clearances and seven spatial rows verified"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn venue_groups_are_authored_atomically_and_highlight_names_are_checked() {
    let Some(f) = Fixture::new("venue named groups").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;
    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"
import numpy as np
from PIL import Image
from luma_exec.host_errors import LumaHostCallError
v = luma.venue
assert len(v.groups()) == 0
head = v.fixture_library('rogue r2 spot')[0]
tower = v.place('truss', at=(-2, -2), length=3, direction=(0,0,1))
row = v.distribute(head, 2, on=tower, face=(0,1,0), mode=head.mode(18))
assert row.ok and len(row.fixtures) == 2
assert len(v.groups()) == 0, 'placement silently authored groups'
back = v.group('Back Movers', row)
assert back.name == 'back_movers' and len(back.fixtures) == 2
assert all(len(f.heads) == f.head_count for f in back.fixtures)
try:
    v.group('back-movers', [])
    raise AssertionError('duplicate canonical name accepted')
except LumaHostCallError as error:
    assert 'already' in str(error)
try:
    v.group('back_movers', [row.fixtures[0], 'missing-fixture'], replace=True)
    raise AssertionError('bad member accepted')
except LumaHostCallError:
    pass
assert len(v.groups()['back_movers'].fixtures) == 2, 'failed replacement changed members'
back = v.group('back_movers', [back.fixtures[0], back.fixtures[0]], replace=True)
assert back.id == v.groups()['back_movers'].id and len(back.fixtures) == 1
empty = v.group('empty', [])
try:
    v.render(highlight='back_mvoers | empty', width=320, height=180)
    raise AssertionError('unknown highlight rendered silently')
except LumaHostCallError as error:
    assert 'back_mvoers' in str(error) and 'back_movers' in str(error)
def frame(name):
    return np.array(Image.open(v.render(highlight=name, house=0, width=320, height=180).path))
assert np.any(frame(empty.name) != frame(back.name)), 'selected collection did not light the render'
before = back.fixture_ids
suggested = v.generate_groups()
assert len(suggested) > 2 and suggested['back_movers'].fixture_ids == before
assert v.generate_groups().names() == suggested.names(), 'generation duplicated saved collections'
'groups and highlights verified'
"#,
        )
        .await;
    expect_ok(
        &out,
        "author groups and identify them through public render",
    );
    assert_eq!(
        out.repr.as_deref(),
        Some("'groups and highlights verified'")
    );
    f.service.shutdown_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn venue_parameter_edits_refuse_unsupported_keys_atomically() {
    let Some(f) = Fixture::new("venue parameter validation").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;
    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"
from luma_exec.host_errors import VenueRefused
v = luma.venue
run = v.place('truss', at=(0, 0), length=4, direction=(1, 0, 0), label='original')
before = v.describe(detail=True)
for key in ['universe', 'address', 'dmx_address', 'count']:
    try:
        v.trim(run, yaw=90, label='must not persist', **{key: 7})
        raise AssertionError('unsupported parameter accepted: ' + key)
    except VenueRefused as error:
        assert key in str(error) and 'available:' in str(error), str(error)
    assert v.describe(detail=True) == before, 'refusal partially applied geometry or label'
v.trim(run, span=6, label='longer')
assert 'longer' in v.describe()
assert v.extent().size[0] > 5.9
draft = v.draft()
piece = draft.place('truss', at=(0, 0), length=4, direction=(1, 0, 0))
before_draft = draft.describe()
try:
    draft.trim(piece, yaw=90, dmx_address=20)
    raise AssertionError('draft accepted unknown parameter')
except VenueRefused as error:
    assert 'dmx_address' in str(error)
assert draft.describe() == before_draft, 'failed draft edit changed graph'
assert draft.extent.size[0] > 3.9 and draft.extent.size[1] < 0.4
draft.trim(piece, yaw=90)
assert draft.extent.size[1] > 3.9 and draft.extent.size[0] < 0.4, draft.extent
'parameter edits verified'
"#,
        )
        .await;
    expect_ok(&out, "validate live and draft geometry parameters");
    assert_eq!(out.repr.as_deref(), Some("'parameter edits verified'"));
    f.service.shutdown_all();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn venue_alias_refreshes_between_cells_without_mutating_extracted_snapshots() {
    let Some(f) = Fixture::new("venue live facade").await else {
        return;
    };
    let (venue_id, thread) = f.empty_venue().await;
    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"
v = luma.venue
fx = v.fixtures
assert len(fx) == 0
head = v.fixture_library('rogue r2 spot')[0]
tower = v.place('truss', at=(0,0), length=3, direction=(0,0,1))
row = v.distribute(head, 2, on=tower, face=(0,1,0), mode=head.mode(18))
assert row.ok
"#,
        )
        .await;
    expect_ok(&out, "hold venue alias and place fixtures");
    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"
(v is luma.venue, len(v.fixtures), len(luma.venue.fixtures), len(fx))
"#,
        )
        .await;
    expect_ok(&out, "read venue alias in next cell");
    assert_eq!(out.repr.as_deref(), Some("(True, 2, 2, 0)"));
    f.service.shutdown_all();
}

async fn seed_venue(pool: &sqlx::SqlitePool, venue_id: &str, name: &str) -> String {
    let root = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO venues (id, uid, name) VALUES (?, 'owner', ?)")
        .bind(venue_id)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO venue_nodes (id, venue_id, kind) VALUES (?, ?, 'venue')")
        .bind(&root)
        .bind(venue_id)
        .execute(pool)
        .await
        .unwrap();
    root
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_track_thread_reads_the_users_other_scores_and_only_theirs() {
    use crate::database::local::scores::rows;
    let Some(f) = Fixture::new("other scores").await else {
        return;
    };
    let thread = f.editable_thread().await;
    crate::database::local::agent_threads::append_messages(
        &f.pool,
        &thread,
        AppendAgentThreadMessagesInput {
            operation_id: session_turn(&thread),
            expected_head_message_id: None,
            messages: vec![NewAgentThreadMessage {
                id: Some(session_turn(&thread)),
                role: "session".into(),
                parts: json!([{ "type": "text", "text": "Session opened." }]),
            }],
        },
        "owner",
    )
    .await
    .expect("open the thread's session");
    let clip = |name: &str, start: f64| {
        json!({
            "name": name, "start": start, "duration": 1.0, "seed": 1,
            "selection": {"all": true}, "blend_mode": "add",
            "graph": {"version": 3, "nodes": {"color1": {"kind": "color"}}},
        })
    };
    // A clip id names one row in the library, so each score gets its own.
    let score = || {
        let clips: serde_json::Map<String, serde_json::Value> = [
            clip("Snare 1.2", 1.0),
            clip("Snare 2.2", 5.0),
            clip("Floor", 0.0),
        ]
        .into_iter()
        .map(|clip| (uuid::Uuid::new_v4().to_string(), clip))
        .collect();
        serde_json::from_value::<luma_patterns::Score>(json!({ "clips": clips })).unwrap()
    };
    let mut connection = f.pool.acquire().await.unwrap();
    for (id, owner, name) in [
        ("mine", "owner", "Fantastic"),
        ("theirs", "someone-else", "Secret"),
    ] {
        sqlx::query(
            "INSERT INTO scores (id, uid, track_id, venue_id, name) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(owner)
        .bind(TRACK_ID)
        .bind(&f.venue_id)
        .bind(name)
        .execute(&mut *connection)
        .await
        .unwrap();
        rows::save_score(&mut connection, id, &score())
            .await
            .unwrap();
    }
    drop(connection);

    let mut scope = f.scope();
    scope.score_id = Some(SCORE_ID.into());
    let out = f
        .run_scoped(
            &thread,
            r#"
from luma_exec.host_errors import LumaHostCallError
found = luma.scores.find(track=luma.track.id)
assert [s.name for s in found] == ["Fantastic"], repr(found)
assert [s.name for s in luma.scores.find("fantas")] == ["Fantastic"]
assert len(luma.scores.find("no such show")) == 0
ref = luma.scores.open(found[0])
assert ref.same_track and len(ref.clips) == 3
looks = ref.looks()
assert "Snare: 2x color add, 1 beats, on all" in looks, looks
assert "all: the whole rig: Floor 1x, Snare 2x" in ref.roles(), ref.roles()
assert ref.look("Snare").at == ("1.2.1", "1.3.1"), ref.look("Snare").at
assert ref.venue.name and isinstance(ref.venue.describe(), str)
# A reference renders through its own hosts, on its own track's bars.
window = ref.window(bars=(1, 3))
assert window.at == ("1.1.1", "3.1.1"), window.at
assert window.output.values.shape[1] > 0
strip = window.filmstrip(frames=2, width=160, height=90)
assert [ax.get_title() for ax in strip.axes] == ["1.1.1", "2.1.1"], strip.axes
for write in ("venue.place", "track.score_apply"):
    try:
        ref._call(write, {})
        raise AssertionError(f"a reference answered {write}")
    except LumaHostCallError as error:
        assert "read-only" in str(error), str(error)
try:
    luma.track._call("track.scores_read", {"score": "theirs", "method": "venue.describe", "payload": {}})
    raise AssertionError("another person's score was read")
except LumaHostCallError as error:
    assert "only your own" in str(error), str(error)
try:
    luma.scores.open("theirs")
    raise AssertionError("another person's score opened")
except LumaHostCallError as error:
    assert "only your own" in str(error), str(error)
print("other scores passed")
"#,
            scope,
            Some(session_turn(&thread)),
            &|_| {},
        )
        .await;
    expect_ok(&out, "other scores");
    assert!(out.stdout.contains("other scores passed"), "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_agent_changes_and_is_refused_is_counted_as_the_agents() {
    use crate::usage::{Event, Usage};

    let Some(mut f) = Fixture::new("usage").await else {
        return;
    };
    let (usage, mut taken) = Usage::kept();
    f.live.usage = usage;
    let (venue_id, thread) = f.empty_venue().await;
    let out = f
        .run_in_venue(
            &thread,
            &venue_id,
            r#"a = luma.venue.place("truss", at=(0.0, 0.0), length=2.0)"#,
        )
        .await;
    expect_ok(&out, "place a truss");
    let counted = taken();
    let names: Vec<_> = counted.iter().map(Event::name).collect();
    assert_eq!(names, ["edited", "cell_finished"]);
    assert!(format!("{counted:?}").contains("\"agent\""), "{counted:?}");

    let out = f
        .run_in_venue(&thread, &venue_id, r#"luma.venue.trim(a, universe=7)"#)
        .await;
    assert_ne!(out.status, "ok", "{out:?}");
    let names: Vec<_> = taken().iter().map(Event::name).collect();
    assert_eq!(names, ["command_failed", "cell_finished"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_model_standing_on_its_origin_is_measured_from_its_foot() {
    use luma_scene::mesh::{box_mesh, export::glb, Material};
    let Some(f) = Fixture::new("GLB dimensions").await else {
        return;
    };
    let (venue, thread) = f.empty_venue().await;
    let mut mesh = box_mesh(glam::vec3(4., 2., 1.));
    for v in std::sync::Arc::make_mut(&mut mesh.vertices) {
        v.position[1] += 1.;
    }
    let path = f._dir.path().join("booth.glb");
    std::fs::write(&path, glb(&mesh, &Material::default())).unwrap();
    let out = f
        .run_in_venue(
            &thread,
            &venue,
            &format!(
                "luma.venue.import_glb({}, at=(2,3,1), yaw=90, label='Booth')",
                json!(path)
            ),
        )
        .await;
    expect_ok(&out, "import a booth");
    let out = f
        .run_in_venue(
            &thread,
            &venue,
            r#"
from math import dist
v = luma.venue
saved, = [p for p in v.pieces if p.label == 'Booth']
live, = v.nodes(label='Booth')
for p in (saved,live):
    assert dist(p.origin,(2,3,1)) < 1e-8
    assert dist(p.at,(2,3)) < 1e-8 and abs(p.z-2) < 1e-8, p
    assert dist(p.size,(1,4,2)) < 1e-8
assert dist(v.extent(live).max,(2.5,5,3)) < 1e-8
"#,
        )
        .await;
    expect_ok(&out, "measure the booth on the next cell");
    f.service.shutdown_all();
}
