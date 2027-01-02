//! Live follow: decks playing in DJ software drive the matching scores.
//!
//! One [`PerformSession`] follows one source at a time. Each source reports
//! its decks as [`Reading`]s; the session matches each deck's track against
//! the library, compiles that track's scores for the venue into the deck's
//! render layer, and hands the render engine a [`clock::DeckClock`] per deck so the
//! lights keep moving between reports. Nothing here needs a UI: the Perform
//! screen only reads [`PerformSession::state`] and sets the few controls.

pub(crate) mod clock;
pub mod deck_media;
pub(crate) mod live;
mod matching;
mod picture;
mod rkbx;
mod virtual_deck;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use sqlx::SqlitePool;
use tokio::task::JoinHandle;

use crate::controls::ControlBanks;
use crate::database::local::venue_access::{Read, VenueAccess, VenueResource};
use crate::host_audio::HostAudioState;
use crate::models::beat_grid::BeatGrid;
use crate::models::perform::{
    DeckAudio, DeckMatch, LightModels, LightPicture, LightStatus, PerformClock, PerformDeck,
    PerformSource, PerformState,
};
use crate::render_engine::{Built, PerformDeckInput, RenderEngine, SceneTarget};
use crate::services::light_model::{Clips, LightEvent, LightRequest, MakeLight};
use crate::storage::StorageRoot;
use clock::DeckFollower;
use deck_media::DeckMedia;
use live::LiveClock;

/// rkbx_link sends a new track's title and artist as separate messages, and
/// its BPM just after: wait for the burst to finish before matching.
const MATCH_AFTER: Duration = Duration::from_millis(150);
const TICK: Duration = Duration::from_millis(25);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoadedTrack {
    pub title: String,
    pub artist: String,
    /// The file's path on the player, when the source names it (StageLinQ).
    pub network_path: Option<String>,
    pub duration: Option<f64>,
    /// The track's unpitched BPM, when known.
    pub bpm: Option<f64>,
}

