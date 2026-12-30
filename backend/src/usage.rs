//! Anonymous usage data: what people do in the app and by which hand, what
//! hardware it runs on, and everything that fails, sent to PostHog so the
//! people who build Luma can see where it goes wrong and where people stop.
//!
//! What can be sent is this file. An [`Event`] is a fixed name with
//! properties that are words the code spells ([`Value::Fixed`]), flags and
//! counts. The only other text is a [`Device`] string (a GPU or computer
//! model, an OS version, a source file, a Python exception's class), and
//! nothing a person typed, named or opened fits in any of them. There is no
//! account id and no email: an install is a random id, forgotten when the
//! switch goes off.
//!
//! Failures arrive four ways. A command the app ran reports its own
//! ([`Event::command_failed`]); the analysis steps, the Python setup and the
//! agent's cells say why they failed ([`failure`]); every other warning and
//! error is counted by the line that logged it ([`log`]); and a panic, or a
//! process that ended without quitting, is told by the next launch.
//!
//! Nothing is sent from a host that did not arm it
//! ([`crate::boot::Boot::usage`]): a debug build, a run with the cloud off,
//! the CLI and the tests. Armed, it is sent unless the person turned it off
//! in Settings ([`crate::settings::key::USAGE_DATA`]); the terms say so.
//!
//! [`Usage::record`] never waits: it is a `try_send` on a bounded channel. A
//! batch that fails or times out is dropped, not retried.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value as Json};
use sqlx::SqlitePool;
use tokio::sync::{mpsc, oneshot};

use crate::database::local::settings as db;
use crate::settings::key;

pub mod failure;
pub mod log;
mod machine;

pub(crate) use machine::ram_gb;

use failure::Failure;

/// How many events wait behind a send. Past it the oldest is dropped: a
/// machine that is offline for a week must not grow a week of events.
const QUEUE_CAP: usize = 256;
/// The most one request carries.
const BATCH: usize = 64;
/// How long events gather before they are sent together.
const FLUSH_EVERY: Duration = Duration::from_secs(10);
/// How long a send may take before its batch is given up.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// How long quitting waits for the last events to go.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(1);
/// How many times a run sends one [`Repeat::Fold`] event. A warning logged on
/// every frame is the same news the hundredth time.
const FOLDS_A_RUN: u32 = 100;

/// The random id of this install, made when the switch goes on.
const INSTALL_ID: &str = "usage_install_id";
/// Where what ended a run is left for the pump to send, one JSON object a
/// line: a panic, or a library that did not open.
const NOTES_FILE: &str = "last-crash.json";
/// The most the notes may grow to while nothing reads them.
const NOTES_CAP: u64 = 8 * 1024;
/// There while the app runs, holding its version. Found at launch, it means
/// the last run ended without quitting.
const RUNNING_FILE: &str = "running";

/// One property's value. There is no variant for arbitrary text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Value {
    /// A word the code spells: a reason, an engine, a control's fixed label.
    Fixed(&'static str),
    Flag(bool),
    Count(u32),
    Device(Device),
}

/// Text the machine or a program reports about itself, cut to a short run of
/// plain characters: a model, a version, a source file, an exception's class,
/// a method's name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Device(String);

impl Device {
    const MAX: usize = 64;

    #[must_use]
    pub fn new(text: &str) -> Self {
        let kept: String = text
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || " .,_()+-/".contains(*c))
            .take(Self::MAX)
            .collect();
        Self(kept.trim().to_owned())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What the machine is, coarsely: enough to say which hardware the app runs
/// on, and nothing that names the machine or its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hardware {
    pub os_version: Device,
    /// The computer's model where the system names one (`Mac14,7`).
    pub model: Option<Device>,
    pub cpu_cores: u32,
    /// Whole gigabytes; 0 where it could not be read.
    pub ram_gb: u32,
    /// The display the window opened on, in physical pixels.
    pub display: (u32, u32),
    /// That display's scale factor, in hundredths.
    pub display_scale: u32,
}

impl Hardware {
    /// Read this machine. A few system calls and, on Linux, two small files:
    /// call it off the UI thread.
    #[must_use]
    pub fn read(display: (u32, u32), display_scale: f64) -> Self {
        Self {
            os_version: machine::os_version(),
            model: machine::model(),
            cpu_cores: std::thread::available_parallelism()
                .map_or(0, |cores| u32::try_from(cores.get()).unwrap_or(0)),
            ram_gb: machine::ram_gb(),
            display,
            display_scale: (display_scale * 100.0).round() as u32,
        }
    }
}

/// The graphics adapter the stage draws on, as the driver names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gpu {
    pub name: Device,
    /// `metal`, `vulkan`, `dx12`, `gl`, `other`.
    pub backend: &'static str,
    /// `integrated`, `discrete`, `virtual`, `cpu`, `other`.
    pub kind: &'static str,
}

/// How fast the stage has been drawing, as ranges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameRate {
    /// The median and 95th-percentile spacing of frames that reached the
    /// screen.
    pub median_ms: f64,
    pub p95_ms: f64,
    pub quality: &'static str,
    pub render_scale: u32,
    /// The size the stage rendered at, in physical pixels.
    pub width: u32,
    pub height: u32,
}

/// Something that happened, by a fixed name. Built only by the constructors
/// below, so the list of them is the list of what Luma can send.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Event {
    name: &'static str,
    repeat: Repeat,
    props: Vec<(&'static str, Value)>,
}

/// What becomes of an event that happens again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Repeat {
    /// Each one is sent.
    Each,
    /// Only the first of this name in a run is sent.
    Once,
    /// Equal ones that wait together leave as one, with how many there were,
    /// and a run sends it at most [`FOLDS_A_RUN`] times: what a drag, a batch
    /// or a loop can do many times a second.
    Fold,
}

/// Whose hand an edit was: the person's own, or the agent's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Person,
    Agent,
}

impl By {
    fn word(self) -> Value {
        Value::Fixed(match self {
            Self::Person => "person",
            Self::Agent => "agent",
        })
    }
}

