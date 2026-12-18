//! Light made from a song by a worker, an executable of its own that is not
//! part of the app: it is offered wherever one is installed ([`find`]).
//!
//! One thread owns the worker. It starts it when light is first asked about
//! and keeps it running, since loading it takes a while. A deck has one show
//! at a time. One show is begun at a time, a playing deck's first, because
//! hearing a song is the slow part; once its first bar is here the next is
//! begun, and the worker makes them side by side. When a deck moves on, its
//! show is cancelled. A worker that dies is started again by the next request.
//!
//! The light is clips, as a score's are, and they are streamed: each bar's
//! as soon as it is made, so a deck is lit from its first bar while the rest
//! of the song is still being made. The worker keeps a finished show, so its
//! style can change from any beat on.
//!
//! Each show made in one style is kept on disk, named by the song, its grid,
//! the venue's heads, the worker, the model and the style, so the same song in
//! the same venue loads at once the next time.
//!
//! # The protocol
//!
//! The worker reads its stdin and answers on its stdout; stderr is its log. It
//! ends when its stdin does. Every message is a frame: its length as four
//! bytes, little-endian, then that much MessagePack, a map whose `type` names
//! the message. A field whose value is nothing may be left out, and a `type`
//! or a field the reader does not know is skipped.
//!
//! The app says, in [`ToWorker`]:
//!
//! - `hello {protocol_version}`, first. Answered by `ready`.
//! - `generate {id, audio, grid: {beats, downbeats, beats_per_bar}, library,
//!   venue_id, resources_root, cells: [{id: "fixture:head", position}], model,
//!   style}`: light a song. `library` is this app's database and
//!   `resources_root` its resources; `model` is one of `ready`'s.
//! - `update_style {id, style, from}`: make show `id` in `style` from the
//!   first bar that begins at or after beat `from`, or from where it has got
//!   to if that is earlier. Also once it is done.
//! - `cancel {id}`: stop making show `id` and forget it.
//!
//! A style is `{sliders, taste, radius, strength}`, [`LightStyle`]; none is
//! the worker's own choice.
//!
//! The worker answers, in [`FromWorker`]:
//!
//! - `ready {protocol_version, version_hash, models, capabilities:
//!   {streaming, live_style_update, style_clone}, sliders: [{name, low,
//!   high}]}`. `version_hash` changes whenever the same request might be
//!   answered otherwise.
//! - `progress {id, text}`
//! - `clips {id, clips: {"<id>": clip}, from, through}`: the light of beats
//!   `from` to `through`, each clip as a score stores it. Whatever came before
//!   that starts at or after `from` is void.
//! - `done {id}`, `err {id, message}` or `cancelled {id}`.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{mpsc, Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::models::beat_grid::BeatGrid;
use crate::models::perform::{LightSlider, LightStyle};
use crate::storage::StorageRoot;

const PROTOCOL: u32 = 1;
/// Far past any message: a length beyond it is not one.
const LONGEST_FRAME: usize = 64 << 20;
const CACHE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub(crate) type Clips = BTreeMap<String, luma_patterns::Clip>;

/// What a deck asks light for: its song, the song's grid, and the venue's
/// heads, `(fixture:head, position)` in the engine's order.
#[derive(Clone, Debug)]
pub(crate) struct LightRequest {
    pub audio: PathBuf,
    /// The song's audio hash.
    pub hash: String,
    pub grid: BeatGrid,
    pub venue_id: String,
    pub cells: Vec<(String, [f32; 3])>,
    /// The model to make it with, one of [`Offers::models`]; `None` is the
    /// worker's own default.
    pub model: Option<String>,
    /// `None` is the model's own choice.
    pub style: Option<LightStyle>,
}

#[derive(Debug)]
pub(crate) enum LightEvent {
    Progress(String),
    /// The light of beats `from` to `through`. Whatever came before that
    /// starts at or after `from` is void. Light read from disk comes whole.
    Clips {
        clips: Clips,
        from: f64,
        through: f64,
    },
    Done(Result<(), String>),
}

/// Hears of one deck's show until the deck asks for another or is forgotten.
pub(crate) type Reply = Box<dyn FnMut(LightEvent) + Send>;

/// What light can be made with. Empty while that is not known yet.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Offers {
    /// Oldest first.
    pub models: Vec<String>,
    /// What a style's sliders are, in order.
    pub sliders: Vec<LightSlider>,
}

pub(crate) trait MakeLight: Send + Sync {
    /// Light `deck`'s song, in place of what it asked for before. `reply` is
    /// never called before this returns: the caller may hold a lock it takes.
    fn make(&self, deck: u8, urgent: bool, request: LightRequest, reply: Reply);
    /// Make `deck`'s show in another style from the next bar after beat
    /// `from` on. What played before it stays as it was. `reply` hears of it
    /// as it did of the rest.
    fn restyle(&self, deck: u8, style: Option<LightStyle>, from: f64);
    fn forget(&self, deck: u8);
    fn offers(&self) -> Offers;
}

/// `None` when there is no worker.
pub(crate) fn new(storage: &StorageRoot, resources_root: &Path) -> Option<Arc<dyn MakeLight>> {
    let program = find(storage)?;
    log::info!("[light] the worker is {}", program.display());
    let resources = resources_root.to_path_buf();
    let launch = move || start(&program, &resources);
    Some(Arc::new(LightModel::new(
        Box::new(launch),
        storage.luma_db_path(),
        resources_root.to_path_buf(),
        storage.deck_light_dir(),
    )))
}

