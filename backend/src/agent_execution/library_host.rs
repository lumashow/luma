//! `luma.tracks()`, `luma.import_track()` and `luma.go()`: the library, and
//! how the agent takes the person to another page.
//!
//! A turn works on the page its message was sent from: the rig, the Perform
//! set or one track's score. Asked for work on another page, the agent neither
//! does it here nor sends the person away to ask again. It finds or imports
//! the track, and goes there with an [`Event::AgentHandoff`]: the host shows
//! that page and sends the request from there once this turn has ended.
//!
//! The only writes here are a track added to the library and a score made for
//! it.

use std::collections::HashMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::runtime::Handle;

use crate::agent::Page;
use crate::agent_execution::cell_host::{call_limit, decode, supervise};
use crate::agent_execution::worker_process::{HostCallContext, HostCallError, HostCallHandler};
use crate::database::local::scores as scores_db;
use crate::database::local::tracks as tracks_db;
use crate::database::local::venue_access::{AuthorizedVenue, Read, VenueAccess, VenueResource};
use crate::events::{Event, Events, Handoff};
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

/// The longest one `library.track` call waits for analysis. Short of
/// [`crate::agent_execution::cell_host::MAX_HOST_CALL_DURATION`], so a wait
/// ends by answering and never by timing out; Python asks again.
const LONGEST_WAIT: Duration = Duration::from_secs(20);
const ANALYSIS_POLL: Duration = Duration::from_millis(500);

/// What importing a track needs beyond the database: the same handles the
/// library's own import command uses.
#[derive(Clone)]
pub struct ImportHandles {
    pub(crate) workers: WorkerEnvironment,
    pub(crate) events: Events,
    pub(crate) tasks: AnalysisTaskGroup,
    pub(crate) usage: Usage,
}

/// Where the calling turn is. Only a turn a person is in may move them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Here {
    On(Page),
    /// A subagent's thread. It works for the turn that delegated to it, and
    /// nobody is looking at it.
    Delegated,
}

impl Here {
    /// The venue a thread's turn is in and the page it is on, or `None` for
    /// a thread with no venue, which has no library to offer. `sent_from` is
    /// the page the turn's prompt names; without one the route says.
    pub(crate) fn of(
        thread: &AgentThread,
        sent_from: Option<Page>,
    ) -> Result<Option<(String, Self)>, String> {
        let (venue_id, page) = match thread.route()? {
            ThreadRoute::Unbound => return Ok(None),
            ThreadRoute::Venue { venue_id } => (venue_id, Page::Rig),
            ThreadRoute::Perform { venue_id } => (venue_id, Page::Live),
            ThreadRoute::Track {
                venue_id,
                track_id,
                score_id,
            } => (
                venue_id,
                Page::Score {
                    track_id: track_id.to_owned(),
                    score_id: score_id.to_owned(),
                },
            ),
        };
        let here = if thread.parent_thread_id.is_some() {
            Self::Delegated
        } else {
            Self::On(sent_from.unwrap_or(page))
        };
        Ok(Some((venue_id.to_owned(), here)))
    }
}

/// How far a track's analysis is. Bars, stems and features are what a track's
/// chat listens with, so a show is not started on a track before `Ready`. A
/// track analysed before and running again is `Ready`: it keeps what it had.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Analysis {
    Ready,
    /// Queued or running; `doing` says what runs now, and is empty while the
    /// track waits its turn.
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
    /// `running` is the steps in flight on a track not heard yet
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

    /// Whether waiting longer can change it. A track that is missing its
    /// analysis with none queued gets none by being waited for.
    fn settled(&self) -> bool {
        !matches!(self, Self::Analysing { .. })
    }
}

#[derive(Serialize)]
struct Track {
    id: String,
    title: String,
    artist: Option<String>,
    duration_s: Option<f64>,
    bpm: Option<f64>,
    /// The score `go` would open: the newest one on this venue the
    /// reader may edit. `None` when it would make one.
    score: Option<TrackScore>,
    analysis: Analysis,
}

#[derive(Serialize)]
struct TrackScore {
    id: String,
    name: Option<String>,
    clips: i64,
}

#[derive(Deserialize)]
struct TrackRequest {
    id: String,
    /// Seconds to wait for analysis to settle before answering.
    #[serde(default)]
    wait_s: f64,
}

#[derive(Deserialize)]
struct ImportTrack {
    path: String,
}