impl Event {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            repeat: Repeat::Each,
            props: Vec::new(),
        }
    }

    fn first_this_run(name: &'static str) -> Self {
        Self {
            repeat: Repeat::Once,
            ..Self::new(name)
        }
    }

    fn folded(name: &'static str) -> Self {
        Self {
            repeat: Repeat::Fold,
            ..Self::new(name)
        }
    }

    fn with(mut self, key: &'static str, value: Value) -> Self {
        self.props.push((key, value));
        self
    }

    fn because(self, failure: Failure) -> Self {
        let mut event = self
            .with("reason", Value::Fixed(failure.reason))
            .coded(&failure);
        if let Some(exception) = failure.exception {
            event = event.with("exception", Value::Device(exception));
        }
        if let Some((file, line)) = failure.raised_at {
            event = event
                .with("file", Value::Device(file))
                .with("line", Value::Count(line));
        }
        event
    }

    fn coded(self, failure: &Failure) -> Self {
        failure.codes.iter().fold(self, |event, (code, value)| {
            event.with(code, Value::Count(*value))
        })
    }

    #[must_use]
    pub fn name(&self) -> &'static str {
        self.name
    }

    #[must_use]
    pub fn app_opened(hardware: Hardware) -> Self {
        let mut event = Self::new("app_opened")
            .with("os_version", Value::Device(hardware.os_version))
            .with("cpu_cores", Value::Count(hardware.cpu_cores))
            .with("ram_gb", Value::Count(hardware.ram_gb))
            .with("display_width", Value::Count(hardware.display.0))
            .with("display_height", Value::Count(hardware.display.1))
            .with("display_scale", Value::Count(hardware.display_scale));
        if let Some(model) = hardware.model {
            event = event.with("model", Value::Device(model));
        }
        event
    }

    /// The stage drew for the first time this run, on this adapter.
    #[must_use]
    pub fn stage_opened(gpu: Gpu) -> Self {
        Self::first_this_run("stage_opened")
            .with("gpu", Value::Device(gpu.name))
            .with("gpu_backend", Value::Fixed(gpu.backend))
            .with("gpu_kind", Value::Fixed(gpu.kind))
    }

    #[must_use]
    pub fn sign_in_started() -> Self {
        Self::new("sign_in_started")
    }

    #[must_use]
    pub fn sign_in_finished() -> Self {
        Self::new("sign_in_finished")
    }

    #[must_use]
    pub fn sign_in_failed(step: &'static str, reason: &'static str) -> Self {
        Self::new("sign_in_failed")
            .with("step", Value::Fixed(step))
            .with("reason", Value::Fixed(reason))
    }

    /// A venue was made: the demo one, or an empty one to build.
    #[must_use]
    pub fn venue_created(demo: bool) -> Self {
        Self::new("venue_created").with("demo", Value::Flag(demo))
    }

    #[must_use]
    pub fn venue_opened() -> Self {
        Self::new("venue_opened")
    }

    #[must_use]
    pub fn import_started(source: &'static str, songs: usize) -> Self {
        Self::new("import_started")
            .with("source", Value::Fixed(source))
            .with("songs", count(songs))
    }

    #[must_use]
    pub fn import_finished(source: &'static str, songs: usize, refused: usize) -> Self {
        Self::new("import_finished")
            .with("source", Value::Fixed(source))
            .with("songs", count(songs))
            .with("refused", count(refused))
    }

    /// The whole import failed, rather than tracks in it.
    #[must_use]
    pub fn import_failed(source: &'static str, error: &str) -> Self {
        Self::new("import_failed")
            .with("source", Value::Fixed(source))
            .because(Failure::read(error))
    }

    /// One track was turned away: `refusal` is what the person is told, the
    /// reason is what `error` says.
    #[must_use]
    pub fn song_refused(source: &'static str, refusal: &'static str, error: &str) -> Self {
        Self::folded("song_refused")
            .with("source", Value::Fixed(source))
            .with("refusal", Value::Fixed(refusal))
            .because(Failure::read(error))
    }

    /// An import's analysis ran to its end; `failed` is how many of its tracks
    /// are missing a step.
    #[must_use]
    pub fn analysis_finished(songs: usize, failed: usize) -> Self {
        Self::new("analysis_finished")
            .with("songs", count(songs))
            .with("failed", count(failed))
    }

    /// One analysis step worked on one track.
    #[must_use]
    pub fn step_finished(step: &'static str, took: Duration) -> Self {
        Self::folded("step_finished")
            .with("step", Value::Fixed(step))
            .with("took", Value::Fixed(took_range(took)))
    }

    /// One analysis step failed on one track. `error` is the whole report, the
    /// worker's traceback included.
    #[must_use]
    pub fn step_failed(step: &'static str, error: &str, took: Duration) -> Self {
        Self::folded("step_failed")
            .with("step", Value::Fixed(step))
            .with("took", Value::Fixed(took_range(took)))
            .because(Failure::read(error))
    }

    /// The Python packages are being installed: a first launch, or an update
    /// that changed them. `torch` is the PyTorch build this machine gets.
    #[must_use]
    pub fn python_setup_started(torch: &'static str) -> Self {
        Self::new("python_setup_started").with("torch", Value::Fixed(torch))
    }

    #[must_use]
    pub fn python_setup_finished(torch: &'static str, took: Duration) -> Self {
        Self::new("python_setup_finished")
            .with("torch", Value::Fixed(torch))
            .with("seconds", count(took.as_secs()))
    }

    #[must_use]
    pub fn python_setup_failed(step: &'static str, error: &str) -> Self {
        Self::new("python_setup_failed")
            .with("step", Value::Fixed(step))
            .because(Failure::read(error))
    }

    /// The GPU build of PyTorch did not install, so this machine analyses on
    /// its processor.
    #[must_use]
    pub fn torch_fell_back(torch: &'static str, error: &str) -> Self {
        Self::new("torch_fell_back")
            .with("torch", Value::Fixed(torch))
            .because(Failure::read(error))
    }

    /// `about` is what the chat is for: a score, a venue, the Perform set.
    /// `subagent` is a chat the agent started itself.
    #[must_use]
    pub fn agent_message_sent(engine: &'static str, about: &'static str, subagent: bool) -> Self {
        Self::new("agent_message_sent")
            .with("engine", Value::Fixed(engine))
            .with("about", Value::Fixed(about))
            .with("subagent", Value::Flag(subagent))
    }

    #[must_use]
    pub fn agent_turn_finished(engine: &'static str, about: &'static str, took: Duration) -> Self {
        Self::new("agent_turn_finished")
            .with("engine", Value::Fixed(engine))
            .with("about", Value::Fixed(about))
            .with("seconds", count(took.as_secs()))
    }

    /// `reason` is the agent's own name for the failure
    /// ([`crate::agent::AgentError::kind`]).
    #[must_use]
    pub fn agent_turn_failed(
        engine: &'static str,
        about: &'static str,
        reason: &'static str,
        failure: &Failure,
    ) -> Self {
        Self::new("agent_turn_failed")
            .with("engine", Value::Fixed(engine))
            .with("about", Value::Fixed(about))
            .with("reason", Value::Fixed(reason))
            .coded(failure)
    }

    /// A message was not sent, because `engine` had first to be installed or
    /// signed in to (`step`: `install`, `sign_in`).
    #[must_use]
    pub fn agent_unready(engine: &'static str, step: &'static str) -> Self {
        Self::new("agent_unready")
            .with("engine", Value::Fixed(engine))
            .with("step", Value::Fixed(step))
    }

    /// The person stopped the turn before the agent was done.
    #[must_use]
    pub fn agent_turn_stopped(engine: &'static str, about: &'static str, took: Duration) -> Self {
        Self::new("agent_turn_stopped")
            .with("engine", Value::Fixed(engine))
            .with("about", Value::Fixed(about))
            .with("seconds", count(took.as_secs()))
    }

    /// A Python cell of the agent's came to an end: `ok`, or `interrupted`.
    #[must_use]
    pub fn cell_finished(outcome: &'static str) -> Self {
        Self::folded("cell_finished").with("outcome", Value::Fixed(outcome))
    }

    /// The agent's own code raised.
    #[must_use]
    pub fn cell_raised(traceback: &str) -> Self {
        Self::cell_finished("error").with(
            "exception",
            Value::Fixed(failure::cell_exception(traceback)),
        )
    }

    /// Python itself failed under a cell: it died, hung or never started.
    #[must_use]
    pub fn cell_lost(error: &str) -> Self {
        Self::cell_finished("failed").because(Failure::read(error))
    }

    /// Something in the library was changed. `area` is the part of the app it
    /// belongs to and `what` the command that did it.
    #[must_use]
    pub fn edited(by: By, area: &'static str, what: &'static str) -> Self {
        Self::folded("edited")
            .with("by", by.word())
            .with("area", Value::Fixed(area))
            .with("what", Value::Fixed(what))
    }

    /// A command did not do what it was asked. `what` and `kind` are the
    /// code's names for the command and the way it failed.
    #[must_use]
    pub fn command_failed(by: By, what: &str, kind: &str, error: &str) -> Self {
        let failure = Failure::read(error);
        Self::folded("command_failed")
            .with("by", by.word())
            .with("what", Value::Device(Device::new(what)))
            .with("kind", Value::Device(Device::new(kind)))
            .with("reason", Value::Fixed(failure.reason))
            .coded(&failure)
    }

    /// A warning or an error was logged at this line of the source. `shown`
    /// is one the person was told about.
    #[must_use]
    pub fn problem(level: &'static str, file: &str, line: u32, shown: bool) -> Self {
        Self::folded("problem")
            .with("level", Value::Fixed(level))
            .with("file", Value::Device(Device::new(&source_file(file))))
            .with("line", Value::Count(line))
            .with("shown", Value::Flag(shown))
    }

    #[must_use]
    pub fn clip_created() -> Self {
        Self::folded("clip_created")
    }

    /// `kind` is `dmx` or `laser`.
    #[must_use]
    pub fn output_enabled(kind: &'static str) -> Self {
        Self::new("output_enabled").with("kind", Value::Fixed(kind))
    }

    #[must_use]
    pub fn frame_rate(rate: FrameRate) -> Self {
        Self::first_this_run("frame_rate")
            .with("fps", Value::Fixed(fps_range(rate.median_ms)))
            .with("fps_p95", Value::Fixed(fps_range(rate.p95_ms)))
            .with("quality", Value::Fixed(rate.quality))
            .with("render_scale", Value::Count(rate.render_scale))
            .with(
                "viewport",
                Value::Fixed(viewport_range(rate.width, rate.height)),
            )
    }

    /// A panic, by where in Luma's source it was raised. `file` is cut to the
    /// crate and the path inside it; the panic's message is never taken,
    /// because a message can quote what a person opened.
    #[must_use]
    pub fn crashed(file: &str, line: u32, version: &str) -> Self {
        Self::new("crashed")
            .with("file", Value::Device(Device::new(&source_file(file))))
            .with("line", Value::Count(line))
            .with("crashed_version", Value::Device(Device::new(version)))
    }

    /// The last run ended without quitting: a crash below Rust (a driver, a
    /// native library), a kill, or the power.
    #[must_use]
    pub fn ended_without_quitting(version: &str) -> Self {
        Self::new("ended_without_quitting")
            .with("crashed_version", Value::Device(Device::new(version)))
    }

    /// An earlier launch could not open the library, so the app did not start.
    #[must_use]
    pub fn library_not_opened(reason: &str, version: &str) -> Self {
        Self::new("library_not_opened")
            .with("reason", Value::Device(Device::new(reason)))
            .with("crashed_version", Value::Device(Device::new(version)))
    }

    /// A screen came up: a workspace mode, a settings tab, a dialog.
    #[must_use]
    pub fn screen_viewed(screen: &'static str) -> Self {
        Self::new("screen_viewed").with("screen", Value::Fixed(screen))
    }

    /// One of the app's named actions ran, from a key, a menu or a button.
    #[must_use]
    pub fn action_used(action: &'static str) -> Self {
        Self::new("action_used").with("action", Value::Fixed(action))
    }

    /// A control was clicked. `label` is its label only where the code spells
    /// it ("Back"); a control named after a venue, a track or anything else a
    /// person made is its role alone.
    #[must_use]
    pub fn clicked(role: &'static str, label: Option<&'static str>, screen: &'static str) -> Self {
        let mut event = Self::new("clicked")
            .with("role", Value::Fixed(role))
            .with("screen", Value::Fixed(screen));
        if let Some(label) = label {
            event = event.with("label", Value::Fixed(label));
        }
        event
    }
}

