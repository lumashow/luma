//! `luma.songs()`, `luma.import_song()`, `luma.open_song()` and
//! `luma.open_perform()`: how a chat gets a request to the place it belongs.
//!
//! A chat works on one thing: a venue's rig, its Perform set, or one song's
//! score. Asked for another of them, it neither does the work nor sends the
//! person away to ask again. It finds or imports the song here, and hands
//! the request over with an [`Event::AgentHandoff`]: the host shows that
//! place and gives its chat the request as its next message.
//!
//! So the venue's chat never edits a score, and a thread's scope stays what
//! its route says. The only writes here are a song added to the library and
//! a score made for it.

use std::collections::HashMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::runtime::Handle;

use crate::agent_execution::cell_host::{call_limit, decode, supervise};
use crate::agent_execution::worker_process::{HostCallContext, HostCallError, HostCallHandler};
use crate::database::local::scores as scores_db;
use crate::database::local::tracks as tracks_db;
use crate::database::local::venue_access::{AuthorizedVenue, Read, VenueAccess, VenueResource};
use crate::events::{Event, Events, Handoff, HandoffPlace};
use crate::models::agent_threads::{AgentThread, ThreadRoute};
use crate::models::background::step_doing;
use crate::models::tracks::TrackBrowserRow;
use crate::preprocessing::worker_environment::WorkerEnvironment;
use crate::preprocessing::{failures, listening, AnalysisTaskGroup};
use crate::services::catalog;
use crate::services::tracks::{ImportRequest, Importer};
use crate::storage::StorageRoot;
use crate::sync::triggers::TurnAttribution;
use crate::usage::Usage;

/// The longest one `library.song` call waits for analysis. Short of
/// [`crate::agent_execution::cell_host::MAX_HOST_CALL_DURATION`], so a wait
/// ends by answering and never by timing out; Python asks again.
const LONGEST_WAIT: Duration = Duration::from_secs(20);
const ANALYSIS_POLL: Duration = Duration::from_millis(500);

/// What importing a song needs beyond the database: the same handles the
/// library's own import command uses.
#[derive(Clone)]
pub struct ImportHandles {
    pub(crate) workers: WorkerEnvironment,
    pub(crate) events: Events,
    pub(crate) tasks: AnalysisTaskGroup,
    pub(crate) usage: Usage,
}

/// Where the calling chat is. A hand-off goes somewhere else, and only a
/// chat a person is in may move them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Here {
    Venue,
    Perform,
    /// One song's score, by id.
    Score(String),
    /// A subagent's thread. It works for the chat that delegated to it, and
    /// nobody is looking at it.
    Delegated,
}

impl Here {
    /// The venue a thread's chat belongs to and where in it the chat is, or
    /// `None` for a thread with no venue, which has no library to offer.
    pub(crate) fn of(thread: &AgentThread) -> Result<Option<(String, Self)>, String> {
        let (venue_id, here) = match thread.route()? {
            ThreadRoute::Unbound => return Ok(None),
            ThreadRoute::Venue { venue_id } => (venue_id, Self::Venue),
            ThreadRoute::Perform { venue_id } => (venue_id, Self::Perform),
            ThreadRoute::Track {
                venue_id, score_id, ..
            } => (venue_id, Self::Score(score_id.to_owned())),
        };
        let here = if thread.parent_thread_id.is_some() {
            Self::Delegated
        } else {
            here
        };
        Ok(Some((venue_id.to_owned(), here)))
    }
}

/// How far a song's analysis is. Bars, stems and features are what a song's
/// chat listens with, so a show is not started on a song before `Ready`. A
/// song analysed before and running again is `Ready`: it keeps what it had.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Analysis {
    Ready,
    /// Queued or running; `doing` says what runs now, and is empty while the
    /// song waits its turn.
    Analysing {
        doing: Vec<String>,
    },
    /// It ran and these steps failed. The rest is there to read.
    Incomplete {
        failed: Vec<String>,
    },
    /// Never analysed, and nothing is queued.
    Missing,
}