/// The worker's executable, the first there is of: what `LUMA_LIGHT_BIN`
/// names; `light/luma-model` in the app's storage, where one can be put
/// without touching a signed app; the same in the app's resources; and, for
/// a source build, the one built in a `luma-model` checkout beside this one.
/// The worker finds what else it needs beside itself.
fn find(storage: &StorageRoot) -> Option<PathBuf> {
    let named = std::env::var_os("LUMA_LIGHT_BIN").map(PathBuf::from);
    // Tests bring their own.
    if cfg!(test) {
        return named.filter(|path| path.is_file());
    }
    let name = format!("luma-model{}", std::env::consts::EXE_SUFFIX);
    let stored = storage.path().join("light").join(&name);
    let installed = crate::resources::resource_dir();
    let bundled = installed.as_ref().map(|dir| dir.join("light").join(&name));
    let built = installed.is_none().then(|| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../luma-model/target/release")
            .join(&name)
    });
    [named, Some(stored), bundled, built]
        .into_iter()
        .flatten()
        .find(|path| path.is_file())
}

fn start(program: &Path, resources_root: &Path) -> Result<Link, String> {
    let mut command = crate::runtime::command::command(program);
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    if crate::runtime::ffmpeg::ffmpeg_dir().is_some() {
        command.env("LUMA_FFMPEG", crate::runtime::ffmpeg::ffmpeg_path());
    }
    // The fixtures this app reads, which may be newer than those it shipped with.
    if let Some(root) = crate::resources::fixture_library_root(Some(resources_root)) {
        command.env("LUMA_FIXTURE_LIBRARY_ROOT", root);
    }
    let mut process = command.spawn().map_err(|error| {
        format!(
            "Could not start the light model {}: {error}",
            program.display()
        )
    })?;
    let to = process.stdin.take().ok_or("The light model has no stdin")?;
    let from = process
        .stdout
        .take()
        .ok_or("The light model has no stdout")?;
    Ok(Link {
        to: Box::new(to),
        from: Box::new(from),
        process: Some(process),
    })
}

/// A worker that was started: where it reads, where it answers, and its
/// process, if it is one.
pub(crate) struct Link {
    to: Box<dyn Write + Send>,
    from: Box<dyn Read + Send>,
    process: Option<Child>,
}

pub(crate) type Launch = Box<dyn Fn() -> Result<Link, String> + Send>;

// ---------------------------------------------------------------------------
// The protocol
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ToWorker<'a> {
    Hello {
        protocol_version: u32,
    },
    Generate {
        id: u64,
        audio: &'a Path,
        grid: WireGrid<'a>,
        library: &'a Path,
        venue_id: &'a str,
        resources_root: &'a Path,
        cells: Vec<WireCell<'a>>,
        model: Option<&'a str>,
        style: Option<&'a LightStyle>,
    },
    UpdateStyle {
        id: u64,
        style: Option<&'a LightStyle>,
        from: f64,
    },
    Cancel {
        id: u64,
    },
}

#[derive(Serialize)]
struct WireGrid<'a> {
    beats: &'a [f32],
    downbeats: &'a [f32],
    beats_per_bar: i32,
}

impl<'a> WireGrid<'a> {
    /// A grid with no downbeats counts from its offset, as
    /// [`BeatGrid::timeline`] does.
    fn new(grid: &'a BeatGrid) -> Self {
        Self {
            beats: &grid.beats,
            downbeats: match grid.downbeats.as_slice() {
                [] => std::slice::from_ref(&grid.downbeat_offset),
                downbeats => downbeats,
            },
            beats_per_bar: grid.beats_per_bar,
        }
    }
}

#[derive(Serialize)]
struct WireCell<'a> {
    id: &'a str,
    position: [f32; 3],
}