#[derive(Deserialize)]
struct Go {
    to: Destination,
    #[serde(default)]
    brief: Option<String>,
}

/// A page as Python names it: a track by its id, since its score may not exist
/// yet.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Destination {
    Tracks,
    Track { id: String },
    Rig,
    Live,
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
            "library.tracks" => Ok(json!({ "tracks": self.tracks().await? })),
            "library.track" => self.track(decode(payload)?).await,
            "library.import" => self.import(decode(payload)?).await,
            "library.go" => self.go(decode(payload)?).await,
            _ => Err(HostCallError::new(
                "unknown_method",
                format!("unknown library host method {method:?}"),
            )),
        }
    }

    /// The library, newest first, each track with its score on this venue.
    async fn tracks(&self) -> Result<Vec<Track>, HostCallError> {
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
                    TrackScore {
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
                Track {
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

    async fn described(&self, track_id: &str) -> Result<Track, HostCallError> {
        self.tracks()
            .await?
            .into_iter()
            .find(|track| track.id == track_id)
            .ok_or_else(|| {
                HostCallError::new(
                    "not_found",
                    format!("no track {track_id:?} in the library; luma.tracks() lists them"),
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
                .map_err(|error| internal(format!("read the track's analysis: {error}")))?;
        Ok(Analysis::of(None, has_grid, &failed))
    }

    /// One track as it stands, after waiting up to `wait_s` for its analysis
    /// to settle. `waited_s` is how long this call waited, so the caller can
    /// keep its own budget without a clock.
    async fn track(&self, request: TrackRequest) -> Result<Value, HostCallError> {
        let wait = Duration::try_from_secs_f64(request.wait_s)
            .unwrap_or_default()
            .min(LONGEST_WAIT);
        let mut waited = Duration::ZERO;
        while waited < wait && !self.analysis(&request.id).await?.settled() {
            tokio::time::sleep(ANALYSIS_POLL).await;
            waited += ANALYSIS_POLL;
        }
        Ok(json!({
            "track": self.described(&request.id).await?,
            "waited_s": waited.as_secs_f64(),
        }))
    }

    /// Add one audio file to the library, as dropping it on the track list
    /// does. It answers once the track is in the library; analysis runs on
    /// behind it.
    async fn import(&self, request: ImportTrack) -> Result<Value, HostCallError> {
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
        Ok(json!({ "track": self.described(&track.id).await? }))
    }

    /// Take the person to a page, making a track's score on this venue when
    /// it has none the reader may edit, and send `brief` from there.
    async fn go(&self, request: Go) -> Result<Value, HostCallError> {
        if self.here == Here::Delegated {
            return Err(refused(
                "a subagent cannot take the person somewhere else: report what you found, and the turn that delegated to you decides",
            ));
        }
        let (page, track, created) = match request.to {
            Destination::Tracks => (Page::Songs, None, false),
            Destination::Rig => (Page::Rig, None, false),
            Destination::Live => (Page::Live, None, false),
            Destination::Track { id } => {
                let track = self.described(&id).await?;
                let (score_id, created) = match &track.score {
                    Some(score) => (score.id.clone(), false),
                    None => {
                        let score = catalog::create_score(
                            &self.pool,
                            &track.id,
                            &self.venue_id,
                            None,
                            self.attribution.get(),
                        )
                        .await
                        .map_err(internal)?;
                        (score.id, true)
                    }
                };
                let page = Page::Score {
                    track_id: track.id.clone(),
                    score_id,
                };
                (page, Some(track), created)
            }
        };
        let brief = request
            .brief
            .map(|brief| brief.trim().to_owned())
            .filter(|brief| !brief.is_empty());
        if brief.is_some() && self.here == Here::On(page.clone()) {
            return Err(refused(format!(
                "the user is already on {}: do the work in this reply",
                page.describe()
            )));
        }
        let answer = json!({
            "page": page,
            "track": track,
            "created": created,
            "handed": brief.is_some(),
        });
        self.import.events.emit(Event::AgentHandoff(Handoff {
            venue_id: self.venue_id.clone(),
            page,
            brief,
        }));
        Ok(answer)
    }
}

/// The calls that write. Each runs to its answer once begun, so a Stop lands
/// before an import or a hand-off or after it, never halfway through.
const WRITES: [&str; 2] = ["library.import", "library.go"];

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
