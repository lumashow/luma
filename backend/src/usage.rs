//! Anonymous usage data: which steps of the app an install reaches, what
//! hardware it runs on and where it crashed, sent to PostHog so the people
//! who build Luma can see where new users stop.
//!
//! What can be sent is this file. An [`Event`] is a fixed name with
//! properties that are words the code spells ([`Value::Fixed`]), flags and
//! counts. The only text read from the machine is a [`Device`] string (a GPU
//! or computer model, an OS version, a source file of Luma's own), and
//! nothing a person typed, named or opened fits in any of them. There is no
//! account id and no email: an install is a random id, forgotten when the
//! switch goes off.
//!
//! Nothing is sent from a host that did not arm it
//! ([`crate::boot::Boot::usage`]): a debug build, a run with the cloud off,
//! the CLI and the tests. Armed, it is sent unless the person turned it off
//! in Settings ([`crate::settings::key::USAGE_DATA`]); the terms say so.
//!
//! [`Usage::record`] never waits: it is a `try_send` on a bounded channel. A
//! batch that fails or times out is dropped, not retried.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value as Json};
use sqlx::SqlitePool;
use tokio::sync::mpsc;

use crate::database::local::settings as db;
use crate::settings::key;

mod machine;

/// How many events wait behind a send. Past
/// it the oldest is dropped: a machine that is offline for a week must not
/// grow a week of events.
const QUEUE_CAP: usize = 256;
/// The most one request carries.
const BATCH: usize = 64;
/// How long events gather before they are sent together.
const FLUSH_EVERY: Duration = Duration::from_secs(10);
/// How long a send may take before its batch is given up.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// The random id of this install, made when the switch goes on.
const INSTALL_ID: &str = "usage_install_id";
/// The once-per-install events already recorded, comma-joined.
const SEEN: &str = "usage_seen";
/// Where a panic leaves its location for the next launch to send.
const CRASH_FILE: &str = "last-crash.json";

/// One property's value. There is no variant for arbitrary text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// A word the code spells: a reason, an engine, a control's fixed label.
    Fixed(&'static str),
    Flag(bool),
    Count(u32),
    Device(Device),
}

/// Text the machine reports about itself, cut to a short run of plain
/// characters. Only [`Event::app_opened`], [`Event::stage_opened`] and
/// [`Event::crashed`] take one.
#[derive(Debug, Clone, PartialEq, Eq)]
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    name: &'static str,
    once: Once,
    props: Vec<(&'static str, Value)>,
}

/// How often an event of one name is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Once {
    No,
    /// The first time each time the app runs.
    Run,
    /// The first time on this install, remembered across runs.
    Install,
}

impl Event {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            once: Once::No,
            props: Vec::new(),
        }
    }

    fn first(name: &'static str) -> Self {
        Self {
            once: Once::Install,
            ..Self::new(name)
        }
    }

    fn first_this_run(name: &'static str) -> Self {
        Self {
            once: Once::Run,
            ..Self::new(name)
        }
    }

    fn with(mut self, key: &'static str, value: Value) -> Self {
        self.props.push((key, value));
        self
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
        Self::first("venue_created").with("demo", Value::Flag(demo))
    }

    #[must_use]
    pub fn venue_opened() -> Self {
        Self::first("venue_opened")
    }

    #[must_use]
    pub fn import_started(source: &'static str) -> Self {
        Self::first("import_started").with("source", Value::Fixed(source))
    }

    #[must_use]
    pub fn import_finished(source: &'static str) -> Self {
        Self::first("import_finished").with("source", Value::Fixed(source))
    }

    #[must_use]
    pub fn import_failed(source: &'static str) -> Self {
        Self::first("import_failed").with("source", Value::Fixed(source))
    }

    #[must_use]
    pub fn analysis_finished() -> Self {
        Self::first("analysis_finished")
    }

    #[must_use]
    pub fn agent_message_sent(engine: &'static str) -> Self {
        Self::first("agent_message_sent").with("engine", Value::Fixed(engine))
    }

    #[must_use]
    pub fn agent_turn_failed(engine: &'static str, reason: &'static str) -> Self {
        Self::new("agent_turn_failed")
            .with("engine", Value::Fixed(engine))
            .with("reason", Value::Fixed(reason))
    }

    #[must_use]
    pub fn clip_created() -> Self {
        Self::first("clip_created")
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
    /// it ("Back"); a control named after a venue, a song or anything else a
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

/// An event and when it happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamped {
    pub event: Event,
    pub at: DateTime<Utc>,
}