impl Analysis {
    /// `running` is the steps in flight on a song not heard yet
    /// ([`listening::unheard`]), `None` when no batch holds it or it has been;
    /// `failed` is its steps held back after a failure.
    pub(crate) fn of(running: Option<&[&str]>, has_grid: bool, failed: &[String]) -> Self {
        match running {
            Some(running) => Self::Analysing {
                doing: running.iter().map(|step| step_doing(step)).collect(),
            },
            None if !failed.is_empty() => Self::Incomplete {
                failed: failed.to_vec(),
            },
            None if has_grid => Self::Ready,
            None => Self::Missing,
        }
    }

    /// Whether waiting longer can change it. A song that is missing its
    /// analysis with none queued gets none by being waited for.
    fn settled(&self) -> bool {
        !matches!(self, Self::Analysing { .. })
    }
}

#[derive(Serialize)]
struct Song {
    id: String,
    title: String,
    artist: Option<String>,
    duration_s: Option<f64>,
    bpm: Option<f64>,
    /// The score `open_song` would open: the newest one on this venue the
    /// reader may edit. `None` when it would make one.
    score: Option<SongScore>,
    analysis: Analysis,
}

#[derive(Serialize)]
struct SongScore {
    id: String,
    name: Option<String>,
    clips: i64,
}

#[derive(Deserialize)]
struct SongRequest {
    id: String,
    /// Seconds to wait for analysis to settle before answering.
    #[serde(default)]
    wait_s: f64,
}

#[derive(Deserialize)]
struct ImportSong {
    path: String,
}

#[derive(Deserialize)]
struct OpenSong {
    id: String,
    #[serde(default)]
    brief: Option<String>,
}

#[derive(Deserialize)]
struct OpenPerform {
    #[serde(default)]
    brief: Option<String>,
}

/// Construct only from host-resolved scope.
pub struct LibraryHost {
    runtime: Handle,
    pool: SqlitePool,
    storage: StorageRoot,
    import: ImportHandles,
    principal: String,
    venue_id: String,
    here: Here,
    attribution: TurnAttribution,
}