impl LoadedTrack {
    /// Whether `other` is the same track. Tempo and duration can arrive after
    /// the track itself, so they are not part of its identity.
    fn same(&self, other: &Self) -> bool {
        self.title == other.title
            && self.artist == other.artist
            && self.network_path == other.network_path
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Reading {
    /// Numbered from 1.
    pub deck: u8,
    pub track: Option<LoadedTrack>,
    /// A new observation of the playhead, in track seconds, or `None` when
    /// this reading says nothing about it.
    pub position: Option<f64>,
    /// `None` for a source that never says; play is then inferred.
    pub playing: Option<bool>,
    pub bpm: f64,
    /// Playback speed relative to the track's own tempo.
    pub rate: f64,
    pub volume: f64,
}

struct Deck {
    track: Option<LoadedTrack>,
    follower: DeckFollower,
    bpm: f64,
    volume: f64,
    matched: DeckMatch,
    /// When to start matching, once the source has settled on a track.
    match_due: Option<Instant>,
    /// Bumped on every track change, so a late match for the last one is
    /// dropped.
    generation: u64,
    /// Bumped when the loaded track changes, and only then: a match can run
    /// again for the same track, whose copy is still good.
    load: u64,
    audio: DeckAudio,
    media: Option<Arc<DeckMedia>>,
    /// Fetching this load's track. Replacing or dropping it cancels the fetch.
    fetch: Option<Task>,
    /// Light the model made from this load's track, which the deck plays when
    /// the track has no score in the venue.
    made: Made,
    light_status: LightStatus,
    /// What light was last asked for.
    light_for: Option<LightFor>,
    /// The light the deck's clips make, as far as it is painted.
    picture: Option<Arc<LightPicture>>,
    /// Painting `picture` from the scene last given the deck.
    painting: Option<Task>,
}

/// A running task, cancelled when dropped.
struct Task(JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Default for Deck {
    fn default() -> Self {
        Self {
            track: None,
            follower: DeckFollower::default(),
            bpm: 0.0,
            volume: 1.0,
            matched: DeckMatch::Unknown,
            match_due: None,
            generation: 0,
            load: 0,
            audio: DeckAudio::Unavailable,
            media: None,
            fetch: None,
            made: Made::default(),
            light_status: LightStatus::Off,
            light_for: None,
            picture: None,
            painting: None,
        }
    }
}

#[derive(Default)]
struct Made {
    /// What the model has sent for the light last asked for, final up to
    /// beat `through`.
    clips: Clips,
    through: f64,
    /// What it made for the same track before (on another grid, or with
    /// another checkpoint), played past `through` until the new light has
    /// reached the end.
    kept: Clips,
    scene: Option<crate::eval::Scene>,
    /// A compile is running; `stale` when the clips changed after it began.
    compiling: bool,
    stale: bool,
}

impl Made {
    /// The beat the deck's light is known up to: every one, while older light
    /// plays past what is made so far.
    fn until(&self) -> f64 {
        if self.kept.is_empty() {
            self.through
        } else {
            f64::INFINITY
        }
    }

    /// The clips the deck plays: the new light, and the old past where the
    /// new has reached.
    fn score(&self) -> luma_patterns::Score {
        let kept = self
            .kept
            .iter()
            .filter(|(_, clip)| clip.start >= self.through)
            .map(|(id, clip)| (format!("kept-{id}"), clip.clone()));
        luma_patterns::Score {
            clips: self.clips.clone().into_iter().chain(kept).collect(),
        }
    }
}

struct State {
    /// Bumped on every start and stop, so a stopped source's late callbacks
    /// and matches change nothing.
    run: u64,
    source: Option<PerformSource>,
    venue_id: Option<String>,
    connected: bool,
    detail: String,
    problem: Option<String>,
    /// Why the open set did not compile, until it next does. Apart from the
    /// source's problem, which the source's own reports clear.
    set_problem: Option<String>,
    last_heard: Option<Instant>,
    saw_position: bool,
    latency_ms: f32,
    decks: BTreeMap<u8, Deck>,
    /// The venue whose Perform set is open. It outlives any source:
    /// following nothing, the set runs on the tapped tempo.
    set_venue: Option<String>,
    /// The deck and track the set was compiled on, or `None` for the tapped
    /// tempo.
    set_track: Option<(u8, String)>,
    /// The clock the open set runs on, `None` until it has compiled.
    set_clock: Option<LiveClock>,
    /// The followed source's players' files, when it can hand them over.
    files: Option<stagelinq::DeckFiles>,
    /// The light model's checkpoint picked on Live, `None` for the newest.
    /// Kept for the session.
    light_model: Option<String>,
    /// Light is judged: made as candidates the judges pick from, which waits
    /// for the whole track. Kept for the session.
    light_judged: bool,
}

struct Shared {
    state: Mutex<State>,
    render: RenderEngine,
    controls: Arc<ControlBanks>,
    pool: SqlitePool,
    storage: StorageRoot,
    resources_root: PathBuf,
    /// The app's audio player, which a virtual source follows.
    host: HostAudioState,
    libraries: deck_media::Libraries,
    /// The light model, when it is on.
    light: Option<Arc<dyn MakeLight>>,
    tiles: picture::Tiles,
}

enum Source {
    Rkbx(rkbx::Listener),
    ProDjLink(prodjlink::ProDJLinkClient),
    StageLinq(stagelinq::StageLinqClient),
    Virtual(JoinHandle<()>),
}

struct Running {
    source: Source,
    ticker: JoinHandle<()>,
}

/// Follows one DJ source at a time. Cheap to clone: every clone is the same
/// session.
#[derive(Clone)]
pub struct PerformSession {
    shared: Arc<Shared>,
    running: Arc<tokio::sync::Mutex<Option<Running>>>,
}

impl PerformSession {
    pub(crate) fn new(
        render: RenderEngine,
        controls: Arc<ControlBanks>,
        pool: SqlitePool,
        storage: StorageRoot,
        resources_root: PathBuf,
        host: HostAudioState,
        light: Option<Arc<dyn MakeLight>>,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    run: 0,
                    source: None,
                    venue_id: None,
                    connected: false,
                    detail: String::new(),
                    problem: None,
                    set_problem: None,
                    last_heard: None,
                    saw_position: false,
                    latency_ms: 0.0,
                    decks: BTreeMap::new(),
                    set_venue: None,
                    set_track: None,
                    set_clock: None,
                    files: None,
                    light_model: None,
                    light_judged: false,
                }),
                render,
                controls,
                pool,
                storage,
                resources_root,
                host,
                libraries: deck_media::Libraries::default(),
                light,
                tiles: picture::Tiles::default(),
            }),
            running: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    pub async fn start(&self, venue_id: String, source: PerformSource) -> Result<(), String> {
        VenueAccess::<Read>::read(&self.shared.pool, VenueResource::Venue(&venue_id))
            .await
            .map_err(|error| error.to_string())?;
        let mut running = self.running.lock().await;
        // Name the new source before the old one stops, so a read taken while
        // it stops sees the switch, never a moment of not following. The bump
        // in `run` is what silences the old source's late callbacks.
        let run = self.shared.reset_to(Some((source.clone(), venue_id)));
        self.stop_source(running.take(), Some(&source)).await;
        let started = match &source {
            PerformSource::RkbxLink { address } => {
                let address = address.as_deref().unwrap_or(rkbx::DEFAULT_ADDRESS);
                let shared = self.shared.clone();
                rkbx::listen(address, move |reading, at| shared.ingest(run, reading, at))
                    .await
                    .map(|listener| {
                        let mut state = self.shared.lock();
                        state.connected = true;
                        state.detail = format!("Listening on {}", listener.address);
                        Source::Rkbx(listener)
                    })
            }
            PerformSource::ProDjLink { device_num } => {
                let shared = self.shared.clone();
                prodjlink::ProDJLinkClient::start(*device_num, move |event| {
                    shared.prodjlink(run, event)
                })
                .await
                .map(Source::ProDjLink)
            }
            PerformSource::StageLinq => {
                let shared = self.shared.clone();
                stagelinq::StageLinqClient::start(move |event| shared.stagelinq(run, event))
                    .await
                    .map(|client| {
                        self.shared.lock().files = Some(client.files());
                        Source::StageLinq(client)
                    })
            }
            PerformSource::Virtual => {
                {
                    let mut state = self.shared.lock();
                    state.connected = true;
                    state.detail = "Following Luma's player".into();
                }
                let host = self.shared.host.clone();
                Ok(Source::Virtual(virtual_deck::follow(
                    self.shared.clone(),
                    host,
                    run,
                )))
            }
        };
        let source = match started {
            Ok(source) => source,
            Err(error) => {
                self.shared.reset();
                return Err(error);
            }
        };
        let shared = self.shared.clone();
        let ticker = tokio::spawn(async move {
            let mut ticks = tokio::time::interval(TICK);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                Shared::tick(&shared, run);
            }
        });
        *running = Some(Running { source, ticker });
        drop(running);
        self.relive().await;
        Ok(())
    }

    pub async fn stop(&self) {
        let mut running = self.running.lock().await;
        self.shutdown(running.take()).await;
        drop(running);
        self.relive().await;
    }

    /// Live's page closed: stop following and take the set off the engine,
    /// so what plays is the open score's again.
    pub async fn leave(&self) {
        let mut running = self.running.lock().await;
        self.shutdown(running.take()).await;
        {
            let mut state = self.shared.lock();
            state.set_venue = None;
            state.set_track = None;
            state.set_clock = None;
            state.set_problem = None;
        }
        Shared::recompile_set(self.shared.clone()).await;
    }

    /// The decks changed under the set: put it on whatever is master now,
    /// the tapped tempo until live follow finds one.
    async fn relive(&self) {
        let open = {
            let mut state = self.shared.lock();
            state.set_track = master(&state);
            state.set_venue.is_some()
        };
        if open {
            Shared::recompile_set(self.shared.clone()).await;
        }
    }

    async fn shutdown(&self, running: Option<Running>) {
        self.shared.reset();
        self.stop_source(running, None).await;
    }

    /// End a running source's task and connection, leaving the state alone.
    /// The virtual deck's track stops with it, unless `next` is a virtual deck
    /// that takes the track on.
    async fn stop_source(&self, running: Option<Running>, next: Option<&PerformSource>) {
        let Some(running) = running else {
            return;
        };
        running.ticker.abort();
        match running.source {
            Source::Rkbx(listener) => drop(listener),
            Source::ProDjLink(client) => client.stop().await,
            Source::StageLinq(client) => client.stop().await,
            Source::Virtual(task) => {
                task.abort();
                let _ = task.await;
                if !matches!(next, Some(PerformSource::Virtual)) {
                    virtual_deck::stop_track(&self.shared.host);
                }
            }
        }
    }

    /// Make light with checkpoint `model` of the light model from now on:
    /// every deck lit from its audio, or waiting for that light, asks again
    /// with it. A deck with a score is left alone.
    pub fn choose_light_model(&self, model: &str) -> Result<(), String> {
        let maker = self.shared.light.as_ref().ok_or("The light model is off")?;
        if !maker.models().iter().any(|known| known == model) {
            return Err(format!("The light model has no checkpoint {model}"));
        }
        let mut state = self.shared.lock();
        state.light_model = Some(model.to_owned());
        self.ask_light_again(&mut state);
        Ok(())
    }

    /// Judge the light model's light from now on, or stream it: every deck
    /// lit from its audio, or waiting for that light, asks again.
    pub fn judge_light(&self, judged: bool) {
        let mut state = self.shared.lock();
        state.light_judged = judged;
        self.ask_light_again(&mut state);
    }

    /// Ask again for every deck that asked for light, after what it is made
    /// with changed. A deck with a score is left alone.
    fn ask_light_again(&self, state: &mut State) {
        let asked: Vec<u8> = state
            .decks
            .iter()
            .filter(|(_, deck)| deck.light_for.is_some())
            .map(|(id, _)| *id)
            .collect();
        for id in asked {
            self.shared.want_light(state, id);
        }
    }

    fn light_models(&self, state: &State) -> LightModels {
        let Some(maker) = &self.shared.light else {
            return LightModels::default();
        };
        LightModels {
            models: maker.models(),
            chosen: chosen_model(maker.as_ref(), state.light_model.as_deref()),
            judged: state.light_judged,
        }
    }

    pub fn set_latency(&self, latency_ms: f32) {
        let latency_ms = if latency_ms.is_finite() {
            latency_ms.clamp(-1000.0, 1000.0)
        } else {
            0.0
        };
        self.shared.lock().latency_ms = latency_ms;
        self.shared.render.set_perform_latency(latency_ms / 1000.0);
    }

    /// Open `venue_id`'s Perform set: compile every pattern of it, to play
    /// as its controls say. Replaces the set open before.
    pub async fn open_set(&self, venue_id: String) -> Result<(), String> {
        VenueAccess::<Read>::read(&self.shared.pool, VenueResource::Venue(&venue_id))
            .await
            .map_err(|error| error.to_string())?;
        let (restyles, restyled) = tokio::sync::mpsc::unbounded_channel();
        self.shared.controls.venue(&venue_id).restyle_to(restyles);
        tokio::spawn(self.clone().restyle(venue_id.clone(), restyled));
        {
            let mut state = self.shared.lock();
            state.set_venue = Some(venue_id);
            state.set_track = master(&state);
        }
        Shared::recompile_set(self.shared.clone()).await;
        Ok(())
    }

    /// Store each blend Select gives an effect of `venue_id`'s set, the
    /// way every change to the set is stored, until the set is opened
    /// again, which drops the other end of `restyled`.
    async fn restyle(
        self,
        venue_id: String,
        mut restyled: tokio::sync::mpsc::UnboundedReceiver<(String, luma_patterns::BlendMode)>,
    ) {
        while let Some(first) = restyled.recv().await {
            let mut blends = vec![first];
            while let Ok(more) = restyled.try_recv() {
                blends.push(more);
            }
            let set =
                crate::services::perform_set::PerformSet::new(&self.shared.pool, &self, &venue_id);
            let stored = set
                .change(|set| {
                    for (id, blend) in &blends {
                        if let Ok(pattern) = set.pattern_mut(id) {
                            pattern.blend_mode = *blend;
                        }
                    }
                    Ok(())
                })
                .await;
            if let Err(error) = stored {
                log::warn!("Select's blend was not stored: {error}");
            }
        }
    }

    /// The bank of the open set's venue. No database read: the venue was
    /// admitted when its set opened, and this runs on every fader move.
    fn bank(&self) -> Result<Arc<crate::controls::VenueControls>, String> {
        let venue_id = self
            .shared
            .lock()
            .set_venue
            .clone()
            .ok_or("No Perform set is open")?;
        Ok(self.shared.controls.venue(&venue_id))
    }

    /// Set control `name` of the open set's venue to `value`, 0–1: a pad or
    /// fader of the Perform tab.
    pub fn set_control(&self, name: &str, value: f64) -> Result<(), String> {
        self.bank()?.set(name, value);
        Ok(())
    }

    /// Choose exactly `groups` in the open set's venue: none is everything.
    pub fn choose(&self, groups: &[String]) -> Result<(), String> {
        self.bank()?.choose(groups);
        Ok(())
    }

    /// Choose the effects of `patterns` in the open set's venue, as Select
    /// does, for the next color tapped on a list with no targets.
    pub fn select(&self, patterns: &[String]) -> Result<(), String> {
        self.bank()?.select(patterns);
        Ok(())
    }

    /// Clear the open set's venue: choose nothing, or with `effects`, let
    /// every effect go, as Clear tapped or held does.
    pub fn clear(&self, effects: bool) -> Result<(), String> {
        self.bank()?.clear(effects);
        Ok(())
    }

    /// Fade the base color of the lights of `groups` (none: every light)
    /// in the open set's venue to `color` over `fade` in `unit`.
    pub fn base(
        &self,
        groups: &[String],
        color: [f64; 3],
        fade: f64,
        unit: luma_patterns::press::TimeUnit,
    ) -> Result<(), String> {
        self.bank()?.base(groups, color, fade, unit);
        Ok(())
    }

    /// Press (`down`) or release control `name` of the open set's venue: a
    /// pad or another button node, a group, a list's value, Select or
    /// Clear. It plays as the bank says: a toggle flips on the press, a
    /// flash is on while held.
    pub fn press(&self, name: &str, down: bool) -> Result<(), String> {
        self.bank()?.press(name, down, Instant::now());
        Ok(())
    }

    pub fn open_venue(&self) -> Option<String> {
        self.shared.lock().set_venue.clone()
    }

    /// `venue_id`'s Perform set changed: recompile it if it is open.
    pub async fn set_changed(&self, venue_id: &str) {
        if self.shared.lock().set_venue.as_deref() == Some(venue_id) {
            Shared::recompile_set(self.shared.clone()).await;
        }
    }

    pub fn deck_media(&self, hash: &str) -> Option<Arc<DeckMedia>> {
        self.shared
            .lock()
            .decks
            .values()
            .filter_map(|deck| deck.media.as_ref())
            .find(|media| media.hash == hash)
            .cloned()
    }

    /// Everything live follow knows, extrapolated to now.
    pub fn state(&self) -> PerformState {
        let state = self.shared.lock();
        let Some(source) = state.source.clone() else {
            let mut off = PerformState::off(
                state.latency_ms,
                self.shared.set_clock(&state),
                self.shared.set_bank(&state),
                self.light_models(&state),
            );
            off.problem = state.set_problem.clone();
            return off;
        };
        let now = Instant::now();
        let problem = state
            .problem
            .clone()
            .or_else(|| state.set_problem.clone())
            .or_else(|| {
                match source {
            PerformSource::RkbxLink { .. } if state.last_heard.is_none() => Some(
                "Nothing heard from rkbx_link yet. Check it is running and sending OSC here."
                    .into(),
            ),
            PerformSource::RkbxLink { .. } if !state.saw_position => Some(
                "rkbx_link is not sending deck positions. Set osc.msg.n/time to true in its config."
                    .into(),
            ),
            _ => None,
        }
            });
        PerformState {
            read_at: now,
            source: Some(source),
            venue_id: state.venue_id.clone(),
            connected: state.connected,
            detail: state.detail.clone(),
            last_heard_ms: state
                .last_heard
                .map(|at| now.saturating_duration_since(at).as_millis() as u64),
            problem,
            latency_ms: state.latency_ms,
            decks: state
                .decks
                .iter()
                .map(|(id, deck)| {
                    let clock = deck.follower.clock();
                    PerformDeck {
                        id: *id,
                        title: deck
                            .track
                            .as_ref()
                            .map(|t| t.title.clone())
                            .unwrap_or_default(),
                        artist: deck
                            .track
                            .as_ref()
                            .map(|t| t.artist.clone())
                            .unwrap_or_default(),
                        bpm: deck.bpm,
                        position: clock.map_or(0.0, |clock| clock.position_at(now)),
                        rate: clock.map_or(1.0, |clock| clock.rate()),
                        playing: clock.is_some_and(|clock| clock.playing()),
                        track: deck.matched.clone(),
                        audio: deck.audio.clone(),
                        light: if self.shared.light.is_some() {
                            deck.light_status.clone()
                        } else {
                            LightStatus::Unavailable
                        },
                        picture: deck.picture.clone(),
                        volume: deck.volume,
                    }
                })
                .collect(),
            clock: self.shared.set_clock(&state),
            bank: self.shared.set_bank(&state),
            light_models: self.light_models(&state),
        }
    }
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("perform state poisoned")
    }

    /// Pin `deck` to `track_id` for `run`, or with `None`, match it
    /// automatically again.
    fn pin(shared: &Arc<Self>, run: u64, deck: u8, track_id: Option<String>) -> Result<(), String> {
        let mut state = shared.lock();
        if state.run != run {
            return Err("Live follow moved on".into());
        }
        let venue_id = state.venue_id.clone().ok_or("Live follow is off")?;
        let entry = state.decks.get_mut(&deck).ok_or("No such deck")?;
        entry.generation += 1;
        entry.matched = DeckMatch::Matching;
        match track_id {
            Some(track_id) => {
                entry.match_due = None;
                let job = Job {
                    run,
                    deck,
                    generation: entry.generation,
                    venue_id,
                    track: entry.track.clone(),
                    pinned: Some(track_id),
                    content_hash: None,
                };
                tokio::spawn(resolve(shared.clone(), job));
            }
            None => entry.match_due = Some(Instant::now()),
        }
        Ok(())
    }

    /// Compile the open set on the clock in `set_track` and install it. A
    /// newer build supersedes this one.
    async fn recompile_set(shared: Arc<Self>) {
        let update = shared.render.begin_scene_update(SceneTarget::Live);
        let (venue_id, track) = {
            let state = shared.lock();
            (state.set_venue.clone(), state.set_track.clone())
        };
        let Some(venue_id) = venue_id else {
            shared.render.finish_update(update, Built::Live(None));
            return;
        };
        let (wants, wanted) = tokio::sync::mpsc::unbounded_channel();
        match Self::compile_set(&shared, &venue_id, track.as_ref(), update.id(), wants).await {
            Ok((clock, (set, build))) => {
                let mut state = shared.lock();
                state.set_clock = Some(clock);
                state.set_problem = None;
                shared.follow_tempo(&state);
                drop(state);
                let rebuilds = Self::rebuild_set(Arc::downgrade(&shared), venue_id, build, wanted);
                tokio::spawn(rebuilds);
                shared.render.finish_update(update, Built::Live(Some(set)));
            }
            Err(message) => {
                log::warn!("the Perform set did not compile: {message}");
                shared.lock().set_problem = Some(format!("Perform set: {message}"));
                shared.render.finish_update(update, Built::Live(None));
            }
        }
    }

    /// Compile again each pattern the open set's bank moves to other
    /// groups into the set that `build` built: off the
    /// frame path, so the set plays on meanwhile. Ends when that set is
    /// replaced, which drops the other end of `wanted`.
    async fn rebuild_set(
        shared: Weak<Self>,
        venue_id: String,
        mut build: live::Build,
        mut wanted: tokio::sync::mpsc::UnboundedReceiver<()>,
    ) {
        while wanted.recv().await.is_some() {
            while wanted.try_recv().is_ok() {}
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let started = Instant::now();
            let rebuilt = async {
                let access =
                    VenueAccess::<Read>::read(&shared.pool, VenueResource::Venue(&venue_id))
                        .await
                        .map_err(|error| error.to_string())?;
                build
                    .rebuild(access, &shared.resources_root, &shared.storage)
                    .await
            }
            .await;
            match rebuilt {
                Ok(Some(layers)) => {
                    log::debug!(
                        "Perform patterns compiled again in {:.1} ms",
                        started.elapsed().as_secs_f64() * 1000.
                    );
                    shared.render.replace_live(build.id(), layers);
                }
                Ok(None) => {}
                Err(message) => log::warn!("a Perform pattern did not compile: {message}"),
            }
        }
    }

    async fn compile_set(
        shared: &Shared,
        venue_id: &str,
        track: Option<&(u8, String)>,
        id: u64,
        wants: tokio::sync::mpsc::UnboundedSender<()>,
    ) -> Result<(LiveClock, (live::LiveSet, live::Build)), String> {
        let mut access = VenueAccess::<Read>::read(&shared.pool, VenueResource::Venue(venue_id))
            .await
            .map_err(|error| error.to_string())?;
        let patterns = crate::database::local::perform_set::list(&mut access).await?;
        let layout = crate::database::local::perform_set::layout(&mut access)
            .await?
            .unwrap_or_default();
        live::compile(
            id,
            access,
            &shared.resources_root,
            &shared.storage,
            shared.controls.venue(venue_id),
            &patterns,
            &layout,
            track.map(|(deck, track_id)| (*deck, track_id.as_str())),
            wants,
        )
        .await
    }

    fn remove_deck(&self, run: u64, deck: u8) {
        let mut state = self.lock();
        if state.run != run || state.decks.remove(&deck).is_none() {
            return;
        }
        self.forget_light(deck);
        self.render.clear_deck(deck);
        self.push(&state);
    }

    fn reset(&self) {
        self.reset_to(None);
    }

    /// Clear the session for `next` (a source and its venue, or nothing) in
    /// one step, so no read sees the gap between two sources. Returns the new
    /// run.
    fn reset_to(&self, next: Option<(PerformSource, String)>) -> u64 {
        let mut state = self.lock();
        state.run += 1;
        let starting = next.is_some();
        let (source, venue_id) = next.unzip();
        state.source = source;
        state.venue_id = venue_id;
        state.connected = false;
        state.detail = if starting {
            "Starting".into()
        } else {
            String::new()
        };
        state.problem = None;
        state.last_heard = None;
        state.saw_position = false;
        state.files = None;
        for deck in std::mem::take(&mut state.decks).into_keys() {
            self.forget_light(deck);
        }
        let run = state.run;
        drop(state);
        self.render.clear_perform();
        run
    }

    /// Take one reading. `None` says only that the source was heard.
    fn ingest(&self, run: u64, reading: Option<Reading>, at: Instant) {
        let mut state = self.lock();
        if state.run != run {
            return;
        }
        state.last_heard = Some(at);
        let Some(reading) = reading else {
            return;
        };
        state.saw_position |= reading.position.is_some();
        let deck = state.decks.entry(reading.deck).or_default();
        let changed = match (&deck.track, &reading.track) {
            (Some(old), Some(new)) => !old.same(new),
            (None, None) => false,
            _ => true,
        };
        if changed {
            deck.generation += 1;
            deck.load += 1;
            deck.fetch = None;
            deck.media = None;
            deck.audio = DeckAudio::Unavailable;
            deck.made = Made::default();
            deck.light_status = LightStatus::Off;
            deck.light_for = None;
            deck.picture = None;
            deck.painting = None;
            deck.follower.reset();
            deck.matched = if reading.track.is_some() {
                DeckMatch::Matching
            } else {
                DeckMatch::Unknown
            };
            deck.match_due = reading.track.is_some().then_some(at + MATCH_AFTER);
            self.forget_light(reading.deck);
            self.render.clear_deck(reading.deck);
        } else if deck.match_due.is_some() && deck.track != reading.track {
            // What the source says of the track is still arriving. Position
            // updates never stop, so they don't count.
            deck.match_due = Some(at + MATCH_AFTER);
        }
        deck.track = reading.track;
        deck.bpm = reading.bpm;
        deck.volume = reading.volume;
        if let Some(position) = reading.position {
            deck.follower
                .observe(position, reading.rate, reading.playing, at);
        }
        self.push(&state);
    }

    fn tick(shared: &Arc<Self>, run: u64) {
        let now = Instant::now();
        let mut state = shared.lock();
        if state.run != run {
            return;
        }
        let venue_id = state.venue_id.clone().unwrap_or_default();
        let files = state.files.clone();
        let mut stopped = false;
        for (id, deck) in &mut state.decks {
            stopped |= deck.follower.tick(now);
            if deck.match_due.is_some_and(|due| due <= now) {
                deck.match_due = None;
                let url = deck.track.as_ref().and_then(|t| t.network_path.clone());
                if let (None, Some(files), Some(url)) = (&deck.fetch, &files, url) {
                    deck.audio = DeckAudio::Fetching { progress: 0.0 };
                    let fetch = deck_media::fetch(
                        shared.clone(),
                        deck_media::Job {
                            run,
                            deck: *id,
                            load: deck.load,
                            url,
                            urgent: deck.follower.clock().is_some_and(|clock| clock.playing()),
                            files: files.clone(),
                        },
                    );
                    deck.fetch = Some(Task(tokio::spawn(fetch)));
                }
                let job = Job {
                    run,
                    deck: *id,
                    generation: deck.generation,
                    venue_id: venue_id.clone(),
                    track: deck.track.clone(),
                    pinned: None,
                    content_hash: deck.media.as_ref().map(|media| media.hash.clone()),
                };
                tokio::spawn(resolve(shared.clone(), job));
            }
        }
        if stopped {
            shared.push(&state);
        }
        shared.follow_tempo(&state);
        // The set follows the master deck's track.
        let master = master(&state);
        if state.set_venue.is_some() && master != state.set_track {
            state.set_track = master;
            drop(state);
            tokio::spawn(Self::recompile_set(shared.clone()));
        }
    }

    /// Hand the engine every deck's clock. Only playing decks blend in: no
    /// source here reports its mixer channel reliably, so a paused deck is
    /// the only one known to be silent.
    fn push(&self, state: &State) {
        let inputs = state
            .decks
            .iter()
            .filter_map(|(id, deck)| {
                let clock = deck.follower.clock()?;
                Some(PerformDeckInput {
                    deck_id: *id,
                    clock,
                    volume: if clock.playing() {
                        deck.volume as f32
                    } else {
                        0.0
                    },
                })
            })
            .collect();
        self.render.set_perform_deck_states(inputs);
    }

    fn prodjlink(&self, run: u64, event: prodjlink::ProDJLinkEvent) {
        use prodjlink::ProDJLinkEvent as Event;
        let now = Instant::now();
        match event {
            Event::Discovered { name, .. } => self.status(run, None, Some(format!("Found {name}"))),
            Event::Connected => {
                self.status(run, Some(true), Some("Connected to Pro DJ Link".into()))
            }
            Event::Disconnected => self.status(
                run,
                Some(false),
                Some("Disconnected from Pro DJ Link".into()),
            ),
            Event::Error { message } => self.problem(run, message),
            Event::StateChanged(snapshot) => {
                for deck in snapshot.decks {
                    // Title and artist arrive in a metadata fetch after the
                    // track loads; until then the deck has nothing to match.
                    let known = deck.rekordbox_id != 0
                        && !(deck.title.is_empty() && deck.artist.is_empty());
                    let reading = Reading {
                        deck: deck.player,
                        track: known.then(|| LoadedTrack {
                            title: deck.title,
                            artist: deck.artist,
                            network_path: None,
                            duration: (deck.duration_secs > 0)
                                .then_some(f64::from(deck.duration_secs)),
                            bpm: (deck.bpm > 0.0).then_some(deck.bpm),
                        }),
                        position: Some(f64::from(deck.position_ms) / 1000.0),
                        playing: Some(deck.playing),
                        bpm: deck.effective_bpm,
                        rate: if deck.bpm > 0.0 {
                            deck.effective_bpm / deck.bpm
                        } else {
                            1.0
                        },
                        volume: 1.0,
                    };
                    self.ingest(run, Some(reading), now);
                }
            }
        }
    }

    fn stagelinq(&self, run: u64, event: stagelinq::DeckEvent) {
        use stagelinq::DeckEvent as Event;
        let now = Instant::now();
        match event {
            Event::DeviceDiscovered { name, .. } => {
                self.status(run, None, Some(format!("Found {name}")))
            }
            Event::Connected { address } => {
                self.status(run, Some(true), Some(format!("Connected to {address}")))
            }
            Event::Disconnected { address } => self.status(
                run,
                Some(false),
                Some(format!("Disconnected from {address}")),
            ),
            Event::Error { message } => self.problem(run, message),
            Event::StateChanged(snapshot) => {
                for deck in snapshot.decks {
                    let reading = Reading {
                        deck: deck.id,
                        track: deck.song_loaded.then(|| LoadedTrack {
                            title: deck.title,
                            artist: deck.artist,
                            network_path: (!deck.track_network_path.is_empty())
                                .then_some(deck.track_network_path),
                            duration: (deck.track_length > 0.0 && deck.sample_rate > 0.0)
                                .then(|| deck.track_length / deck.sample_rate),
                            bpm: None,
                        }),
                        position: (deck.sample_rate > 0.0).then(|| deck.samples / deck.sample_rate),
                        playing: Some(deck.playing),
                        bpm: deck.bpm,
                        rate: deck.rate,
                        volume: 1.0,
                    };
                    self.ingest(run, Some(reading), now);
                }
            }
        }
    }

    fn media_deck<'a>(state: &'a mut State, run: u64, deck: u8, load: u64) -> Option<&'a mut Deck> {
        if state.run != run {
            return None;
        }
        state.decks.get_mut(&deck).filter(|deck| deck.load == load)
    }

    fn media_status(&self, job: &deck_media::Job, audio: DeckAudio) {
        let mut state = self.lock();
        if let Some(deck) = Self::media_deck(&mut state, job.run, job.deck, job.load) {
            deck.audio = audio;
        }
    }

    fn media_progress(&self, run: u64, deck: u8, load: u64, progress: f32) {
        let mut state = self.lock();
        if let Some(deck) = Self::media_deck(&mut state, run, deck, load) {
            deck.audio = DeckAudio::Fetching { progress };
        }
    }

    /// `job`'s track is here. `library_track` is the library track with the
    /// same audio: when the deck is on another, match it again, unless someone
    /// picked that one by hand.
    fn media_ready(
        self: &Arc<Self>,
        job: &deck_media::Job,
        media: Arc<DeckMedia>,
        library_track: Option<String>,
    ) {
        let mut state = self.lock();
        let Some(deck) = Self::media_deck(&mut state, job.run, job.deck, job.load) else {
            return;
        };
        deck.audio = media.status();
        deck.media = Some(media);
        let settled = match &deck.matched {
            DeckMatch::Matched { manual: true, .. } => true,
            DeckMatch::Matched { track_id, .. } => library_track.as_ref() == Some(track_id),
            _ => false,
        };
        if library_track.is_some() && !settled {
            deck.generation += 1;
            deck.match_due = Some(Instant::now());
        }
        self.want_light(&mut state, job.deck);
    }

    /// Ask for light for `deck` if its track has a grid and no score to play
    /// here, unless light was asked for that track on that grid already. A
    /// grid edited on the player moves the light made on the old grid onto
    /// the new one at once; the light made for the new grid replaces it.
    fn want_light(self: &Arc<Self>, state: &mut State, id: u8) {
        let Some(maker) = &self.light else {
            return;
        };
        let (run, venue_id) = (state.run, state.venue_id.clone());
        let model = chosen_model(maker.as_ref(), state.light_model.as_deref());
        let judged = state.light_judged;
        let Some(deck) = state.decks.get_mut(&id) else {
            return;
        };
        let unscored = matches!(
            deck.matched,
            DeckMatch::Unmatched
                | DeckMatch::Matched {
                    has_score: false,
                    ..
                }
        );
        // A match still to run decides first.
        if !unscored || deck.match_due.is_some() {
            return;
        }
        let Some(venue_id) = venue_id else {
            return;
        };
        // A track with no score is lit from its audio; when it cannot be, the
        // deck says why. Audio still being copied says so itself.
        let unlit = |deck: &mut Deck, message: &str| {
            deck.light_for = None;
            deck.light_status = LightStatus::Failed {
                message: message.to_owned(),
            };
        };
        let Some(media) = deck.media.clone() else {
            if !matches!(deck.audio, DeckAudio::Fetching { .. }) {
                unlit(deck, "No audio of this track to make light from");
            }
            return;
        };
        let Some(grid) = media.beats.clone() else {
            unlit(deck, "This track has no beat grid to make light on");
            return;
        };
        let wanted = LightFor {
            hash: media.hash.clone(),
            grid: deck_media::fingerprint(&grid),
            model,
            judged,
        };
        if deck.light_for.as_ref() == Some(&wanted) {
            return;
        }
        // The same track asked again (on an edited grid, or of another
        // checkpoint) keeps what it has, placed on its grid now, until the
        // new light reaches past it.
        let same_song = deck
            .light_for
            .as_ref()
            .is_some_and(|before| before.hash == wanted.hash);
        deck.made.kept = if same_song {
            deck.made.score().clips
        } else {
            Clips::new()
        };
        deck.made.clips.clear();
        deck.made.through = 0.;
        deck.light_for = Some(wanted.clone());
        deck.light_status = LightStatus::Making {
            progress: String::new(),
        };
        if same_song {
            self.compile_made(state, id);
        }
        let Some(deck) = state.decks.get_mut(&id) else {
            return;
        };
        let job = LightJob {
            run,
            deck: id,
            load: deck.load,
            wanted,
        };
        let urgent = deck.follower.clock().is_some_and(|clock| clock.playing());
        tokio::spawn(ask_light(
            self.clone(),
            maker.clone(),
            job,
            venue_id,
            media,
            urgent,
        ));
    }

    fn light_deck<'a>(state: &'a mut State, job: &LightJob) -> Option<&'a mut Deck> {
        Self::media_deck(state, job.run, job.deck, job.load)
            .filter(|deck| deck.light_for.as_ref() == Some(&job.wanted))
    }

    /// What the light model says of `job`'s light. Its clips play as they
    /// come.
    fn light_event(self: &Arc<Self>, job: &LightJob, event: LightEvent) {
        let mut state = self.lock();
        let Some(deck) = Self::light_deck(&mut state, job) else {
            return;
        };
        match event {
            LightEvent::Progress(progress) => {
                if matches!(deck.light_status, LightStatus::Making { .. }) {
                    deck.light_status = LightStatus::Making { progress };
                }
            }
            LightEvent::Clips { clips, through } => {
                deck.made.clips.extend(clips);
                deck.made.through = deck.made.through.max(through);
                self.compile_made(&mut state, job.deck);
            }
            LightEvent::Done(Ok(())) => {
                deck.made.kept.clear();
                deck.made.through = f64::INFINITY;
                deck.light_status = LightStatus::Ready;
                self.compile_made(&mut state, job.deck);
            }
            LightEvent::Done(Err(message)) => deck.light_status = LightStatus::Failed { message },
        }
    }

    /// Compile deck `id`'s made clips and play them, after any compile
    /// already running: clips stream in faster than a track's worth
    /// compiles, so each compile takes everything that came while the last
    /// one ran.
    fn compile_made(self: &Arc<Self>, state: &mut State, id: u8) {
        let run = state.run;
        let Some(deck) = state.decks.get_mut(&id) else {
            return;
        };
        deck.made.stale = true;
        if deck.made.compiling {
            return;
        }
        deck.made.compiling = true;
        tokio::spawn(compile_made(self.clone(), run, id, deck.load));
    }

    /// Paint the picture of `scene`, which deck `id` plays now, up to
    /// `until` track seconds.
    fn paint_picture(
        self: &Arc<Self>,
        state: &mut State,
        id: u8,
        scene: crate::eval::Scene,
        grid: Option<BeatGrid>,
        until: f64,
    ) {
        let (run, venue_id) = (state.run, state.venue_id.clone());
        let (Some(deck), Some(venue_id)) = (state.decks.get_mut(&id), venue_id) else {
            return;
        };
        let easel = picture::Easel {
            run,
            deck: id,
            load: deck.load,
        };
        let paint = picture::paint(self.clone(), easel, venue_id, scene, grid, until);
        deck.painting = Some(Task(tokio::spawn(paint)));
    }

    fn forget_light(&self, deck: u8) {
        if let Some(maker) = &self.light {
            maker.forget(deck);
        }
    }

    /// The files of every track on a deck, which the cache must keep.
    fn media_in_use(&self) -> std::collections::HashSet<PathBuf> {
        self.lock()
            .decks
            .values()
            .filter_map(|deck| deck.media.as_ref())
            .map(|media| media.audio.clone())
            .collect()
    }

    fn status(&self, run: u64, connected: Option<bool>, detail: Option<String>) {
        let mut state = self.lock();
        if state.run != run {
            return;
        }
        if let Some(connected) = connected {
            state.connected = connected;
        }
        if let Some(detail) = detail {
            state.detail = detail;
        }
        state.problem = None;
    }

    fn problem(&self, run: u64, message: String) {
        let mut state = self.lock();
        if state.run == run {
            state.problem = Some(message);
        }
    }
}

