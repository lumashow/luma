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
//! the CLI and the tests. Armed, nothing is sent until the person has
//! answered the notice ([`crate::settings::key::USAGE_DATA`]); events
//! recorded before that wait in memory and are sent or dropped by the answer.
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

/// How many events wait, held for an answer or queued behind a send. Past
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
/// characters. Only [`Event::app_opened`] and [`Event::crashed`] take one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device(String);

impl Device {
    const MAX: usize = 64;

    #[must_use]
    pub fn new(text: &str) -> Self {
        let kept: String = text
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || " ._()+-/".contains(*c))
            .take(Self::MAX)
            .collect();
        Self(kept.trim().to_owned())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What the machine is, coarsely: enough to say which hardware the stage is
/// slow on, and nothing that names the machine or its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hardware {
    pub os_version: Device,
    /// The computer's model where the system names one (`Mac14,7`).
    pub model: Option<Device>,
    pub gpu: Device,
    /// `metal`, `vulkan`, `dx12`, `gl`.
    pub gpu_backend: &'static str,
    /// `integrated`, `discrete`, `virtual`, `cpu`, `other`.
    pub gpu_kind: &'static str,
    pub cpu_cores: u32,
    pub ram_gb: u32,
    pub display_width: u32,
    pub display_height: u32,
    /// The display's scale factor, in hundredths.
    pub display_scale: u32,
    pub display_hz: u32,
}

/// One session's stage frame rate, as ranges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameRate {
    pub median_ms: f64,
    /// The share of frames slower than 30 a second, 0..=1.
    pub slow_share: f64,
    pub quality: &'static str,
    pub render_scale: u32,
    pub width: u32,
    pub height: u32,
}

/// Something that happened, by a fixed name. Built only by the constructors
/// below, so the list of them is the list of what Luma can send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    name: &'static str,
    /// Sent the first time on this install and never again.
    once: bool,
    props: Vec<(&'static str, Value)>,
}