impl LibraryHost {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        runtime: Handle,
        pool: SqlitePool,
        storage: StorageRoot,
        import: ImportHandles,
        principal: String,
        venue_id: String,
        here: Here,
        attribution: TurnAttribution,
    ) -> Self {
        Self {
            runtime,
            pool,
            storage,
            import,
            principal,
            venue_id,
            here,
            attribution,
        }
    }

    pub(crate) async fn call(&self, method: &str, payload: Value) -> Result<Value, HostCallError> {
        match method {
            "library.songs" => Ok(json!({ "songs": self.songs().await? })),
            "library.song" => self.song(decode(payload)?).await,
            "library.import" => self.import(decode(payload)?).await,
            "library.open_song" => self.open_song(decode(payload)?).await,
            "library.open_perform" => self.open_perform(decode(payload)?),
            _ => Err(HostCallError::new(
                "unknown_method",
                format!("unknown library host method {method:?}"),
            )),
        }
    }

    /// The library, newest first, each song with its score on this venue.
    async fn songs(&self) -> Result<Vec<Song>, HostCallError> {
        let mut access =
            VenueAccess::<Read>::read(&self.pool, VenueResource::Venue(&self.venue_id))
                .await
                .map_err(internal)?;
        let rows = tracks_db::list_tracks_enriched_for_connection(
            access.connection(),
            Some(&self.venue_id),
        )
        .await
        .map_err(internal)?;
        let mut scores = HashMap::new();
        for row in rows.iter().filter(|row| row.is_in_venue) {
            let editable = scores_db::list_scores_for_track(&mut access, &row.id)
                .await
                .map_err(internal)?
                .into_iter()
                .find(|score| score.editable);
            if let Some(score) = editable {
                scores.insert(
                    row.id.clone(),
                    SongScore {
                        id: score.id,
                        name: score.name,
                        clips: score.annotation_count,
                    },
                );
            }
        }
        drop(access);

        let activity = self.import.tasks.activity().snapshot();
        let in_flight: Vec<&str> = activity
            .tracks
            .iter()
            .map(|track| track.track_id.as_str())
            .collect();
        let unheard = listening::unheard(&self.pool, &in_flight)
            .await
            .map_err(internal)?;
        let mut failed: HashMap<String, Vec<String>> = HashMap::new();
        for step in failures::all_held_back(&self.pool)
            .await
            .map_err(internal)?
        {
            failed
                .entry(step.track_id)
                .or_default()
                .push(step.preprocessor);
        }
        Ok(rows
            .into_iter()
            .map(|row| {
                let running = activity
                    .tracks
                    .iter()
                    .find(|track| track.track_id == row.id && unheard.contains(&row.id))
                    .map(|track| track.running.as_slice());
                let analysis = Analysis::of(
                    running,
                    row.bpm.is_some(),
                    failed.get(&row.id).map_or(&[], Vec::as_slice),
                );
                Song {
                    score: scores.remove(&row.id),
                    title: title(&row),
                    id: row.id,
                    artist: row.artist,
                    duration_s: row.duration_seconds,
                    bpm: row.bpm,
                    analysis,
                }
            })
            .collect())
    }

    async fn described(&self, track_id: &str) -> Result<Song, HostCallError> {
        self.songs()
            .await?
            .into_iter()
            .find(|song| song.id == track_id)
            .ok_or_else(|| {
                HostCallError::new(
                    "not_found",
                    format!("no song {track_id:?} in the library; luma.songs() lists them"),
                )
            })
    }

    async fn analysis(&self, track_id: &str) -> Result<Analysis, HostCallError> {
        let activity = self.import.tasks.activity().snapshot();
        if let Some(track) = activity
            .tracks
            .iter()
            .find(|track| track.track_id == track_id)
        {
            let unheard = listening::unheard(&self.pool, &[track_id])
                .await
                .map_err(internal)?;
            if !unheard.is_empty() {
                return Ok(Analysis::of(Some(&track.running), false, &[]));
            }
        }
        let failed: Vec<String> = failures::held_back(&self.pool, track_id)
            .await
            .map_err(internal)?
            .into_keys()
            .collect();
        let has_grid: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM track_beats WHERE track_id = ?)")
                .bind(track_id)
                .fetch_one(&self.pool)
                .await
                .map_err(|error| internal(format!("read the song's analysis: {error}")))?;
        Ok(Analysis::of(None, has_grid, &failed))
    }

    /// One song as it stands, after waiting up to `wait_s` for its analysis
    /// to settle. `waited_s` is how long this call waited, so the caller can
    /// keep its own budget without a clock.
    async fn song(&self, request: SongRequest) -> Result<Value, HostCallError> {
        let wait = Duration::try_from_secs_f64(request.wait_s)
            .unwrap_or_default()
            .min(LONGEST_WAIT);
        let mut waited = Duration::ZERO;
        while waited < wait && !self.analysis(&request.id).await?.settled() {
            tokio::time::sleep(ANALYSIS_POLL).await;
            waited += ANALYSIS_POLL;
        }
        Ok(json!({
            "song": self.described(&request.id).await?,
            "waited_s": waited.as_secs_f64(),
        }))
    }

    /// Add one audio file to the library, as dropping it on the song list
    /// does. It answers once the song is in the library; analysis runs on
    /// behind it.
    async fn import(&self, request: ImportSong) -> Result<Value, HostCallError> {
        let path = local_path(&request.path);
        let importer = Importer {
            pool: &self.pool,
            storage: &self.storage,
            workers: &self.import.workers,
            events: &self.import.events,
            tasks: &self.import.tasks,
            usage: &self.import.usage,
        };
        let imported = importer
            .import(
                self.principal.clone(),
                "file",
                vec![Ok(ImportRequest::File(path.clone()))],
            )
            .await
            .map_err(internal)?;
        if let Some(failure) = imported.failures.first() {
            return Err(refused(format!(
                "{path} was not imported: {}",
                failure.reason.sentence()
            )));
        }
        let track = imported
            .tracks
            .first()
            .ok_or_else(|| internal(format!("{path} was imported but is not in the library")))?;
        Ok(json!({ "song": self.described(&track.id).await? }))
    }

    /// Open the song's score on this venue, making one when it has none the
    /// reader may edit, and hand `brief` to its chat.
    async fn open_song(&self, request: OpenSong) -> Result<Value, HostCallError> {
        self.may_hand_off()?;
        let song = self.described(&request.id).await?;
        let (score_id, created) = match &song.score {
            Some(score) => (score.id.clone(), false),
            None => {
                let score = catalog::create_score(
                    &self.pool,
                    &song.id,
                    &self.venue_id,
                    None,
                    self.attribution.get(),
                )
                .await
                .map_err(internal)?;
                (score.id, true)
            }
        };
        if self.here == Here::Score(score_id.clone()) {
            return Err(refused(format!(
                "this chat is already on {:?}: work on it here with luma.track",
                song.title
            )));
        }
        let handed = self.hand_off(
            HandoffPlace::Song {
                track_id: song.id.clone(),
                score_id: score_id.clone(),
            },
            request.brief,
        );
        Ok(json!({
            "song": song,
            "score_id": score_id,
            "created": created,
            "handed": handed,
        }))
    }

    fn open_perform(&self, request: OpenPerform) -> Result<Value, HostCallError> {
        self.may_hand_off()?;
        if self.here == Here::Perform {
            return Err(refused(
                "this chat is already the Perform tab's: work on the set here with luma.perform",
            ));
        }
        let handed = self.hand_off(HandoffPlace::Perform, request.brief);
        Ok(json!({ "handed": handed }))
    }

    fn may_hand_off(&self) -> Result<(), HostCallError> {
        if self.here == Here::Delegated {
            return Err(refused(
                "a subagent cannot take the person somewhere else: report what you found, and the chat that delegated to you decides",
            ));
        }
        Ok(())
    }

    /// Whether a brief went with it.
    fn hand_off(&self, place: HandoffPlace, brief: Option<String>) -> bool {
        let brief = brief
            .map(|brief| brief.trim().to_owned())
            .filter(|brief| !brief.is_empty());
        let handed = brief.is_some();
        self.import.events.emit(Event::AgentHandoff(Handoff {
            venue_id: self.venue_id.clone(),
            place,
            brief,
        }));
        handed
    }
}