/// One deck to resolve: match its track (or take the pinned one) and compile
/// that track's scores into the deck's layer.
/// The deck the Perform set follows: the loudest playing deck whose track
/// matched the library, else any matched deck. `None` puts it on the tapped
/// tempo.
fn master(state: &State) -> Option<(u8, String)> {
    let matched = |deck: &Deck| match &deck.matched {
        DeckMatch::Matched { track_id, .. } => Some(track_id.clone()),
        _ => None,
    };
    let playing = state
        .decks
        .iter()
        .filter(|(_, deck)| deck.follower.clock().is_some_and(|clock| clock.playing()))
        .filter_map(|(id, deck)| matched(deck).map(|track| (*id, track, deck.volume)))
        .max_by(|a, b| a.2.total_cmp(&b.2))
        .map(|(id, track, _)| (id, track));
    playing.or_else(|| {
        state
            .decks
            .iter()
            .find_map(|(id, deck)| matched(deck).map(|track| (*id, track)))
    })
}

impl Shared {
    /// What the open set is timed by, `None` until it has compiled.
    fn set_clock(&self, state: &State) -> Option<PerformClock> {
        let venue_id = state.set_venue.as_deref()?;
        Some(match state.set_clock? {
            LiveClock::Deck(deck) => PerformClock::Deck { deck },
            LiveClock::Tap => {
                PerformClock::Tap(self.controls.venue(venue_id).tempo(Instant::now()))
            }
        })
    }