fn count(n: impl TryInto<u32>) -> Value {
    Value::Count(n.try_into().unwrap_or(u32::MAX))
}

fn took_range(took: Duration) -> &'static str {
    match took.as_secs() {
        0..10 => "under_10s",
        10..30 => "10s_to_30s",
        30..120 => "30s_to_2m",
        120..600 => "2m_to_10m",
        _ => "10m_up",
    }
}

fn fps_range(median_ms: f64) -> &'static str {
    let fps = if median_ms > 0.0 {
        1000.0 / median_ms
    } else {
        0.0
    };
    match fps {
        fps if fps < 20.0 => "under_20",
        fps if fps < 30.0 => "20_to_30",
        fps if fps < 45.0 => "30_to_45",
        fps if fps < 58.0 => "45_to_58",
        fps if fps < 90.0 => "58_to_90",
        _ => "90_up",
    }
}

fn viewport_range(width: u32, height: u32) -> &'static str {
    match u64::from(width) * u64::from(height) {
        pixels if pixels < 1_000_000 => "under_1_megapixel",
        pixels if pixels < 2_500_000 => "1_to_2_megapixels",
        pixels if pixels < 5_000_000 => "2_to_5_megapixels",
        _ => "5_megapixels_up",
    }
}

/// A source path as `crate/src/...`: a build machine's directories above the
/// crate say nothing about the crash and are not Luma's to publish.
fn source_file(path: &str) -> String {
    let parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let start = parts
        .iter()
        .rposition(|part| *part == "src")
        .map_or(parts.len().saturating_sub(2), |src| src.saturating_sub(1));
    parts[start..].join("/")
}

/// An event, when it first happened and how many equal ones it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamped {
    pub event: Event,
    pub at: DateTime<Utc>,
    pub count: u32,
}

impl Stamped {
    fn now(event: Event) -> Self {
        Self {
            event,
            at: Utc::now(),
            count: 1,
        }
    }
}

/// Who a batch is from: an install, and one run of the app on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sender {
    pub install: String,
    /// New with every launch and every time the switch goes on, so it never
    /// ties two installs together. PostHog groups a visit by it, and takes
    /// only a version 7 UUID.
    pub run: String,
}

impl Sender {
    fn new(install: String) -> Self {
        Self {
            install,
            run: uuid::Uuid::now_v7().to_string(),
        }
    }
}

/// What one request carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub from: Sender,
    pub events: Vec<Stamped>,
}

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    /// Switched off: nothing is kept.
    Off,
    On {
        from: Sender,
        queue: VecDeque<Stamped>,
        /// A batch is out and has not come back.
        sending: bool,
        /// A flush is already scheduled.
        waking: bool,
    },
}