/// The calls that write. Each runs to its answer once begun, so a Stop lands
/// before an import or a hand-off or after it, never halfway through.
const WRITES: [&str; 3] = [
    "library.import",
    "library.open_song",
    "library.open_perform",
];

impl HostCallHandler for LibraryHost {
    fn handle(
        &self,
        method: &str,
        payload: Value,
        context: &HostCallContext,
    ) -> Result<Value, HostCallError> {
        context.check()?;
        if WRITES.contains(&method) {
            context.begin_irreversible()?;
            return self.runtime.block_on(self.call(method, payload));
        }
        let limit = call_limit(context)?;
        self.runtime
            .block_on(supervise(self.call(method, payload), context, limit))
    }
}

fn title(row: &TrackBrowserRow) -> String {
    row.title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            std::path::Path::new(&row.file_path)
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("Untitled")
                .to_owned()
        })
}

/// A path as a person pastes it: maybe quoted, maybe from their home.
fn local_path(path: &str) -> String {
    let path = path.trim().trim_matches(|c| c == '"' || c == '\'');
    match (path.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
        _ => path.to_owned(),
    }
}

fn refused(message: impl Into<String>) -> HostCallError {
    HostCallError::new("refused", message)
}

fn internal(message: impl std::fmt::Display) -> HostCallError {
    HostCallError::new("internal", message.to_string())
}

#[cfg(test)]
mod tests;