    /// Count the open set's buttons' beats at the tempo its clock runs at:
    /// its deck's, or the tapped one.
    fn follow_tempo(&self, state: &State) {
        let Some(venue_id) = state.set_venue.as_deref() else {
            return;
        };
        let bpm = match state.set_clock {
            Some(LiveClock::Deck(deck)) => state.decks.get(&deck).map(|deck| deck.bpm),
            _ => None,
        };
        self.controls.venue(venue_id).follow(bpm);
    }

    fn set_bank(&self, state: &State) -> crate::controls::Playing {
        state
            .set_venue
            .as_deref()
            .map(|venue_id| self.controls.venue(venue_id).playing())
            .unwrap_or_default()
    }
}

struct Job {
    run: u64,
    deck: u8,
    generation: u64,
    venue_id: String,
    track: Option<LoadedTrack>,
    pinned: Option<String>,
    /// The audio the deck holds, once it has been copied.
    content_hash: Option<String>,
}

async fn resolve(shared: Arc<Shared>, job: Job) {
    // Begun before any read, so a newer build for this deck supersedes this
    // one; see `RenderEngine::begin_scene_update`.
    let update = shared
        .render
        .begin_scene_update(SceneTarget::Deck(job.deck));
    let (scene, matched) = match resolve_scene(&shared, &job).await {
        Ok(resolved) => resolved,
        Err(message) => (None, DeckMatch::Failed { message }),
    };
    // A library track with no score here makes its light from the library's
    // copy and grid, whatever the deck is: a source that hands over no file
    // of its own (the Virtual Deck, Pro DJ Link) has its track in the library.
    let library_media = match &matched {
        DeckMatch::Matched {
            track_id,
            has_score: false,
            ..
        } if shared.light.is_some() => library_media(&shared, track_id).await,
        _ => None,
    };
    let scored_on = if let DeckMatch::Matched {
        track_id,
        has_score: true,
        ..
    } = &matched
    {
        library_grid(&shared, track_id).await
    } else {
        None
    };
    let mut state = shared.lock();
    if state.run != job.run {
        return;
    }
    let Some(deck) = state
        .decks
        .get_mut(&job.deck)
        .filter(|deck| deck.generation == job.generation)
    else {
        return;
    };
    if deck.media.is_none() {
        if let Some(media) = library_media {
            deck.audio = media.status();
            deck.media = Some(media);
        }
    }
    // A score wins; without one, the light made from the track plays.
    let mut scored = None;
    let built = match (scene, &deck.made.scene) {
        (Some(scene), _) if !scene.is_empty() => {
            scored = Some(scene.clone());
            Built::Scene(scene)
        }
        (_, Some(made)) => Built::Made(made.clone()),
        (_, None) => {
            deck.picture = None;
            deck.painting = None;
            Built::Scene(crate::eval::Scene::new(Vec::new()))
        }
    };
    // Installed under the state lock, so a track change cannot land between
    // the check and the install.
    shared.render.finish_update(update, built);
    deck.matched = matched;
    if let Some(scene) = scored {
        shared.paint_picture(&mut state, job.deck, scene, scored_on, f64::INFINITY);
    }
    shared.want_light(&mut state, job.deck);
}