impl Mode {
    fn on(from: Sender) -> Self {
        Self::On {
            from,
            queue: VecDeque::new(),
            sending: false,
            waking: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct State {
    mode: Mode,
    /// The [`Repeat::Once`] events this run has recorded.
    seen: BTreeSet<&'static str>,
    /// How often this run has queued each [`Repeat::Fold`] event.
    folds: HashMap<Event, u32>,
}

#[derive(Debug)]
pub(crate) enum Input {
    Record(Stamped),
    /// The switch is on, for this install.
    Allow(Sender),
    Refuse,
    /// The flush timer fired.
    Flush,
    /// The batch that was out came back, delivered or not.
    Sent,
    /// The app is quitting: what waits goes now or never.
    Leave,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    Send(Batch),
    /// Feed [`Input::Flush`] back after [`FLUSH_EVERY`].
    Wake,
    /// Delete the install id.
    Forget,
}

fn push(queue: &mut VecDeque<Stamped>, event: Stamped) {
    if queue.len() == QUEUE_CAP {
        queue.pop_front();
    }
    queue.push_back(event);
}

impl State {
    /// On as `from`, or off without one.
    pub(crate) fn new(from: Option<Sender>) -> Self {
        Self {
            mode: from.map_or(Mode::Off, Mode::on),
            seen: BTreeSet::new(),
            folds: HashMap::new(),
        }
    }
}

pub(crate) fn step(state: &mut State, input: Input) -> Vec<Effect> {
    let mut effects = Vec::new();
    match input {
        Input::Record(stamped) => {
            let Mode::On {
                queue,
                sending,
                waking,
                ..
            } = &mut state.mode
            else {
                return effects;
            };
            match stamped.event.repeat {
                Repeat::Each => {}
                Repeat::Once => {
                    if !state.seen.insert(stamped.event.name) {
                        return effects;
                    }
                }
                Repeat::Fold => {
                    if let Some(waiting) = queue.iter_mut().find(|w| w.event == stamped.event) {
                        waiting.count = waiting.count.saturating_add(stamped.count);
                        return effects;
                    }
                    let folds = state.folds.entry(stamped.event.clone()).or_default();
                    if *folds == FOLDS_A_RUN {
                        return effects;
                    }
                    *folds += 1;
                }
            }
            push(queue, stamped);
            if !*sending && !*waking {
                *waking = true;
                effects.push(Effect::Wake);
            }
        }
        Input::Allow(from) => {
            if state.mode == Mode::Off {
                state.mode = Mode::on(from);
            }
        }
        Input::Refuse => {
            state.mode = Mode::Off;
            effects.push(Effect::Forget);
        }
        Input::Flush => {
            if let Mode::On {
                from,
                queue,
                sending,
                waking,
            } = &mut state.mode
            {
                *waking = false;
                if !*sending && !queue.is_empty() {
                    let take = queue.len().min(BATCH);
                    *sending = true;
                    effects.push(Effect::Send(Batch {
                        from: from.clone(),
                        events: queue.drain(..take).collect(),
                    }));
                }
            }
        }
        Input::Leave => {
            if let Mode::On { from, queue, .. } = &mut state.mode {
                if !queue.is_empty() {
                    effects.push(Effect::Send(Batch {
                        from: from.clone(),
                        events: queue.drain(..).collect(),
                    }));
                }
            }
        }
        Input::Sent => {
            if let Mode::On {
                queue,
                sending,
                waking,
                ..
            } = &mut state.mode
            {
                *sending = false;
                if !queue.is_empty() && !*waking {
                    *waking = true;
                    effects.push(Effect::Wake);
                }
            }
        }
    }
    effects
}

/// Where batches go. The real one is [`PostHog`]; a test's keeps them.
#[async_trait::async_trait]
pub trait Sink: Send + Sync + 'static {
    /// Deliver or give up; either way return. The batch is not offered again.
    async fn send(&self, batch: Batch);
}

/// The release channel this build was made for.
fn channel() -> &'static str {
    match option_env!("LUMA_RELEASE_CHANNEL") {
        Some("stable") => "stable",
        Some("nightly") => "nightly",
        _ => "dev",
    }
}

/// The request body PostHog's `/batch/` takes. Every event says not to build
/// a person profile and not to look its sender's address up.
fn body(project_key: &str, batch: &Batch) -> Json {
    let events: Vec<Json> = batch
        .events
        .iter()
        .map(|stamped| {
            let mut properties = Map::new();
            properties.insert("$process_person_profile".into(), json!(false));
            properties.insert("$geoip_disable".into(), json!(true));
            properties.insert("$lib".into(), json!("luma"));
            properties.insert("$session_id".into(), json!(batch.from.run));
            properties.insert("app_version".into(), json!(crate::VERSION));
            properties.insert("channel".into(), json!(channel()));
            properties.insert("os".into(), json!(std::env::consts::OS));
            properties.insert("arch".into(), json!(std::env::consts::ARCH));
            for (key, value) in &stamped.event.props {
                let value = match value {
                    Value::Fixed(word) => json!(word),
                    Value::Flag(flag) => json!(flag),
                    Value::Count(count) => json!(count),
                    Value::Device(device) => json!(device.as_str()),
                };
                properties.insert((*key).into(), value);
            }
            if stamped.event.repeat == Repeat::Fold {
                properties.insert("count".into(), json!(stamped.count));
            }
            json!({
                "event": stamped.event.name,
                "distinct_id": batch.from.install,
                "timestamp": stamped.at.to_rfc3339(),
                "properties": properties,
            })
        })
        .collect();
    json!({ "api_key": project_key, "batch": events })
}

/// PostHog's capture API, spoken directly: one POST a batch.
pub struct PostHog {
    client: reqwest::Client,
    url: String,
    project_key: &'static str,
}

impl PostHog {
    /// `None` while the build carries no project key.
    #[must_use]
    pub fn configured() -> Option<Self> {
        let project_key = crate::config::POSTHOG_KEY;
        if project_key.is_empty() {
            return None;
        }
        let client = reqwest::Client::builder()
            .timeout(SEND_TIMEOUT)
            .build()
            .ok()?;
        Some(Self {
            client,
            url: format!("{}/batch/", crate::config::POSTHOG_HOST),
            project_key,
        })
    }
}

#[async_trait::async_trait]
impl Sink for PostHog {
    async fn send(&self, batch: Batch) {
        let request = self
            .client
            .post(&self.url)
            .json(&body(self.project_key, &batch));
        if let Err(error) = request.send().await {
            ::log::debug!("[usage] a batch was not delivered: {error}");
        }
    }
}

#[derive(Debug)]
enum Message {
    Record(Event),
    Answer(bool),
    /// A note was left ([`note_crash`]).
    Noted,
    Leave(oneshot::Sender<()>),
}

/// The handle every caller records through. Cloning it is cheap; an unarmed
/// one does nothing.
#[derive(Clone, Debug, Default)]
pub struct Usage {
    tx: Option<mpsc::Sender<Message>>,
}

impl Usage {
    /// A handle that records nothing: every host but the released desktop
    /// app with the cloud on.
    #[must_use]
    pub fn off() -> Self {
        Self::default()
    }

    /// A handle whose events the test takes back with the second half.
    #[cfg(test)]
    pub(crate) fn kept() -> (Self, impl FnMut() -> Vec<Event>) {
        let (tx, mut rx) = mpsc::channel(QUEUE_CAP);
        let taken = move || {
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter_map(|message| match message {
                    Message::Record(event) => Some(event),
                    _ => None,
                })
                .collect()
        };
        (Self { tx: Some(tx) }, taken)
    }

    /// [`Self::armed`] for this process, with its warnings and errors counted
    /// from here on; `None` where the build carries no project to send to.
    pub(crate) fn arm(pool: SqlitePool, storage: PathBuf) -> Option<(Self, Pump)> {
        let (usage, pump) = Self::armed(pool, storage, Arc::new(PostHog::configured()?));
        log::count_into(&usage);
        Some((usage, pump))
    }