impl Event {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            once: false,
            props: Vec::new(),
        }
    }

    fn first(name: &'static str) -> Self {
        Self {
            once: true,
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
            .with("gpu", Value::Device(hardware.gpu))
            .with("gpu_backend", Value::Fixed(hardware.gpu_backend))
            .with("gpu_kind", Value::Fixed(hardware.gpu_kind))
            .with("cpu_cores", Value::Count(hardware.cpu_cores))
            .with("ram_gb", Value::Count(hardware.ram_gb))
            .with("display_width", Value::Count(hardware.display_width))
            .with("display_height", Value::Count(hardware.display_height))
            .with("display_scale", Value::Count(hardware.display_scale))
            .with("display_hz", Value::Count(hardware.display_hz));
        if let Some(model) = hardware.model {
            event = event.with("model", Value::Device(model));
        }
        event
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

    #[must_use]
    pub fn venue_opened(demo: bool) -> Self {
        Self::first("venue_opened").with("demo", Value::Flag(demo))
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
        Self::new("frame_rate")
            .with("fps", Value::Fixed(fps_range(rate.median_ms)))
            .with("slow_frames", Value::Fixed(share_range(rate.slow_share)))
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
        _ => "58_up",
    }
}

fn share_range(share: f64) -> &'static str {
    match share {
        share if share < 0.01 => "under_1_percent",
        share if share < 0.05 => "1_to_5_percent",
        share if share < 0.25 => "5_to_25_percent",
        _ => "25_percent_up",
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
    /// The notice has not been answered: events wait, and nothing is sent.
    Held(VecDeque<Stamped>),
    On {
        install: String,
        queue: VecDeque<Stamped>,
        /// A batch is out and has not come back.
        sending: bool,
        /// A flush is already scheduled.
        waking: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct State {
    mode: Mode,
    /// The once-per-install events already recorded.
    seen: BTreeSet<String>,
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
    pub(crate) fn new(
        answer: Option<bool>,
        install: Option<String>,
        seen: BTreeSet<String>,
    ) -> Self {
        let mode = match (answer, install) {
            (None, _) => Mode::Held(VecDeque::new()),
            (Some(true), Some(install)) => Mode::On {
                install,
                queue: VecDeque::new(),
                sending: false,
                waking: false,
            },
            // On with no id cannot send; `Allow` supplies one.
            (Some(true), None) => Mode::Held(VecDeque::new()),
            (Some(false), _) => Mode::Off,
        };
        Self { mode, seen }
    }
}

pub(crate) fn step(state: &mut State, input: Input) -> Vec<Effect> {
    let mut effects = Vec::new();
    match input {
        Input::Record(stamped) => {
            let once = stamped.event.once;
            let name = stamped.event.name;
            if once && state.seen.contains(name) {
                return effects;
            }
            match &mut state.mode {
                Mode::Off => return effects,
                Mode::Held(held) => push(held, stamped),
                Mode::On {
                    queue,
                    sending,
                    waking,
                    ..
                } => {
                    push(queue, stamped);
                    if once {
                        effects.push(Effect::Remember(name));
                    }
                    if !*sending && !*waking {
                        *waking = true;
                        effects.push(Effect::Wake);
                    }
                }
            }
            if once {
                state.seen.insert(name.to_owned());
            }
        }
        Input::Allow { install } => {
            let queue = match std::mem::replace(&mut state.mode, Mode::Off) {
                Mode::Held(held) => held,
                Mode::Off => VecDeque::new(),
                on @ Mode::On { .. } => {
                    state.mode = on;
                    return effects;
                }
            };
            effects.extend(
                queue
                    .iter()
                    .filter(|stamped| stamped.event.once)
                    .map(|stamped| Effect::Remember(stamped.event.name)),
            );
            let waking = !queue.is_empty();
            if waking {
                effects.push(Effect::Wake);
            }
            state.mode = Mode::On {
                install,
                queue,
                sending: false,
                waking,
            };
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
    pub fn record(&self, event: Event) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Message::Record(event));
        }
    }

    /// The switch was set. The setting row is the caller's to write; this
    /// tells the pump, which sends or drops what it was holding.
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
        let answer = rows.get(key::USAGE_DATA).map(|value| value == "true");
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
        let mut state = State::new(answer, rows.get(INSTALL_ID).cloned(), seen);
        let mut inputs = VecDeque::new();
        if answer == Some(true) && !rows.contains_key(INSTALL_ID) {
            inputs.push_back(Input::Allow {
                install: self.new_install().await,
            });
        }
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
            gpu: Device::new(text),
            gpu_backend: "metal",
            gpu_kind: "integrated",
            cpu_cores: 8,
            ram_gb: 16,
            display_width: 3024,
            display_height: 1964,
            display_scale: 200,
            display_hz: 120,
        }
    }

    /// One of every event, built from the worst text a caller could hand in.
    fn every_event(text: &str) -> Vec<Event> {
        vec![
            Event::app_opened(hardware(text)),
            Event::sign_in_started(),
            Event::sign_in_finished(),
            Event::sign_in_failed("verify", "wrong_code"),
            Event::venue_opened(true),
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
                slow_share: 0.02,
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
        State::new(Some(true), Some("install".into()), BTreeSet::new())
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
    fn switched_off_nothing_is_kept_or_sent() {
        let mut state = State::new(Some(false), Some("install".into()), BTreeSet::new());
        let mut inputs: Vec<Input> = every_event("gpu")
            .into_iter()
            .map(|event| Input::Record(stamped(event)))
            .collect();
        inputs.push(Input::Flush);
        assert!(drive(&mut state, inputs).is_empty());
        assert_eq!(state.mode, Mode::Off);
    }

    #[test]
    fn nothing_is_sent_before_the_notice_is_answered() {
        let mut state = State::new(None, None, BTreeSet::new());
        let batches = drive(
            &mut state,
            vec![
                Input::Record(stamped(Event::sign_in_started())),
                Input::Flush,
            ],
        );
        assert!(batches.is_empty());

        // Yes sends what waited, under the id the answer came with.
        let batches = drive(
            &mut state,
            vec![
                Input::Allow {
                    install: "fresh".into(),
                },
                Input::Flush,
            ],
        );
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].install, "fresh");
        assert_eq!(batches[0].events, vec![stamped(Event::sign_in_started())]);
    }

    #[test]
    fn refusing_drops_what_waited_and_forgets_the_install() {
        let mut state = State::new(None, None, BTreeSet::new());
        step(&mut state, Input::Record(stamped(Event::sign_in_started())));
        let effects = step(&mut state, Input::Refuse);
        assert_eq!(effects, vec![Effect::Forget]);
        // Turning it on later starts empty, under a new id.
        let batches = drive(
            &mut state,
            vec![
                Input::Allow {
                    install: "second".into(),
                },
                Input::Flush,
            ],
        );
        assert!(batches.is_empty());

        let mut state = on();
        step(&mut state, Input::Record(stamped(Event::sign_in_started())));
        assert_eq!(step(&mut state, Input::Refuse), vec![Effect::Forget]);
        assert!(drive(&mut state, vec![Input::Flush]).is_empty());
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
                    matches!(event.name, "app_opened" | "crashed"),
                    "{} carries machine text in {key}",
                    event.name
                );
                let text = device.as_str();
                assert!(text.len() <= Device::MAX);
                assert!(
                    text.chars()
                        .all(|c| c.is_ascii_alphanumeric() || " ._()+-/".contains(c)),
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
            Some(true),
            Some("install".into()),
            BTreeSet::from(["clip_created".to_owned()]),
        );
        step(&mut next, Input::Record(stamped(Event::clip_created())));
        assert!(drive(&mut next, vec![Input::Flush]).is_empty());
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
    async fn the_pump_sends_after_a_yes_and_forgets_the_install_on_a_no() {
        let pool = library().await;
        let (kept, mut batches) = mpsc::unbounded_channel();
        let (usage, mut pump) = Usage::armed(pool.clone(), PathBuf::new(), Arc::new(Kept(kept)));
        pump.flush_every = Duration::ZERO;
        let running = tokio::spawn(pump.run());

        // Recorded before the answer, sent only once it is yes.
        usage.record(Event::sign_in_started());
        usage.answered(true);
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
}