/// A library track's audio and current grid, as a deck's media: the file it
/// was imported from while that is still there, else the library's copy.
async fn library_media(shared: &Shared, track_id: &str) -> Option<Arc<DeckMedia>> {
    use crate::database::local::tracks;
    let track = tracks::get_track_by_id(&shared.pool, track_id)
        .await
        .ok()
        .flatten()?;
    let audio = Some(PathBuf::from(&track.file_path))
        .filter(|path| path.is_file())
        .or_else(|| {
            let dir = shared.storage.tracks_dir();
            ["ogg", "mp3", "wav", "flac", "m4a"]
                .into_iter()
                .map(|ext| dir.join(format!("{}.{ext}", track.track_hash)))
                .find(|path| path.is_file())
        })?;
    Some(Arc::new(DeckMedia {
        audio,
        hash: track.track_hash,
        beats: library_grid(shared, track_id).await,
    }))
}

async fn library_grid(shared: &Shared, track_id: &str) -> Option<BeatGrid> {
    use crate::database::local::tracks::{get_track_beats, Grid};
    get_track_beats(&shared.pool, Grid::current(track_id))
        .await
        .ok()
        .flatten()
}

/// What a deck asked light for: its track, the track's grid (its
/// fingerprint), the checkpoint and whether it is judged.
#[derive(Clone, Debug, PartialEq)]
struct LightFor {
    hash: String,
    grid: u64,
    model: Option<String>,
    judged: bool,
}