    /// A handle and the pump that sends what it records. Nothing leaves until
    /// the pump runs, and events recorded before then wait in the channel.
    /// The run counts as begun here, so one that dies before its first frame
    /// is told by the next.
    #[must_use]
    pub fn armed(pool: SqlitePool, storage: PathBuf, sink: Arc<dyn Sink>) -> (Self, Pump) {
        let (tx, rx) = mpsc::channel(QUEUE_CAP);
        let running = storage.join(RUNNING_FILE);
        let cut_off = std::fs::read_to_string(&running).ok();
        let _ = std::fs::write(&running, crate::VERSION);
        (
            Self { tx: Some(tx) },
            Pump {
                rx,
                pool,
                storage,
                cut_off,
                sink,
                flush_every: FLUSH_EVERY,
            },
        )
    }

    /// Whether this host sends anything at all, whatever the switch says.
    #[must_use]
    pub fn is_armed(&self) -> bool {
        self.tx.is_some()
    }

    /// Never waits. With the channel full the event is dropped.
    /// `RUST_LOG=luma_lib::usage=debug` prints every event, sent or not,
    /// which is how a development build shows what a release would send.
    pub fn record(&self, event: Event) {
        ::log::debug!("[usage] {} {:?}", event.name, event.props);
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Message::Record(event));
        }
    }

    /// Something this process outlived was noted ([`note_crash`]): send it
    /// now rather than at the next launch.
    pub fn noted(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Message::Noted);
        }
    }

    /// The app is quitting: send what waits, and say that it did quit. Gives
    /// up after [`LEAVE_TIMEOUT`], so no network holds a quit up.
    pub async fn leave(&self) {
        let Some(tx) = &self.tx else { return };
        let (left, gone) = oneshot::channel();
        let leaving = async {
            if tx.send(Message::Leave(left)).await.is_ok() {
                let _ = gone.await;
            }
        };
        let _ = tokio::time::timeout(LEAVE_TIMEOUT, leaving).await;
    }

    /// The switch was set. The setting row is the caller's to write; this
    /// tells the pump, which starts or stops. Unlike an event it waits for
    /// room, so a full channel cannot lose it.
    pub async fn answered(&self, on: bool) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Message::Answer(on)).await;
        }
    }
}

/// The receiving half: owns the queue and talks to the sink. A host runs it
/// once, after its first frame.
pub struct Pump {
    rx: mpsc::Receiver<Message>,
    pool: SqlitePool,
    storage: PathBuf,
    /// The version of the run before this one, if it ended without quitting.
    cut_off: Option<String>,
    sink: Arc<dyn Sink>,
    flush_every: Duration,
}

impl Pump {
    pub async fn run(mut self) {
        let mut state = State::new(self.sender().await);
        let mut inputs = VecDeque::new();
        if let Some(version) = self.cut_off.take() {
            inputs.push_back(Input::Record(Stamped::now(Event::ended_without_quitting(
                &version,
            ))));
        }
        inputs.extend(self.noted());

        let (sent_tx, mut sent_rx) = mpsc::channel::<()>(1);
        let mut wake: Option<tokio::time::Instant> = None;
        loop {
            let input = match inputs.pop_front() {
                Some(input) => input,
                None => tokio::select! {
                    message = self.rx.recv() => match message {
                        Some(Message::Record(event)) => Input::Record(Stamped::now(event)),
                        Some(Message::Answer(true)) => match self.sender().await {
                            Some(from) => Input::Allow(from),
                            None => continue,
                        },
                        Some(Message::Answer(false)) => Input::Refuse,
                        // Read at the next flush: a panic that takes the
                        // process with it must still be on disk then.
                        Some(Message::Noted) => {
                            wake.get_or_insert(tokio::time::Instant::now() + self.flush_every);
                            continue;
                        }
                        Some(Message::Leave(left)) => {
                            let _ = std::fs::remove_file(self.storage.join(RUNNING_FILE));
                            for effect in step(&mut state, Input::Leave) {
                                if let Effect::Send(batch) = effect {
                                    self.sink.send(batch).await;
                                }
                            }
                            let _ = left.send(());
                            continue;
                        }
                        // Every handle is gone: the process is leaving.
                        None => return,
                    },
                    () = async { tokio::time::sleep_until(wake.unwrap_or_else(tokio::time::Instant::now)).await }, if wake.is_some() => {
                        wake = None;
                        inputs.extend(self.noted());
                        inputs.push_back(Input::Flush);
                        continue;
                    }
                    Some(()) = sent_rx.recv() => Input::Sent,
                },
            };
            for effect in step(&mut state, input) {
                match effect {
                    Effect::Send(batch) => {
                        let sink = Arc::clone(&self.sink);
                        let sent = sent_tx.clone();
                        tokio::spawn(async move {
                            sink.send(batch).await;
                            let _ = sent.send(()).await;
                        });
                    }
                    Effect::Wake => wake = Some(tokio::time::Instant::now() + self.flush_every),
                    Effect::Forget => {
                        if let Err(error) = db::delete_setting(&self.pool, INSTALL_ID).await {
                            ::log::debug!("[usage] {error}");
                        }
                    }
                }
            }
        }
    }

    /// What was noted since the last look, oldest first. The file is removed
    /// whether or not it could be read, so each note is sent once.
    fn noted(&self) -> Vec<Input> {
        let path = self.storage.join(NOTES_FILE);
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        let _ = std::fs::remove_file(&path);
        text.lines()
            .filter_map(read_note)
            .map(|event| Input::Record(Stamped::now(event)))
            .collect()
    }

    /// Whom to send as: the stored install, or a new one. `None` with the
    /// switch off, and when the library cannot say whether it is.
    async fn sender(&self) -> Option<Sender> {
        let mut rows = match db::get_all_settings(&self.pool).await {
            Ok(rows) => rows,
            Err(error) => {
                ::log::warn!("[usage] nothing is sent, the switch could not be read: {error}");
                return None;
            }
        };
        if rows.get(key::USAGE_DATA).is_some_and(|on| on != "true") {
            return None;
        }
        if let Some(install) = rows.remove(INSTALL_ID) {
            return Some(Sender::new(install));
        }
        let install = uuid::Uuid::new_v4().to_string();
        if let Err(error) = db::update_setting(&self.pool, INSTALL_ID, &install).await {
            ::log::debug!("[usage] {error}");
        }
        Some(Sender::new(install))
    }
}

/// Leave where a panic was raised for the pump to send: this run's if the
/// process lives, the next launch's if not. Called from a panic hook: it
/// allocates little and appends one line.
pub fn note_crash(storage: &Path, file: &str, line: u32) {
    note(
        storage,
        &json!({ "file": source_file(file), "line": line, "version": crate::VERSION }),
    );
}

/// Leave why the library did not open, for the first launch that opens it.
/// That says how this run ended, so it is not also one that was cut off.
pub fn note_library_not_opened(storage: &Path, error: &str) {
    let _ = std::fs::remove_file(storage.join(RUNNING_FILE));
    note(
        storage,
        &json!({ "reason": Failure::read(error).reason, "version": crate::VERSION }),
    );
}