impl<'a> WireCell<'a> {
    fn new((id, position): &'a (String, [f32; 3])) -> Self {
        Self {
            id,
            position: *position,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum FromWorker {
    Ready(Ready),
    Progress {
        id: u64,
        text: String,
    },
    Clips {
        id: u64,
        clips: Clips,
        from: f64,
        through: f64,
    },
    Done {
        id: u64,
    },
    Err {
        id: u64,
        message: String,
    },
    /// `cancelled`, whose deck has moved on, or something newer than this app.
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Ready {
    protocol_version: u32,
    version_hash: String,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    capabilities: Capabilities,
    #[serde(default)]
    sliders: Vec<LightSlider>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Capabilities {
    live_style_update: bool,
}

fn write_frame(to: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let body = rmp_serde::to_vec_named(message).map_err(io::Error::other)?;
    let mut frame = (body.len() as u32).to_le_bytes().to_vec();
    frame.extend(body);
    to.write_all(&frame)?;
    to.flush()
}

/// The next frame's body, or `None` where the stream ends between two.
fn read_frame(from: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut length = [0; 4];
    match from.read_exact(&mut length) {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        read => read?,
    }
    let length = u32::from_le_bytes(length) as usize;
    if length > LONGEST_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a frame of {length} bytes"),
        ));
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body)?;
    Ok(Some(body))
}

// ---------------------------------------------------------------------------
// The worker's owner
// ---------------------------------------------------------------------------

enum Event {
    /// Someone wants to know what the worker offers.
    Wake,
    Make {
        deck: u8,
        urgent: bool,
        request: Box<LightRequest>,
        reply: Reply,
    },
    Restyle {
        deck: u8,
        style: Option<LightStyle>,
        from: f64,
    },
    Forget {
        deck: u8,
    },
    /// From the worker of `run`.
    Said {
        run: u64,
        message: FromWorker,
    },
    /// The worker of `run` is gone.
    Gone {
        run: u64,
        why: Option<String>,
    },
    Stop,
}

pub(crate) struct LightModel {
    events: mpsc::Sender<Event>,
    offers: Arc<Mutex<Option<Offers>>>,
}

impl LightModel {
    pub(crate) fn new(
        launch: Launch,
        library: PathBuf,
        resources_root: PathBuf,
        cache: PathBuf,
    ) -> Self {
        let (events, inbox) = mpsc::channel();
        let offers = Arc::default();
        let owner = Owner {
            launch,
            library,
            resources_root,
            cache,
            events: events.clone(),
            offers: Arc::clone(&offers),
            worker: None,
            decks: HashMap::new(),
            count: 0,
        };
        std::thread::spawn(move || owner.run(&inbox));
        Self { events, offers }
    }

    fn send(&self, event: Event) {
        let _ = self.events.send(event);
    }
}

impl Drop for LightModel {
    fn drop(&mut self) {
        self.send(Event::Stop);
    }
}

impl MakeLight for LightModel {
    fn make(&self, deck: u8, urgent: bool, request: LightRequest, reply: Reply) {
        self.send(Event::Make {
            deck,
            urgent,
            request: Box::new(request),
            reply,
        });
    }

    fn restyle(&self, deck: u8, style: Option<LightStyle>, from: f64) {
        self.send(Event::Restyle { deck, style, from });
    }

    fn forget(&self, deck: u8) {
        self.send(Event::Forget { deck });
    }

    fn offers(&self) -> Offers {
        let mut offers = self.offers.lock().expect("light model poisoned");
        offers
            .get_or_insert_with(|| {
                self.send(Event::Wake);
                Offers::default()
            })
            .clone()
    }
}

struct Worker {
    run: u64,
    to: Box<dyn Write + Send>,
    process: Option<Child>,
    /// What it answered to `hello`, once it has.
    ready: Option<Ready>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(process) = &mut self.process {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

/// Say something to the worker, if there is one. That it is gone is heard from
/// the thread that listens to it.
fn tell(worker: &mut Option<Worker>, message: &ToWorker) {
    if let Some(worker) = worker {
        if let Err(error) = write_frame(&mut worker.to, message) {
            log::warn!("[light] the worker did not hear: {error}");
        }
    }
}

struct Deck {
    /// When it asked, among all that did.
    asked: u64,
    urgent: bool,
    request: LightRequest,
    reply: Reply,
    show: Show,
}

enum Show {
    /// To be read from disk or asked of the worker.
    Waiting,
    /// The worker's show `id`.
    Asked {
        id: u64,
        /// Its first bar is here.
        begun: bool,
        done: bool,
        made: Clips,
        /// Where to keep it, while it is all in one style.
        keep: Option<PathBuf>,
    },
    /// The worker has nothing of it: it was read from disk, or failed.
    Over,
}

struct Owner {
    launch: Launch,
    library: PathBuf,
    resources_root: PathBuf,
    cache: PathBuf,
    /// For the threads that listen to the workers.
    events: mpsc::Sender<Event>,
    offers: Arc<Mutex<Option<Offers>>>,
    worker: Option<Worker>,
    decks: HashMap<u8, Deck>,
    /// Numbers workers, requests and shows.
    count: u64,
}

impl Owner {
    fn run(mut self, inbox: &mpsc::Receiver<Event>) {
        while let Ok(event) = inbox.recv() {
            if matches!(event, Event::Stop) {
                return;
            }
            self.take(event);
            self.begin_next();
        }
    }

    fn number(&mut self) -> u64 {
        self.count += 1;
        self.count
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Wake => self.start(),
            Event::Make {
                deck,
                urgent,
                request,
                reply,
            } => {
                self.forget(deck);
                let deck_asks = Deck {
                    asked: self.number(),
                    urgent,
                    request: *request,
                    reply,
                    show: Show::Waiting,
                };
                self.decks.insert(deck, deck_asks);
            }
            Event::Restyle { deck, style, from } => self.restyle(deck, style, from),
            Event::Forget { deck } => self.forget(deck),
            Event::Said { run, message } => {
                if self.worker.as_ref().is_some_and(|worker| worker.run == run) {
                    self.hear(message);
                }
            }
            Event::Gone { run, why } => {
                if self.worker.as_ref().is_some_and(|worker| worker.run == run) {
                    self.lose(why.as_deref());
                }
            }
            Event::Stop => unreachable!("the loop ends on it"),
        }
    }

    fn forget(&mut self, deck: u8) {
        if let Some(Deck {
            show: Show::Asked { id, .. },
            ..
        }) = self.decks.remove(&deck)
        {
            tell(&mut self.worker, &ToWorker::Cancel { id });
        }
    }

    fn restyle(&mut self, deck: u8, style: Option<LightStyle>, from: f64) {
        let live = self
            .worker
            .as_ref()
            .and_then(|worker| worker.ready.as_ref())
            .is_some_and(|ready| ready.capabilities.live_style_update);
        let Some(asks) = self.decks.get_mut(&deck) else {
            return;
        };
        asks.request.style.clone_from(&style);
        match &mut asks.show {
            Show::Waiting => {}
            Show::Asked { id, done, keep, .. } if live => {
                // Part of it is in the style it had.
                (*done, *keep) = (false, None);
                let style = style.as_ref();
                let update = ToWorker::UpdateStyle {
                    id: *id,
                    style,
                    from,
                };
                tell(&mut self.worker, &update);
            }
            // Made again from the start, which the worker does much faster
            // than it plays.
            show => {
                let show = std::mem::replace(show, Show::Waiting);
                if let Show::Asked { id, .. } = show {
                    tell(&mut self.worker, &ToWorker::Cancel { id });
                }
            }
        }
    }

    /// Start the worker, if there is none.
    fn start(&mut self) {
        if self.worker.is_some() {
            return;
        }
        let Link { to, from, process } = match (self.launch)() {
            Ok(link) => link,
            Err(message) => return self.refuse(&message),
        };
        let (run, events) = (self.number(), self.events.clone());
        std::thread::spawn(move || listen(run, from, &events));
        self.worker = Some(Worker {
            run,
            to,
            process,
            ready: None,
        });
        let hello = ToWorker::Hello {
            protocol_version: PROTOCOL,
        };
        tell(&mut self.worker, &hello);
    }

    /// Every deck waiting for light is told why it gets none.
    fn refuse(&mut self, message: &str) {
        log::warn!("[light] {message}");
        for deck in self.decks.values_mut() {
            if matches!(deck.show, Show::Waiting) {
                deck.show = Show::Over;
                (deck.reply)(LightEvent::Done(Err(message.to_owned())));
            }
        }
    }

    /// The worker is gone, with every show it had.
    fn lose(&mut self, why: Option<&str>) {
        let ready = self.worker.take().is_some_and(|w| w.ready.is_some());
        let message = match why {
            Some(why) => format!("The light model stopped: {why}"),
            None => "The light model stopped".to_owned(),
        };
        for deck in self.decks.values_mut() {
            if let Show::Asked { done, .. } = deck.show {
                deck.show = Show::Over;
                if !done {
                    (deck.reply)(LightEvent::Done(Err(message.clone())));
                }
            }
        }
        // One that never got ready would not the next time either.
        if !ready {
            self.refuse(&message);
        }
    }

    /// Begin the next deck's show, unless the worker is still hearing one.
    fn begin_next(&mut self) {
        while !self
            .decks
            .values()
            .any(|deck| matches!(deck.show, Show::Asked { begun: false, .. }))
        {
            let next = self
                .decks
                .iter()
                .filter(|(_, deck)| matches!(deck.show, Show::Waiting))
                .min_by_key(|(_, deck)| (!deck.urgent, deck.asked));
            let Some((&next, _)) = next else {
                return;
            };
            match self.worker.as_ref().map(|worker| {
                worker
                    .ready
                    .as_ref()
                    .map(|ready| ready.version_hash.clone())
            }) {
                // Once it is ready, this is tried again.
                Some(None) => return,
                Some(Some(version)) => self.begin(next, &version),
                None => return self.start(),
            }
        }
    }

    fn begin(&mut self, next: u8, version: &str) {
        let id = self.number();
        let deck = self.decks.get_mut(&next).expect("it is waiting");
        let out = self
            .cache
            .join(format!("{}.json", key(&deck.request, version)));
        if let Some(clips) = read(&out) {
            deck.show = Show::Over;
            (deck.reply)(LightEvent::Clips {
                clips,
                from: 0.,
                through: f64::INFINITY,
            });
            (deck.reply)(LightEvent::Done(Ok(())));
            return;
        }
        deck.show = Show::Asked {
            id,
            begun: false,
            done: false,
            made: Clips::new(),
            keep: Some(out),
        };
        let request = &deck.request;
        let generate = ToWorker::Generate {
            id,
            audio: &request.audio,
            grid: WireGrid::new(&request.grid),
            library: &self.library,
            venue_id: &request.venue_id,
            resources_root: &self.resources_root,
            cells: request.cells.iter().map(WireCell::new).collect(),
            model: request.model.as_deref(),
            style: request.style.as_ref(),
        };
        tell(&mut self.worker, &generate);
    }

    fn hear(&mut self, message: FromWorker) {
        let (id, message) = match message {
            FromWorker::Ready(ready) => return self.meet(ready),
            FromWorker::Other => return,
            FromWorker::Progress { id, text } => (id, LightEvent::Progress(text)),
            FromWorker::Clips {
                id,
                clips,
                from,
                through,
            } => (
                id,
                LightEvent::Clips {
                    clips,
                    from,
                    through,
                },
            ),
            FromWorker::Done { id } => (id, LightEvent::Done(Ok(()))),
            FromWorker::Err { id, message } => (id, LightEvent::Done(Err(message))),
        };
        // A show no deck has any more was cancelled.
        let deck = self
            .decks
            .values_mut()
            .find(|deck| matches!(deck.show, Show::Asked { id: of, .. } if of == id));
        let Some(Deck { show, reply, .. }) = deck else {
            return;
        };
        let Show::Asked {
            begun,
            done,
            made,
            keep,
            ..
        } = show
        else {
            return;
        };
        match &message {
            LightEvent::Progress(_) => {}
            LightEvent::Clips { clips, from, .. } => {
                *begun = true;
                made.retain(|_, clip| clip.start < *from);
                made.extend(clips.clone());
            }
            LightEvent::Done(Ok(())) => {
                (*begun, *done) = (true, true);
                // Kept before it is said to be done, so asking again reads it.
                if let Some(out) = keep.take() {
                    if let Err(error) = store(&self.cache, &out, made) {
                        log::warn!("[light] could not keep {}: {error}", out.display());
                    }
                }
            }
            LightEvent::Done(Err(_)) => *show = Show::Over,
        }
        reply(message);
    }

    /// The worker is ready, if it speaks as this app does.
    fn meet(&mut self, ready: Ready) {
        if ready.protocol_version != PROTOCOL {
            self.worker = None;
            return self.refuse(&format!(
                "The light model speaks version {} of its protocol, and this Luma version {PROTOCOL}",
                ready.protocol_version
            ));
        }
        *self.offers.lock().expect("light model poisoned") = Some(Offers {
            models: ready.models.clone(),
            sliders: ready.sliders.clone(),
        });
        if let Some(worker) = &mut self.worker {
            worker.ready = Some(ready);
        }
    }
}

/// Pass on what the worker of `run` says until it is gone.
fn listen(run: u64, from: impl Read, events: &mpsc::Sender<Event>) {
    let mut from = BufReader::new(from);
    let why = loop {
        match read_frame(&mut from) {
            Ok(Some(body)) => match rmp_serde::from_slice(&body) {
                Ok(message) => {
                    if events.send(Event::Said { run, message }).is_err() {
                        return;
                    }
                }
                Err(error) => log::warn!("[light] the worker said something else: {error}"),
            },
            Ok(None) => break None,
            Err(error) => break Some(error.to_string()),
        }
    };
    let _ = events.send(Event::Gone { run, why });
}

// ---------------------------------------------------------------------------
// Light kept on disk
// ---------------------------------------------------------------------------

fn key(request: &LightRequest, version: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(request.hash.as_bytes());
    hasher.update([0]);
    hasher.update(json!(WireGrid::new(&request.grid)).to_string().as_bytes());
    for (id, position) in &request.cells {
        hasher.update(id.as_bytes());
        hasher.update([0]);
        for axis in position {
            hasher.update(axis.to_le_bytes());
        }
    }
    hasher.update(version.as_bytes());
    hasher.update(json!([request.model, request.style]).to_string().as_bytes());
    format!("{:x}", hasher.finalize())[..32].to_string()
}

/// Keep `clips` at `out` in `cache`, whole or not at all, and make room for
/// them.
fn store(cache: &Path, out: &Path, clips: &Clips) -> Result<(), String> {
    let part = out.with_extension("part");
    let json = serde_json::to_vec(clips).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(cache).map_err(|error| error.to_string())?;
    std::fs::write(&part, json).map_err(|error| error.to_string())?;
    std::fs::rename(&part, out).map_err(|error| error.to_string())?;
    crate::perform::deck_media::evict(cache, out, &Default::default(), CACHE_BYTES);
    Ok(())
}

/// The clips kept at `out`; `None` when there are none to read, so they are
/// made again.
fn read(out: &Path) -> Option<Clips> {
    let bytes = std::fs::read(out).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(clips) => {
            crate::perform::deck_media::mark_used(out);
            Some(clips)
        }
        Err(error) => {
            log::warn!("[light] {} is not clips: {error}", out.display());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{PipeReader, PipeWriter};
    use std::sync::Weak;
    use std::time::Duration;

    use serde_json::Value;

    use super::*;

    const PATIENCE: Duration = Duration::from_secs(30);

    /// A worker in a thread, on pipes. It makes two bars of a song: both at
    /// once, or for a song named `slow…` one, and for one named `mute…` none,
    /// until [`Stub::finish`]. At one named `die…` it ends.
    struct Stub {
        dir: tempfile::TempDir,
        /// Everything the workers were told, in order.
        told: Arc<Mutex<mpsc::Receiver<Value>>>,
        tell: mpsc::Sender<Value>,
        /// Where the last worker started answers, while it runs.
        out: Arc<Mutex<Weak<Mutex<PipeWriter>>>>,
        heard: mpsc::Receiver<(String, LightEvent)>,
        hear: mpsc::Sender<(String, LightEvent)>,
        ready: Value,
    }

    fn bar(id: &Value, song: &str, from: u32) -> Value {
        let clip = json!({
            "name": song, "start": from, "duration": 4.0, "seed": from,
            "graph": {"version": 5, "nodes": {
                "n0": {"kind": "color", "inputs": {"color": [1.0, 0.5, 0.0]}}}},
        });
        let clips = json!({ format!("bar{}", from / 4): clip });
        json!({ "type": "clips", "id": id, "clips": clips, "from": from, "through": from + 4 })
    }

    fn serve(
        requests: &mut PipeReader,
        out: &Mutex<PipeWriter>,
        told: &mpsc::Sender<Value>,
        ready: &Value,
    ) {
        while let Some(body) = read_frame(requests).unwrap() {
            let request: Value = rmp_serde::from_slice(&body).unwrap();
            let id = request["id"].clone();
            let mut answers = Vec::new();
            match request["type"].as_str().unwrap() {
                "hello" => answers.push(ready.clone()),
                "generate" => {
                    let song = request["audio"].as_str().unwrap().replace("/songs/", "");
                    if song.starts_with("die") {
                        told.send(request).unwrap();
                        break;
                    }
                    answers.push(json!({ "type": "progress", "id": id, "text": "Listening" }));
                    if !song.starts_with("mute") {
                        answers.push(bar(&id, &song, 0));
                        if !song.starts_with("slow") {
                            answers.push(bar(&id, &song, 4));
                            answers.push(json!({ "type": "done", "id": id }));
                        }
                    }
                }
                "update_style" => {
                    answers.push(bar(&id, "restyled", 4));
                    answers.push(json!({ "type": "done", "id": id }));
                }
                _ => answers.push(json!({ "type": "cancelled", "id": id })),
            }
            told.send(request).unwrap();
            for answer in answers {
                write_frame(&mut *out.lock().unwrap(), &answer).unwrap();
            }
        }
    }

    impl Stub {
        fn new() -> Self {
            let (tell, told) = mpsc::channel();
            let (hear, heard) = mpsc::channel();
            Self {
                dir: tempfile::tempdir().unwrap(),
                told: Arc::new(Mutex::new(told)),
                tell,
                out: Arc::default(),
                heard,
                hear,
                ready: json!({
                    "type": "ready", "protocol_version": PROTOCOL, "version_hash": "stub",
                    "models": ["first", "second"],
                    "capabilities": {"streaming": true, "live_style_update": true, "style_clone": true},
                    "sliders": [{"name": "warmth", "low": -1.0, "high": 1.0}],
                }),
            }
        }

        fn model(&self) -> LightModel {
            let (last, tell, ready) = (self.out.clone(), self.tell.clone(), self.ready.clone());
            let launch = move || {
                let (mut requests, to) = io::pipe().unwrap();
                let (from, answers) = io::pipe().unwrap();
                let out = Arc::new(Mutex::new(answers));
                *last.lock().unwrap() = Arc::downgrade(&out);
                let (tell, ready) = (tell.clone(), ready.clone());
                std::thread::spawn(move || serve(&mut requests, &out, &tell, &ready));
                Ok(Link {
                    to: Box::new(to),
                    from: Box::new(from),
                    process: None,
                })
            };
            LightModel::new(
                Box::new(launch),
                self.dir.path().join("luma.db"),
                self.dir.path().join("resources"),
                self.dir.path().join("light"),
            )
        }

        fn ask(&self, model: &LightModel, deck: u8, song: &str) {
            self.ask_with(model, deck, false, request(song));
        }

        fn ask_with(&self, model: &LightModel, deck: u8, urgent: bool, request: LightRequest) {
            let (hear, song) = (self.hear.clone(), request.hash.clone());
            let reply = move |event| drop(hear.send((song.clone(), event)));
            model.make(deck, urgent, request, Box::new(reply));
        }

        /// What the worker is told next, but for `hello`.
        fn told(&self) -> Value {
            let told = self.told.lock().unwrap();
            loop {
                let request = told.recv_timeout(PATIENCE).expect("the worker is told");
                if request["type"] != "hello" {
                    return request;
                }
            }
        }

        fn told_nothing(&self) -> bool {
            let told = self.told.lock().unwrap();
            told.try_iter().all(|request| request["type"] == "hello")
        }

        /// The song the worker is asked to light next.
        fn asked(&self) -> String {
            let told = self.told();
            assert_eq!(told["type"], "generate", "{told}");
            told["audio"].as_str().unwrap().replace("/songs/", "")
        }

        /// Have the worker make the rest of show `id`.
        fn finish(&self, id: &Value) {
            let out = self.out.lock().unwrap().upgrade().expect("it runs");
            let mut out = out.lock().unwrap();
            write_frame(&mut *out, &bar(id, "rest", 4)).unwrap();
            write_frame(&mut *out, &json!({ "type": "done", "id": id })).unwrap();
        }

        fn next(&self) -> (String, LightEvent) {
            self.heard.recv_timeout(PATIENCE).expect("an event")
        }

        /// The next clips: their song, and from and through where.
        fn clips(&self) -> (String, Clips, f64, f64) {
            loop {
                match self.next() {
                    (
                        song,
                        LightEvent::Clips {
                            clips,
                            from,
                            through,
                        },
                    ) => return (song, clips, from, through),
                    (_, LightEvent::Progress(_)) => {}
                    (song, LightEvent::Done(outcome)) => panic!("{song} done: {outcome:?}"),
                }
            }
        }

        /// Hear until a show is done: its song, and what it came to.
        fn done(&self) -> (String, Result<Clips, String>) {
            let mut made: HashMap<String, Clips> = HashMap::new();
            loop {
                match self.next() {
                    (song, LightEvent::Done(outcome)) => {
                        let clips = made.remove(&song).unwrap_or_default();
                        return (song, outcome.map(|()| clips));
                    }
                    (song, LightEvent::Clips { clips, from, .. }) => {
                        let made = made.entry(song).or_default();
                        made.retain(|_, clip| clip.start < from);
                        made.extend(clips);
                    }
                    (_, LightEvent::Progress(_)) => {}
                }
            }
        }
    }

    fn request(song: &str) -> LightRequest {
        LightRequest {
            audio: PathBuf::from("/songs").join(song),
            hash: song.into(),
            grid: BeatGrid {
                beats: vec![0.5, 1.0, 1.5, 2.0],
                downbeats: vec![],
                bpm: 120.,
                downbeat_offset: 0.5,
                beats_per_bar: 4,
            },
            venue_id: "venue".into(),
            cells: vec![
                ("par:0".into(), [0., 1., 2.]),
                ("par:1".into(), [1., 1., 2.]),
            ],
            model: None,
            style: None,
        }
    }

    fn warm() -> LightStyle {
        LightStyle {
            sliders: Some(vec![0.75]),
            radius: 1.,
            ..Default::default()
        }
    }

    #[test]
    fn a_frame_is_its_length_and_a_map_with_a_type() {
        let mut out = Vec::new();
        write_frame(&mut out, &ToWorker::Cancel { id: 7 }).unwrap();
        assert_eq!(out[..4], (out.len() as u32 - 4).to_le_bytes());
        let mut from = out.as_slice();
        let body = read_frame(&mut from).unwrap().unwrap();
        let said: Value = rmp_serde::from_slice(&body).unwrap();
        assert_eq!(said, json!({ "type": "cancel", "id": 7 }));
        assert!(read_frame(&mut from).unwrap().is_none(), "nothing more");

        assert!(read_frame(&mut &out[..6]).is_err(), "cut short");
        assert!(
            read_frame(&mut [255; 8].as_slice()).is_err(),
            "no such length"
        );
    }

    #[test]
    fn a_request_says_everything_about_the_show() {
        let stub = Stub::new();
        let model = stub.model();
        let asks = LightRequest {
            model: Some("first".into()),
            style: Some(warm()),
            ..request("song")
        };
        stub.ask_with(&model, 1, false, asks);
        let told = stub.told();
        assert_eq!(
            told["grid"],
            json!({ "beats": [0.5, 1.0, 1.5, 2.0], "downbeats": [0.5], "beats_per_bar": 4 }),
            "with no downbeats, bars count from the offset"
        );
        assert_eq!(
            told["cells"][1],
            json!({ "id": "par:1", "position": [1.0, 1.0, 2.0] })
        );
        assert_eq!(told["style"], json!({ "sliders": [0.75], "radius": 1.0 }));
        assert_eq!(
            (&told["model"], &told["venue_id"]),
            (&json!("first"), &json!("venue"))
        );
        assert!(told["library"].as_str().unwrap().ends_with("luma.db"));
    }

    #[test]
    fn what_the_worker_offers_is_known_once_it_is_ready() {
        let stub = Stub::new();
        let model = stub.model();
        assert_eq!(model.offers(), Offers::default(), "not yet");
        // It is ready by the time it has made something.
        stub.ask(&model, 1, "song");
        stub.done().1.unwrap();
        let offers = model.offers();
        assert_eq!(offers.models, ["first", "second"]);
        assert_eq!(offers.sliders[0].name, "warmth");
        assert_eq!(offers.sliders[0].middle(), 0.);
    }

    #[test]
    fn the_newest_request_of_each_deck_wins_and_a_playing_deck_goes_first() {
        let stub = Stub::new();
        let model = stub.model();
        stub.ask(&model, 9, "mute");
        let mute = stub.told()["id"].clone();

        stub.ask(&model, 1, "a");
        stub.ask(&model, 1, "b");
        stub.ask(&model, 2, "c");
        stub.ask(&model, 3, "d");
        model.forget(3);
        stub.ask_with(&model, 4, true, request("e"));
        stub.finish(&mute);

        let answered: Vec<String> = (0..4)
            .map(|_| {
                let (song, outcome) = stub.done();
                assert_eq!(outcome.unwrap().len(), if song == "mute" { 1 } else { 2 });
                song
            })
            .collect();
        assert_eq!(answered, ["mute", "e", "b", "c"]);
        assert_eq!([stub.asked(), stub.asked(), stub.asked()], ["e", "b", "c"]);
        assert!(stub.told_nothing(), "a and d were never asked for");
    }

    #[test]
    fn a_show_begins_while_another_is_still_being_made() {
        let stub = Stub::new();
        let model = stub.model();
        stub.ask(&model, 1, "slow");
        let slow = stub.told()["id"].clone();
        let (_, clips, from, through) = stub.clips();
        assert_eq!(clips.keys().collect::<Vec<_>>(), ["bar0"]);
        assert_eq!((from, through), (0., 4.), "the first bar, before the rest");

        stub.ask(&model, 2, "quick");
        assert_eq!(stub.done().0, "quick");
        stub.finish(&slow);
        let (song, rest) = stub.done();
        assert_eq!(song, "slow");
        assert_eq!(rest.unwrap().keys().collect::<Vec<_>>(), ["bar1"]);
    }

    #[test]
    fn a_deck_that_moves_on_cancels_its_show_and_hears_no_more_of_it() {
        let stub = Stub::new();
        let model = stub.model();
        stub.ask(&model, 1, "slow");
        let slow = stub.told()["id"].clone();
        stub.clips();

        stub.ask(&model, 1, "next");
        assert_eq!(stub.told(), json!({ "type": "cancel", "id": slow }));
        stub.finish(&slow);
        assert_eq!(stub.done().0, "next");
        let next = stub.told()["id"].clone();
        model.forget(1);
        assert_eq!(stub.told(), json!({ "type": "cancel", "id": next }));
        assert!(stub.heard.try_recv().is_err());
    }

    #[test]
    fn a_worker_that_dies_starts_again_for_the_next_request() {
        let stub = Stub::new();
        let model = stub.model();
        stub.ask(&model, 1, "die");
        assert!(stub.done().1.is_err(), "the deck is told");
        stub.ask(&model, 1, "song");
        let (song, outcome) = stub.done();
        assert_eq!((song.as_str(), outcome.is_ok()), ("song", true));
    }

    #[test]
    fn a_worker_that_speaks_another_version_is_turned_down() {
        let mut stub = Stub::new();
        stub.ready["protocol_version"] = json!(PROTOCOL + 1);
        let model = stub.model();
        stub.ask(&model, 1, "song");
        let why = stub.done().1.unwrap_err();
        assert!(why.contains("version"), "{why}");
        assert!(stub.told_nothing());
    }

    #[test]
    fn light_made_once_is_read_from_disk_after() {
        let stub = Stub::new();
        let model = stub.model();
        stub.ask(&model, 1, "song");
        let made = stub.done().1.unwrap();
        assert_eq!(stub.asked(), "song");

        stub.ask(&model, 2, "song");
        assert_eq!(stub.done().1.unwrap(), made);
        let later = stub.model();
        stub.ask(&later, 1, "song");
        assert_eq!(stub.done().1.unwrap(), made);
        assert!(stub.told_nothing());

        // Another rig, model or style is another show.
        let mut others = [request("song"), request("song"), request("song")];
        others[0].cells.pop();
        others[1].model = Some("first".into());
        others[2].style = Some(warm());
        for other in others {
            stub.ask_with(&later, 1, false, other);
            stub.done().1.unwrap();
            while stub.told()["type"] != "generate" {}
        }
    }

    #[test]
    fn a_finished_show_changes_style_from_a_beat_on() {
        let stub = Stub::new();
        let model = stub.model();
        stub.ask(&model, 1, "song");
        stub.done().1.unwrap();
        let id = stub.told()["id"].clone();

        model.restyle(1, Some(warm()), 3.5);
        let told = stub.told();
        assert_eq!(
            told,
            json!({ "type": "update_style", "id": id, "style": warm(), "from": 3.5 })
        );
        let (_, clips, from, _) = stub.clips();
        assert_eq!((from, clips["bar1"].name.as_str()), (4., "restyled"));
        assert!(matches!(stub.next().1, LightEvent::Done(Ok(()))));

        // Half of it is in another style, so it is not the song's show in
        // this one, nor does the plain one change.
        for (style, second) in [(Some(warm()), "song"), (None, "song")] {
            let asks = LightRequest {
                style,
                ..request("song")
            };
            stub.ask_with(&model, 2, false, asks);
            assert_eq!(stub.done().1.unwrap()["bar1"].name, second);
        }
    }

    #[test]
    fn a_show_read_from_disk_is_made_again_in_another_style() {
        let stub = Stub::new();
        let before = stub.model();
        stub.ask(&before, 1, "song");
        stub.done().1.unwrap();
        stub.asked();

        let model = stub.model();
        stub.ask(&model, 1, "song");
        stub.done().1.unwrap();
        model.restyle(1, Some(warm()), 100.);
        let told = stub.told();
        assert_eq!(
            (&told["type"], &told["style"]),
            (&json!("generate"), &json!(warm()))
        );
        let (_, _, from, _) = stub.clips();
        assert_eq!(from, 0., "whole");
    }

    /// The installed worker, on a song and a venue of a real library:
    ///
    /// ```sh
    /// LUMA_LIGHT_BIN=…/luma-model LIGHT_LIBRARY=…/com.luma.luma \
    ///   LIGHT_TRACK="Title" LIGHT_VENUE=name \
    ///   cargo test --release the_installed_worker -- --ignored --nocapture
    /// ```
    #[tokio::test]
    #[ignore = "needs a worker and a library"]
    async fn the_installed_worker_lights_a_song() {
        use crate::database::local::venue_access::{Read, VenueAccess, VenueResource};
        use crate::eval::context::{resolve_selection_primitives_with_access, ProjectorMode};
        use std::time::Instant;

        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
        let library = PathBuf::from(var("LIGHT_LIBRARY")).join("luma.db");
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&library)
            .read_only(true);
        let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
        let (audio, hash, beats, downbeats, beats_per_bar): (String, String, String, String, i32) =
            sqlx::query_as(
                "SELECT t.file_path, t.track_hash, b.beats_json, b.downbeats_json, b.beats_per_bar
                 FROM tracks t JOIN track_beats b ON b.track_id = t.id WHERE t.title = ?",
            )
            .bind(var("LIGHT_TRACK"))
            .fetch_one(&pool)
            .await
            .unwrap();
        let venue_id: String = sqlx::query_scalar("SELECT id FROM venues WHERE name = ?")
            .bind(var("LIGHT_VENUE"))
            .fetch_one(&pool)
            .await
            .unwrap();
        let resources = crate::resources::source_resources_root().unwrap();
        let mut access = VenueAccess::<Read>::read(&pool, VenueResource::Venue(&venue_id))
            .await
            .unwrap();
        let cells = resolve_selection_primitives_with_access(
            &mut access,
            &resources,
            &crate::models::selection::Selection::all(),
            ProjectorMode::One,
        )
        .await
        .unwrap();
        let request = LightRequest {
            audio: audio.into(),
            hash,
            grid: BeatGrid {
                beats: serde_json::from_str(&beats).unwrap(),
                downbeats: serde_json::from_str(&downbeats).unwrap(),
                bpm: 0.,
                downbeat_offset: 0.,
                beats_per_bar,
            },
            venue_id,
            cells: cells.into_iter().map(|c| (c.id, c.position)).collect(),
            model: None,
            style: None,
        };

        let stub = Stub::new();
        let storage = StorageRoot::from_path(stub.dir.path().into());
        let program = find(&storage).expect("LUMA_LIGHT_BIN names a worker");
        let root = resources.clone();
        let model = LightModel::new(
            Box::new(move || start(&program, &root)),
            library,
            resources,
            stub.dir.path().join("light"),
        );
        // Luma plays a score without the clips that fail its checks.
        let checked = |clips: &Clips| {
            let base = luma_patterns::standard_library();
            let failed: Vec<_> = clips
                .iter()
                .filter_map(|(id, clip)| luma_patterns::Score::validate_clip(&base, id, clip).err())
                .collect();
            println!("{} of {} clips would not play", failed.len(), clips.len());
            for error in &failed {
                println!("  {error}");
            }
        };

        let began = Instant::now();
        stub.ask_with(&model, 1, true, request.clone());
        let (_, mut made, from, mut reached) = stub.clips();
        println!(
            "first bar after {:?}, offers {:?}",
            began.elapsed(),
            model.offers()
        );
        assert_eq!((from, reached), (0., 4.));
        let mut bars = 1;
        loop {
            match stub.next().1 {
                LightEvent::Clips {
                    clips,
                    from,
                    through,
                } => {
                    assert_eq!(from, reached, "bar after bar");
                    (reached, bars) = (through, bars + 1);
                    made.extend(clips);
                }
                LightEvent::Progress(_) => {}
                LightEvent::Done(outcome) => {
                    outcome.unwrap();
                    break;
                }
            }
        }
        println!(
            "{} clips over {bars} bars after {:?}",
            made.len(),
            began.elapsed()
        );
        checked(&made);

        // A slider moves in the middle of the song.
        let sliders = model.offers().sliders;
        let style = LightStyle {
            sliders: Some(sliders.iter().map(|slider| slider.low).collect()),
            radius: 1.,
            ..Default::default()
        };
        let playing = (f64::from(bars) / 8.).floor() * 4. + 1.5;
        let began = Instant::now();
        model.restyle(1, Some(style), playing);
        let (_, clips, from, _) = stub.clips();
        println!("restyled from beat {from} after {:?}", began.elapsed());
        assert_eq!(from, playing + 2.5, "from the next bar");
        checked(&clips);

        // The deck moves on while the rest is being made.
        model.forget(1);
        let began = Instant::now();
        let other = LightRequest {
            style: None,
            hash: "again".into(),
            ..request
        };
        stub.ask_with(&model, 1, true, other);
        loop {
            if let (song, LightEvent::Clips { from, .. }) = stub.next() {
                if song == "again" {
                    println!("and the next show after {:?}", began.elapsed());
                    assert_eq!(from, 0.);
                    return;
                }
            }
        }
    }
}