/// What one request carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub install: String,
    pub events: Vec<Stamped>,
}

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    /// Switched off: nothing is kept.
    Off,
    On {
        install: String,
        queue: VecDeque<Stamped>,
        /// A batch is out and has not come back.
        sending: bool,
        /// A flush is already scheduled.
        waking: bool,
    },
}

impl Mode {
    fn on(install: String) -> Self {
        Self::On {
            install,
            queue: VecDeque::new(),
            sending: false,
            waking: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct State {
    mode: Mode,
    /// The once-per-install events already recorded.
    seen: BTreeSet<String>,
    /// The once-a-run events already recorded by this run. Never stored.
    seen_this_run: BTreeSet<&'static str>,
}

#[derive(Debug)]
pub(crate) enum Input {
    Record(Stamped),
    /// The switch is on, for this install id.
    Allow {
        install: String,
    },
    Refuse,
    /// The flush timer fired.
    Flush,
    /// The batch that was out came back, delivered or not.
    Sent,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    Send(Batch),
    /// Feed [`Input::Flush`] back after [`FLUSH_EVERY`].
    Wake,
    /// Persist that this once-per-install event has been recorded.
    Remember(&'static str),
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
    /// On under `install`, or off without one.
    pub(crate) fn new(install: Option<String>, seen: BTreeSet<String>) -> Self {
        Self {
            mode: install.map_or(Mode::Off, Mode::on),
            seen,
            seen_this_run: BTreeSet::new(),
        }
    }
}

pub(crate) fn step(state: &mut State, input: Input) -> Vec<Effect> {
    let mut effects = Vec::new();
    match input {
        Input::Record(stamped) => {
            let once = stamped.event.once;
            let name = stamped.event.name;
            let recorded = match once {
                Once::No => false,
                Once::Run => state.seen_this_run.contains(name),
                Once::Install => state.seen.contains(name),
            };
            if recorded {
                return effects;
            }
            match &mut state.mode {
                Mode::Off => return effects,
                Mode::On {
                    queue,
                    sending,
                    waking,
                    ..
                } => {
                    push(queue, stamped);
                    if once == Once::Install {
                        effects.push(Effect::Remember(name));
                    }
                    if !*sending && !*waking {
                        *waking = true;
                        effects.push(Effect::Wake);
                    }
                }
            }
            match once {
                Once::No => {}
                Once::Run => {
                    state.seen_this_run.insert(name);
                }
                Once::Install => {
                    state.seen.insert(name.to_owned());
                }
            }
        }
        Input::Allow { install } => {
            if state.mode == Mode::Off {
                state.mode = Mode::on(install);
            }
        }
        Input::Refuse => {
            state.mode = Mode::Off;
            effects.push(Effect::Forget);
        }
        Input::Flush => {
            if let Mode::On {
                install,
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
                        install: install.clone(),
                        events: queue.drain(..take).collect(),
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
            json!({
                "event": stamped.event.name,
                "distinct_id": batch.install,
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
            log::debug!("[usage] a batch was not delivered: {error}");
        }
    }
}

enum Message {
    Record(Event),
    Answer(bool),
}

/// The handle every caller records through. Cloning it is cheap; an unarmed
/// one does nothing.
#[derive(Clone, Default)]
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

    /// A handle and the pump that sends what it records. Nothing leaves until
    /// the pump runs, and events recorded before then wait in the channel.
    #[must_use]
    pub fn armed(pool: SqlitePool, storage: PathBuf, sink: Arc<dyn Sink>) -> (Self, Pump) {
        let (tx, rx) = mpsc::channel(QUEUE_CAP);
        (
            Self { tx: Some(tx) },
            Pump {
                rx,
                pool,
                storage,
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
        log::debug!("[usage] {} {:?}", event.name, event.props);
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Message::Record(event));
        }
    }

    /// The switch was set. The setting row is the caller's to write; this
    /// tells the pump, which starts or stops.
    pub fn answered(&self, on: bool) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Message::Answer(on));
        }
    }
}

/// The receiving half: owns the queue and talks to the sink. A host runs it
/// once, after its first frame.
pub struct Pump {
    rx: mpsc::Receiver<Message>,
    pool: SqlitePool,
    storage: PathBuf,
    sink: Arc<dyn Sink>,
    flush_every: Duration,
}

impl Pump {
    pub async fn run(mut self) {
        let rows = db::get_all_settings(&self.pool).await.unwrap_or_default();
        let on = rows
            .get(key::USAGE_DATA)
            .is_none_or(|value| value == "true");
        let seen = rows
            .get(SEEN)
            .map(|joined| {
                joined
                    .split(',')
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let install = match (on, rows.get(INSTALL_ID)) {
            (false, _) => None,
            (true, Some(install)) => Some(install.clone()),
            (true, None) => Some(self.new_install().await),
        };
        let mut state = State::new(install, seen);
        let mut inputs = VecDeque::new();
        if let Some(crash) = take_crash(&self.storage) {
            inputs.push_back(Input::Record(Stamped {
                event: crash,
                at: Utc::now(),
            }));
        }

        let (sent_tx, mut sent_rx) = mpsc::channel::<()>(1);
        let mut wake: Option<tokio::time::Instant> = None;
        loop {
            let input = match inputs.pop_front() {
                Some(input) => input,
                None => tokio::select! {
                    message = self.rx.recv() => match message {
                        Some(Message::Record(event)) => Input::Record(Stamped { event, at: Utc::now() }),
                        Some(Message::Answer(true)) => Input::Allow { install: self.install().await },
                        Some(Message::Answer(false)) => Input::Refuse,
                        // Every handle is gone: the process is leaving.
                        None => return,
                    },
                    () = async { tokio::time::sleep_until(wake.unwrap_or_else(tokio::time::Instant::now)).await }, if wake.is_some() => {
                        wake = None;
                        Input::Flush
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
                    Effect::Remember(_) => {
                        let joined = state.seen.iter().cloned().collect::<Vec<_>>().join(",");
                        if let Err(error) = db::update_setting(&self.pool, SEEN, &joined).await {
                            log::debug!("[usage] {error}");
                        }
                    }
                    Effect::Forget => {
                        if let Err(error) = db::delete_setting(&self.pool, INSTALL_ID).await {
                            log::debug!("[usage] {error}");
                        }
                    }
                }
            }
        }
    }

    /// The stored install id, or a new one.
    async fn install(&self) -> String {
        match db::get_all_settings(&self.pool).await {
            Ok(mut rows) => match rows.remove(INSTALL_ID) {
                Some(install) => install,
                None => self.new_install().await,
            },
            Err(_) => self.new_install().await,
        }
    }

    async fn new_install(&self) -> String {
        let install = uuid::Uuid::new_v4().to_string();
        if let Err(error) = db::update_setting(&self.pool, INSTALL_ID, &install).await {
            log::debug!("[usage] {error}");
        }
        install
    }
}

/// Leave where a panic was raised for the next launch to send. Called from a
/// panic hook: it allocates little and writes one small file.
pub fn note_crash(storage: &Path, file: &str, line: u32) {
    let note = json!({ "file": source_file(file), "line": line, "version": crate::VERSION });
    let _ = std::fs::write(storage.join(CRASH_FILE), note.to_string());
}

/// The crash the last run left, if any. The file is removed whether or not
/// it could be read, so one crash is reported once.
fn take_crash(storage: &Path) -> Option<Event> {
    let path = storage.join(CRASH_FILE);
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let note: Json = serde_json::from_str(&text).ok()?;
    Some(Event::crashed(
        note.get("file")?.as_str()?,
        u32::try_from(note.get("line")?.as_u64()?).ok()?,
        note.get("version")?.as_str()?,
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
            Event::import_started("file"),
            Event::import_finished("file"),
            Event::import_failed("file"),
            Event::analysis_finished(),
            Event::agent_message_sent("claude"),
            Event::agent_turn_failed("claude", "provider_status"),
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
        }
    }

    fn on() -> State {
        State::new(Some("install".into()), BTreeSet::new())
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
        let mut state = State::new(None, BTreeSet::new());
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
                Input::Allow {
                    install: "second".into(),
                },
                Input::Record(stamped(Event::sign_in_finished())),
                Input::Flush,
            ],
        );
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].install, "second");
        assert_eq!(batches[0].events, vec![stamped(Event::sign_in_finished())]);
    }

    #[test]
    fn only_the_machine_describes_itself_in_text() {
        let hostile = "Julian's MacBook\n/Users/julian/Music/Halcyon Hall — set.mp3 <b>\"x\"</b> julian@example.com";
        for event in every_event(hostile) {
            for (key, value) in &event.props {
                let Value::Device(device) = value else {
                    continue;
                };
                assert!(
                    matches!(event.name, "app_opened" | "stage_opened" | "crashed"),
                    "{} carries machine text in {key}",
                    event.name
                );
                let text = device.as_str();
                assert!(text.len() <= Device::MAX);
                assert!(
                    text.chars()
                        .all(|c| c.is_ascii_alphanumeric() || " .,_()+-/".contains(c)),
                    "{key} kept {text:?}"
                );
                assert!(!text.contains('@') && !text.contains('\n'));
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
    fn a_first_time_event_is_sent_once_per_install() {
        let mut state = on();
        let effects = step(&mut state, Input::Record(stamped(Event::clip_created())));
        assert!(effects.contains(&Effect::Remember("clip_created")));
        step(&mut state, Input::Record(stamped(Event::clip_created())));
        let batches = drive(&mut state, vec![Input::Flush]);
        assert_eq!(batches[0].events.len(), 1);

        // And not again by a later run that loaded what was remembered.
        let mut next = State::new(
            Some("install".into()),
            BTreeSet::from(["clip_created".to_owned()]),
        );
        step(&mut next, Input::Record(stamped(Event::clip_created())));
        assert!(drive(&mut next, vec![Input::Flush]).is_empty());
    }

    #[test]
    fn a_once_a_run_event_is_not_remembered_for_the_next_run() {
        let gpu = || Gpu {
            name: Device::new("Apple M2"),
            backend: "metal",
            kind: "integrated",
        };
        let mut state = on();
        let effects = step(
            &mut state,
            Input::Record(stamped(Event::stage_opened(gpu()))),
        );
        assert!(!effects.iter().any(|e| matches!(e, Effect::Remember(_))));
        step(
            &mut state,
            Input::Record(stamped(Event::stage_opened(gpu()))),
        );
        let batches = drive(&mut state, vec![Input::Flush]);
        assert_eq!(batches[0].events.len(), 1);
        // What is stored for the next run does not hold it.
        assert!(state.seen.is_empty());
    }

    #[test]
    fn every_event_tells_posthog_to_keep_no_person_and_no_place() {
        let batch = Batch {
            install: "install".into(),
            events: every_event("gpu").into_iter().map(stamped).collect(),
        };
        let body = body("phc_test", &batch);
        for event in body["batch"].as_array().unwrap() {
            assert_eq!(event["distinct_id"], "install");
            assert_eq!(event["properties"]["$process_person_profile"], false);
            assert_eq!(event["properties"]["$geoip_disable"], true);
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
        let (usage, pump) = Usage::armed(library().await, PathBuf::new(), Arc::new(Never));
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
        let (kept, mut batches) = mpsc::unbounded_channel();
        let (usage, mut pump) = Usage::armed(pool.clone(), PathBuf::new(), Arc::new(Kept(kept)));
        pump.flush_every = Duration::ZERO;
        let running = tokio::spawn(pump.run());

        // Nobody has touched the switch: it is on.
        usage.record(Event::sign_in_started());
        usage.record(Event::sign_in_finished());
        let first = until(&mut batches, "sign_in_finished").await;
        assert_eq!(names(&first), ["sign_in_started", "sign_in_finished"]);
        let install = db::get_all_settings(&pool).await.unwrap()[INSTALL_ID].clone();
        assert!(first.iter().all(|batch| batch.install == install));

        // What is recorded while it is off never leaves, and turning it on
        // again is a new install.
        usage.answered(false);
        usage.record(Event::sign_in_started());
        usage.answered(true);
        usage.record(Event::screen_viewed("live"));
        let second = until(&mut batches, "screen_viewed").await;
        assert_eq!(names(&second), ["screen_viewed"]);
        assert_ne!(second[0].install, install);
        running.abort();
    }

    #[tokio::test]
    async fn a_pump_started_with_the_switch_off_sends_nothing_and_makes_no_install() {
        let pool = library().await;
        db::update_setting(&pool, key::USAGE_DATA, "false")
            .await
            .unwrap();
        let (kept, mut batches) = mpsc::unbounded_channel();
        let (usage, mut pump) = Usage::armed(pool.clone(), PathBuf::new(), Arc::new(Kept(kept)));
        pump.flush_every = Duration::ZERO;
        let running = tokio::spawn(pump.run());

        usage.record(Event::sign_in_started());
        usage.answered(true);
        usage.record(Event::screen_viewed("live"));
        let sent = until(&mut batches, "screen_viewed").await;
        assert_eq!(names(&sent), ["screen_viewed"]);
        running.abort();
    }
}