fn note(storage: &Path, note: &Json) {
    use std::io::Write as _;
    let path = storage.join(NOTES_FILE);
    if std::fs::metadata(&path).is_ok_and(|file| file.len() > NOTES_CAP) {
        return;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path);
    if let Ok(mut file) = file {
        let _ = file.write_all(format!("{note}\n").as_bytes());
    }
}

fn read_note(line: &str) -> Option<Event> {
    let note: Json = serde_json::from_str(line).ok()?;
    let version = note.get("version")?.as_str()?;
    if let Some(reason) = note.get("reason") {
        return Some(Event::library_not_opened(reason.as_str()?, version));
    }
    Some(Event::crashed(
        note.get("file")?.as_str()?,
        u32::try_from(note.get("line")?.as_u64()?).ok()?,
        version,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hardware(text: &str) -> Hardware {
        Hardware {
            os_version: Device::new(text),
            model: Some(Device::new(text)),
            cpu_cores: 8,
            ram_gb: 16,
            display: (3024, 1964),
            display_scale: 200,
        }
    }

    /// One of every event, built from the worst text a caller could hand in.
    fn every_event(text: &str) -> Vec<Event> {
        vec![
            Event::app_opened(hardware(text)),
            Event::stage_opened(Gpu {
                name: Device::new(text),
                backend: "metal",
                kind: "integrated",
            }),
            Event::sign_in_started(),
            Event::sign_in_finished(),
            Event::sign_in_failed("verify", "wrong_code"),
            Event::venue_created(true),
            Event::venue_opened(),
            Event::import_started("file", 3),
            Event::import_finished("file", 2, 1),
            Event::import_failed("file", text),
            Event::song_refused("file", "unreadable", text),
            Event::analysis_finished(2, 1),
            Event::step_finished("stems", Duration::from_secs(40)),
            Event::step_failed("stems", text, Duration::from_secs(4)),
            Event::python_setup_started("cu128"),
            Event::python_setup_finished("cu128", Duration::from_secs(200)),
            Event::python_setup_failed("torch", text),
            Event::torch_fell_back("cu128", text),
            Event::agent_message_sent("claude", "score", false),
            Event::agent_turn_finished("claude", "score", Duration::from_secs(90)),
            Event::agent_turn_failed("claude", "score", "provider_status", &Failure::read(text)),
            Event::agent_turn_stopped("claude", "score", Duration::from_secs(9)),
            Event::agent_unready("claude", "sign_in"),
            Event::cell_finished("ok"),
            Event::cell_raised(text),
            Event::cell_lost(text),
            Event::edited(By::Person, "stage", "attach"),
            Event::edited(By::Agent, "score", "score_apply"),
            Event::command_failed(By::Person, "attach", "invalid", text),
            Event::problem("warning", text, 7, true),
            Event::clip_created(),
            Event::output_enabled("dmx"),
            Event::frame_rate(FrameRate {
                median_ms: 16.6,
                p95_ms: 22.0,
                quality: "high",
                render_scale: 100,
                width: 1920,
                height: 1080,
            }),
            Event::crashed(text, 42, text),
            Event::ended_without_quitting(text),
            Event::library_not_opened(text, text),
            Event::screen_viewed("arrange"),
            Event::action_used("luma::PlayPause"),
            Event::clicked("button", Some("Back"), "settings"),
            Event::clicked("row", None, "library"),
        ]
    }

    fn stamped(event: Event) -> Stamped {
        Stamped {
            event,
            at: DateTime::<Utc>::UNIX_EPOCH,
            count: 1,
        }
    }

    fn sender(install: &str) -> Sender {
        Sender::new(install.into())
    }

    fn on() -> State {
        State::new(Some(sender("install")))
    }

    fn sent(effects: &[Effect]) -> Vec<&Batch> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Send(batch) => Some(batch),
                _ => None,
            })
            .collect()
    }

    /// Run `inputs` and return everything that was sent.
    fn drive(state: &mut State, inputs: Vec<Input>) -> Vec<Batch> {
        let mut batches = Vec::new();
        for input in inputs {
            for effect in step(state, input) {
                if let Effect::Send(batch) = effect {
                    batches.push(batch);
                }
            }
        }
        batches
    }

    #[test]
    fn this_machine_reads_as_plain_short_text() {
        let hardware = Hardware::read((2560, 1440), 2.0);
        assert!(hardware.cpu_cores > 0);
        assert_eq!(hardware.display_scale, 200);
        assert!(!hardware.os_version.as_str().is_empty());
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            assert!(hardware.ram_gb > 0);
            assert_ne!(hardware.os_version.as_str(), "unknown");
        }
    }

    #[test]
    fn switched_off_nothing_is_kept_or_sent() {
        let mut state = State::new(None);
        let mut inputs: Vec<Input> = every_event("gpu")
            .into_iter()
            .map(|event| Input::Record(stamped(event)))
            .collect();
        inputs.push(Input::Flush);
        assert!(drive(&mut state, inputs).is_empty());
        assert_eq!(state.mode, Mode::Off);
    }

    #[test]
    fn switching_off_drops_what_waited_and_forgets_the_install() {
        let mut state = on();
        step(&mut state, Input::Record(stamped(Event::sign_in_started())));
        assert_eq!(step(&mut state, Input::Refuse), vec![Effect::Forget]);
        assert!(drive(&mut state, vec![Input::Flush]).is_empty());

        // Turning it on later starts empty, under the id that came with it.
        let batches = drive(
            &mut state,
            vec![
                Input::Allow(sender("second")),
                Input::Record(stamped(Event::sign_in_finished())),
                Input::Flush,
            ],
        );
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].from.install, "second");
        assert_eq!(batches[0].events, vec![stamped(Event::sign_in_finished())]);
    }

    #[test]
    fn nothing_a_person_named_survives_in_an_event() {
        // What a failed import, a torch traceback and a pip log can quote.
        let hostile = "Could not read /Users/julian/Music/Halcyon Hall.mp3\n\
            Traceback (most recent call last):\n  \
              File \"/Users/julian/luma/stems.py\", line 3, in main\n\
            RuntimeError: julian@example.com has no Halcyon Hall\n";
        let failing = [
            Event::import_failed("file", hostile),
            Event::song_refused("file", "unreadable", hostile),
            Event::step_failed("stems", hostile, Duration::ZERO),
            Event::python_setup_failed("torch", hostile),
            Event::torch_fell_back("cu128", hostile),
            Event::cell_raised(hostile),
            Event::cell_lost(hostile),
            Event::command_failed(By::Person, "attach", "invalid", hostile),
        ];
        for event in failing {
            let told = format!("{:?}", event.props).to_lowercase();
            for named in ["julian", "halcyon", "music", "example"] {
                assert!(!told.contains(named), "{} tells {told}", event.name);
            }
        }
    }

    #[test]
    fn text_is_always_short_and_plain() {
        let hostile = "Julian's MacBook\n/Users/julian/Music/Halcyon Hall — set.mp3 <b>\"x\"</b> julian@example.com";
        for event in every_event(hostile) {
            for (key, value) in &event.props {
                let Value::Device(device) = value else {
                    continue;
                };
                let text = device.as_str();
                assert!(text.len() <= Device::MAX);
                assert!(
                    text.chars()
                        .all(|c| c.is_ascii_alphanumeric() || " .,_()+-/".contains(c)),
                    "{key} kept {text:?}"
                );
            }
        }
    }

    #[test]
    fn a_crash_keeps_no_directory_above_the_crate() {
        let file = |path: &str| match &Event::crashed(path, 1, "0.1.0").props[0].1 {
            Value::Device(device) => device.as_str().to_owned(),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            file("/Users/runner/work/luma/app/crates/render/src/gpu/haze.rs"),
            "render/src/gpu/haze.rs"
        );
        assert_eq!(
            file("C:\\Users\\someone\\.cargo\\registry\\src\\index\\wgpu-26.0.0\\src\\lib.rs"),
            "wgpu-26.0.0/src/lib.rs"
        );
        assert_eq!(file("/home/someone/secret/thing.rs"), "secret/thing.rs");
    }

    #[test]
    fn a_send_that_never_returns_bounds_the_queue() {
        let mut state = on();
        step(&mut state, Input::Record(stamped(Event::sign_in_started())));
        // The batch goes out and is never answered.
        assert_eq!(sent(&step(&mut state, Input::Flush)).len(), 1);
        for _ in 0..QUEUE_CAP * 40 {
            let effects = step(
                &mut state,
                Input::Record(stamped(Event::action_used("luma::PlayPause"))),
            );
            assert!(sent(&effects).is_empty());
            // Timers keep firing; with a batch out they send nothing more.
            assert!(sent(&step(&mut state, Input::Flush)).is_empty());
        }
        let Mode::On { queue, .. } = &state.mode else {
            panic!("{:?}", state.mode);
        };
        assert_eq!(queue.len(), QUEUE_CAP);
    }

    #[test]
    fn a_failed_batch_is_not_sent_again() {
        let mut state = on();
        step(&mut state, Input::Record(stamped(Event::sign_in_started())));
        let first = drive(&mut state, vec![Input::Flush]);
        assert_eq!(first.len(), 1);
        // Delivered or not, the pump only hears that it came back.
        let later = drive(
            &mut state,
            vec![
                Input::Sent,
                Input::Flush,
                Input::Record(stamped(Event::sign_in_finished())),
                Input::Flush,
            ],
        );
        assert_eq!(later.len(), 1);
        assert_eq!(later[0].events, vec![stamped(Event::sign_in_finished())]);
    }

    #[test]
    fn events_gather_behind_one_timer_and_leave_in_order() {
        let mut state = on();
        let mut wakes = 0;
        for event in every_event("gpu") {
            wakes += step(&mut state, Input::Record(stamped(event)))
                .iter()
                .filter(|effect| **effect == Effect::Wake)
                .count();
        }
        assert_eq!(wakes, 1);
        let batches = drive(&mut state, vec![Input::Flush]);
        let names: Vec<_> = batches[0].events.iter().map(|s| s.event.name).collect();
        let expected: Vec<_> = every_event("gpu").iter().map(Event::name).collect();
        assert_eq!(names, expected);
    }

    #[test]
    fn a_once_a_run_event_is_sent_once() {
        let opened = || {
            Event::stage_opened(Gpu {
                name: Device::new("Apple M2"),
                backend: "metal",
                kind: "integrated",
            })
        };
        let mut state = on();
        step(&mut state, Input::Record(stamped(opened())));
        step(&mut state, Input::Record(stamped(opened())));
        let batches = drive(&mut state, vec![Input::Flush]);
        assert_eq!(batches[0].events.len(), 1);
    }

    #[test]
    fn equal_failures_waiting_together_leave_as_one_with_their_count() {
        let failed = |step| Event::step_failed(step, "out of memory", Duration::ZERO);
        let mut state = on();
        for step_name in ["stems", "stems", "mert", "stems"] {
            step(&mut state, Input::Record(stamped(failed(step_name))));
        }
        // Clicks are a path through the app: each one stays.
        for _ in 0..2 {
            let click = Event::clicked("button", Some("Back"), "settings");
            step(&mut state, Input::Record(stamped(click)));
        }
        let batches = drive(&mut state, vec![Input::Flush]);
        let counts: Vec<_> = batches[0]
            .events
            .iter()
            .map(|s| (s.event.name, s.count))
            .collect();
        assert_eq!(
            counts,
            [
                ("step_failed", 3),
                ("step_failed", 1),
                ("clicked", 1),
                ("clicked", 1)
            ]
        );
    }

    #[test]
    fn a_warning_that_never_stops_is_not_sent_forever() {
        let warning = || Event::problem("warning", "render/src/frame.rs", 9, false);
        let mut state = on();
        let mut batches = 0;
        for _ in 0..FOLDS_A_RUN * 3 {
            let inputs = vec![Input::Record(stamped(warning())), Input::Flush, Input::Sent];
            batches += drive(&mut state, inputs).len();
        }
        assert_eq!(batches, FOLDS_A_RUN as usize);
        // Another failure is still news.
        let other = Event::problem("warning", "render/src/frame.rs", 10, false);
        let inputs = vec![Input::Record(stamped(other)), Input::Flush];
        assert_eq!(drive(&mut state, inputs).len(), 1);
    }

    #[test]
    fn quitting_sends_all_that_waits_even_behind_a_stuck_batch() {
        let mut state = on();
        step(&mut state, Input::Record(stamped(Event::sign_in_started())));
        step(&mut state, Input::Flush);
        for _ in 0..BATCH * 2 {
            step(&mut state, Input::Record(stamped(Event::venue_opened())));
        }
        let batches = drive(&mut state, vec![Input::Leave]);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].events.len(), BATCH * 2);
    }

    #[test]
    fn every_event_tells_posthog_to_keep_no_person_and_no_place() {
        let batch = Batch {
            from: sender("install"),
            events: every_event("gpu").into_iter().map(stamped).collect(),
        };
        let body = body("phc_test", &batch);
        for event in body["batch"].as_array().unwrap() {
            assert_eq!(event["distinct_id"], "install");
            assert_eq!(event["properties"]["$process_person_profile"], false);
            assert_eq!(event["properties"]["$geoip_disable"], true);
            assert_eq!(event["properties"]["$session_id"], batch.from.run);
        }
    }

    async fn library() -> SqlitePool {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::query("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    #[tokio::test]
    async fn recording_never_waits_for_a_pump_that_is_not_running() {
        struct Never;
        #[async_trait::async_trait]
        impl Sink for Never {
            async fn send(&self, _batch: Batch) {
                std::future::pending::<()>().await;
            }
        }
        // Nothing runs the pump, as before the first frame or with the
        // runtime stalled. Recording returns, and what does not fit is gone.
        let storage = tempfile::tempdir().unwrap();
        let (usage, pump) = Usage::armed(library().await, storage.path().into(), Arc::new(Never));
        for _ in 0..QUEUE_CAP * 40 {
            usage.record(Event::action_used("luma::PlayPause"));
        }
        assert!(pump.rx.len() <= QUEUE_CAP);
        Usage::off().record(Event::sign_in_started());
    }

    /// Hands each batch to the test as it arrives.
    struct Kept(mpsc::UnboundedSender<Batch>);

    #[async_trait::async_trait]
    impl Sink for Kept {
        async fn send(&self, batch: Batch) {
            let _ = self.0.send(batch);
        }
    }

    /// The batches up to and including the one that carries `last`.
    async fn until(batches: &mut mpsc::UnboundedReceiver<Batch>, last: &str) -> Vec<Batch> {
        let mut got = Vec::new();
        loop {
            let batch = batches.recv().await.expect("the pump is running");
            let done = batch.events.iter().any(|s| s.event.name == last);
            got.push(batch);
            if done {
                return got;
            }
        }
    }

    fn names(batches: &[Batch]) -> Vec<&'static str> {
        batches
            .iter()
            .flat_map(|batch| batch.events.iter().map(|s| s.event.name))
            .collect()
    }

    #[tokio::test]
    async fn the_pump_sends_until_switched_off_and_is_a_new_install_after() {
        let pool = library().await;
        let storage = tempfile::tempdir().unwrap();
        let (kept, mut batches) = mpsc::unbounded_channel();
        let (usage, mut pump) =
            Usage::armed(pool.clone(), storage.path().into(), Arc::new(Kept(kept)));
        pump.flush_every = Duration::ZERO;
        let running = tokio::spawn(pump.run());

        // Nobody has touched the switch: it is on.
        usage.record(Event::sign_in_started());
        usage.record(Event::sign_in_finished());
        let first = until(&mut batches, "sign_in_finished").await;
        assert_eq!(names(&first), ["sign_in_started", "sign_in_finished"]);
        let install = db::get_all_settings(&pool).await.unwrap()[INSTALL_ID].clone();
        assert!(first.iter().all(|batch| batch.from.install == install));

        // What is recorded while it is off never leaves, and turning it on
        // again is a new install.
        usage.answered(false).await;
        usage.record(Event::sign_in_started());
        usage.answered(true).await;
        usage.record(Event::screen_viewed("live"));
        let second = until(&mut batches, "screen_viewed").await;
        assert_eq!(names(&second), ["screen_viewed"]);
        assert_ne!(second[0].from.install, install);
        assert_ne!(second[0].from.run, first[0].from.run);
        running.abort();
    }

    #[tokio::test]
    async fn a_pump_started_with_the_switch_off_sends_nothing_and_makes_no_install() {
        let pool = library().await;
        db::update_setting(&pool, key::USAGE_DATA, "false")
            .await
            .unwrap();
        let storage = tempfile::tempdir().unwrap();
        let (kept, mut batches) = mpsc::unbounded_channel();
        let (usage, mut pump) =
            Usage::armed(pool.clone(), storage.path().into(), Arc::new(Kept(kept)));
        pump.flush_every = Duration::ZERO;
        let running = tokio::spawn(pump.run());

        usage.record(Event::sign_in_started());
        // Answered once the pump has read the switch and that event.
        usage.leave().await;
        db::update_setting(&pool, key::USAGE_DATA, "true")
            .await
            .unwrap();
        usage.answered(true).await;
        usage.record(Event::screen_viewed("live"));
        let sent = until(&mut batches, "screen_viewed").await;
        assert_eq!(names(&sent), ["screen_viewed"]);
        running.abort();
    }

    #[tokio::test]
    async fn a_switch_that_cannot_be_read_is_off() {
        let pool = library().await;
        let storage = tempfile::tempdir().unwrap();
        let (kept, mut batches) = mpsc::unbounded_channel();
        let (usage, mut pump) =
            Usage::armed(pool.clone(), storage.path().into(), Arc::new(Kept(kept)));
        pump.flush_every = Duration::ZERO;
        pool.close().await;
        let running = tokio::spawn(pump.run());
        usage.record(Event::sign_in_started());
        usage.leave().await;
        assert!(batches.try_recv().is_err());
        running.abort();
    }

    #[tokio::test]
    async fn switching_off_is_heard_behind_a_full_channel() {
        let pool = library().await;
        let storage = tempfile::tempdir().unwrap();
        let (kept, mut batches) = mpsc::unbounded_channel();
        let (usage, mut pump) = Usage::armed(pool, storage.path().into(), Arc::new(Kept(kept)));
        pump.flush_every = Duration::ZERO;
        for _ in 0..QUEUE_CAP {
            usage.record(Event::sign_in_started());
        }
        let off = usage.answered(false);
        tokio::pin!(off);
        assert!(futures_util::poll!(&mut off).is_pending(), "it waits");
        let running = tokio::spawn(pump.run());
        off.await;
        usage.record(Event::screen_viewed("live"));
        usage.leave().await;
        running.abort();
        let _ = running.await;
        let mut sent = Vec::new();
        while let Ok(batch) = batches.try_recv() {
            sent.push(batch);
        }
        assert!(!names(&sent).contains(&"screen_viewed"));
    }

    /// One run of the app over `storage`, from launch until `during` returns.
    async fn run(
        pool: &SqlitePool,
        storage: &Path,
        during: impl AsyncFnOnce(&Usage),
    ) -> Vec<&'static str> {
        let (kept, mut batches) = mpsc::unbounded_channel();
        let (usage, mut pump) = Usage::armed(pool.clone(), storage.into(), Arc::new(Kept(kept)));
        pump.flush_every = Duration::ZERO;
        let running = tokio::spawn(pump.run());
        usage.record(Event::venue_opened());
        let mut got = until(&mut batches, "venue_opened").await;
        during(&usage).await;
        running.abort();
        let _ = running.await;
        while let Ok(batch) = batches.try_recv() {
            got.push(batch);
        }
        names(&got)
    }

    #[tokio::test]
    async fn a_run_that_did_not_quit_is_told_by_the_next() {
        let pool = library().await;
        let storage = tempfile::tempdir().unwrap();
        let quit = async |usage: &Usage| {
            usage.record(Event::screen_viewed("live"));
            usage.leave().await;
        };
        // Quitting sends what was recorded just before it.
        let first = run(&pool, storage.path(), quit).await;
        assert_eq!(first, ["venue_opened", "screen_viewed"]);
        // It did quit, so the next run has nothing to tell; that one is cut
        // off, after a panic.
        let panic = async |_: &Usage| note_crash(storage.path(), "/b/render/src/lib.rs", 3);
        assert_eq!(run(&pool, storage.path(), panic).await, ["venue_opened"]);
        assert_eq!(
            run(&pool, storage.path(), quit).await,
            [
                "ended_without_quitting",
                "crashed",
                "venue_opened",
                "screen_viewed"
            ]
        );
        // One that dies before its first frame never runs the pump.
        drop(Usage::armed(
            pool.clone(),
            storage.path().into(),
            Arc::new(Kept(mpsc::unbounded_channel().0)),
        ));
        assert_eq!(
            run(&pool, storage.path(), quit).await,
            ["ended_without_quitting", "venue_opened", "screen_viewed"]
        );
    }

    #[tokio::test]
    async fn a_panic_the_app_survives_is_sent_by_the_same_run() {
        let pool = library().await;
        let storage = tempfile::tempdir().unwrap();
        let (kept, mut batches) = mpsc::unbounded_channel();
        let (usage, mut pump) = Usage::armed(pool, storage.path().into(), Arc::new(Kept(kept)));
        pump.flush_every = Duration::ZERO;
        let running = tokio::spawn(pump.run());
        note_crash(storage.path(), "/b/render/src/lib.rs", 3);
        note_library_not_opened(storage.path(), "database is locked");
        usage.noted();
        let sent = until(&mut batches, "library_not_opened").await;
        assert_eq!(names(&sent), ["crashed", "library_not_opened"]);
        running.abort();
    }
}