/// The checkpoint light is made with: the one picked, while the model still
/// has it, else the newest; `None` when the model offers none.
fn chosen_model(maker: &dyn MakeLight, picked: Option<&str>) -> Option<String> {
    let models = maker.models();
    picked
        .filter(|picked| models.iter().any(|model| model == picked))
        .map(str::to_owned)
        .or_else(|| models.last().cloned())
}

#[derive(Clone)]
struct LightJob {
    run: u64,
    deck: u8,
    load: u64,
    wanted: LightFor,
}

/// Compile deck `id`'s made clips until they stop changing, playing each
/// compile unless the track has a score by then.
async fn compile_made(shared: Arc<Shared>, run: u64, id: u8, load: u64) {
    loop {
        let (score, until, media, venue_id) = {
            let mut state = shared.lock();
            let venue_id = state.venue_id.clone();
            let Some(deck) = Shared::media_deck(&mut state, run, id, load) else {
                return;
            };
            deck.made.stale = false;
            let (Some(media), Some(venue_id)) = (deck.media.clone(), venue_id) else {
                deck.made.compiling = false;
                return;
            };
            (deck.made.score(), deck.made.until(), media, venue_id)
        };
        let scene = made_scene(&shared, &venue_id, &media, &score).await;
        let mut state = shared.lock();
        let Some(deck) = Shared::media_deck(&mut state, run, id, load) else {
            return;
        };
        match scene {
            Ok(scene) => {
                deck.made.scene = Some(scene.clone());
                let scored = matches!(
                    deck.matched,
                    DeckMatch::Matched {
                        has_score: true,
                        ..
                    }
                );
                if !scored {
                    shared.render.offer_made(id, scene.clone());
                    let grid = media.beats.clone();
                    let until = grid
                        .as_ref()
                        .and_then(|grid| grid.timeline().ok()?.seconds_at(until).ok())
                        .unwrap_or(f64::INFINITY);
                    shared.paint_picture(&mut state, id, scene, grid, until);
                }
            }
            Err(message) => {
                log::warn!("[light] the model's clips did not compile: {message}");
                deck.light_status = LightStatus::Failed { message };
            }
        }
        let Some(deck) = Shared::media_deck(&mut state, run, id, load) else {
            return;
        };
        if !deck.made.stale {
            deck.made.compiling = false;
            return;
        }
    }
}

/// The light model's clips for a deck, compiled on the deck's own grid and
/// audio as a score's clips are.
async fn made_scene(
    shared: &Shared,
    venue_id: &str,
    media: &DeckMedia,
    score: &luma_patterns::Score,
) -> Result<crate::eval::Scene, String> {
    let Some(grid) = &media.beats else {
        return Ok(crate::eval::Scene::default());
    };
    let mut access =
        VenueAccess::<Read>::read(&shared.pool, VenueResource::Venue(venue_id)).await?;
    crate::services::graph_scores::prepare_deck_scene(
        &mut access,
        &shared.resources_root,
        &shared.storage,
        &shared.controls,
        grid,
        &media.audio,
        &media.hash,
        score,
    )
    .await
}

async fn ask_light(
    shared: Arc<Shared>,
    maker: Arc<dyn MakeLight>,
    job: LightJob,
    venue_id: String,
    media: Arc<DeckMedia>,
    urgent: bool,
) {
    let heads = venue_heads(&shared, &venue_id).await;
    let mut state = shared.lock();
    let Some(deck) = Shared::light_deck(&mut state, &job) else {
        return;
    };
    let cells = match heads {
        Ok(cells) if cells.is_empty() => {
            deck.light_for = None;
            deck.light_status = LightStatus::Failed {
                message: "Nothing in this venue to light".into(),
            };
            return;
        }
        Ok(cells) => cells,
        Err(message) => {
            log::warn!("[light] heads of {venue_id}: {message}");
            // Asked again by the next change to the deck.
            deck.light_for = None;
            deck.light_status = LightStatus::Failed { message };
            return;
        }
    };
    let Some(grid) = media.beats.clone() else {
        return;
    };
    let request = LightRequest {
        audio: media.audio.clone(),
        hash: media.hash.clone(),
        grid,
        venue_id,
        cells,
        model: job.wanted.model.clone(),
        judged: job.wanted.judged,
    };
    let weak = Arc::downgrade(&shared);
    let deck = job.deck;
    // Asked under the state lock, so a newer request or a forget for this
    // deck reaches the model after this one.
    maker.make(
        deck,
        urgent,
        request,
        Box::new(move |event| {
            if let Some(shared) = weak.upgrade() {
                shared.light_event(&job, event);
            }
        }),
    );
}

/// The venue's heads the light model lights, `(fixture:head, position)` in
/// the engine's order. A venue that does not resolve says why: a fixture it
/// cannot read leaves it nothing to light, and that is not the same as no
/// fixtures.
async fn venue_heads(shared: &Shared, venue_id: &str) -> Result<Vec<(String, [f32; 3])>, String> {
    let mut access =
        VenueAccess::<Read>::read(&shared.pool, VenueResource::Venue(venue_id)).await?;
    Ok(
        crate::eval::context::resolve_selection_primitives_with_access(
            &mut access,
            &shared.resources_root,
            &crate::models::selection::Selection::all(),
            crate::eval::context::ProjectorMode::None,
        )
        .await?
        .into_iter()
        .map(|primitive| (primitive.id, primitive.position))
        .collect(),
    )
}

async fn resolve_scene(
    shared: &Shared,
    job: &Job,
) -> Result<(Option<crate::eval::Scene>, DeckMatch), String> {
    let manual = job.pinned.is_some();
    let track_id = match &job.pinned {
        Some(track_id) => Some(track_id.clone()),
        None => match &job.track {
            Some(track) => {
                matching::find_track(
                    &shared.pool,
                    track,
                    job.content_hash.as_deref(),
                    &job.venue_id,
                )
                .await?
            }
            None => None,
        },
    };
    let Some(track_id) = track_id else {
        return Ok((None, DeckMatch::Unmatched));
    };
    let track = crate::database::local::tracks::get_track_by_id(&shared.pool, &track_id)
        .await?
        .ok_or("That track is not in the library")?;
    let scene = deck_scene(shared, &track_id, &job.venue_id).await?;
    let has_score = !scene.is_empty();
    Ok((
        Some(scene),
        DeckMatch::Matched {
            track_id,
            title: track.title.unwrap_or_default(),
            artist: track.artist.unwrap_or_default(),
            has_score,
            manual,
        },
    ))
}

async fn deck_scene(
    shared: &Shared,
    track_id: &str,
    venue_id: &str,
) -> Result<crate::eval::Scene, String> {
    let mut access = VenueAccess::<Read>::read(&shared.pool, VenueResource::Venue(venue_id))
        .await
        .map_err(|error| error.to_string())?;
    let scores =
        crate::database::local::scores::list_scores_for_track(&mut access, track_id).await?;
    drop(access);
    let mut annotations = Vec::new();
    let mut rig = crate::eval::aim::Rig::default();
    for score in scores {
        // Only the clips and the rig are taken from each score: the deck's
        // one scene below samples when its heads are lit.
        let scene = crate::compositor::score_scene(
            &shared.pool,
            &shared.storage,
            &shared.resources_root,
            &shared.controls,
            &score.id,
            None,
            crate::eval::aim::LookAhead::Deferred,
            None,
        )
        .await?;
        if let Some(aimed) = scene.rig() {
            rig.extend(aimed);
        }
        annotations.extend(scene.annotations);
    }
    crate::eval::Scene::new(annotations)
        .with_rig(rig)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests;
