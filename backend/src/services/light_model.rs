//! One long-lived Python worker (`python/light/serve.py`) keeps the model
//! loaded, and one task owns it: it keeps the newest request of each deck, a
//! playing deck's first, and asks the worker one at a time. A request is never cut off mid-reply, since
//! killing the worker would load the model again; the reply to a request its
//! deck has moved on from is thrown away instead. A worker that dies is
//! started again by the next request.
//!
//! The model writes clips, as a score's are, and streams them: each bar's
//! as soon as it is made, so a deck is lit from its first bar while the rest
//! of the track is still being made. Judged, it makes several candidates, has
//! its judges pick one, and sends that one's clips at the end.
//!
//! Each result is kept on disk, named by the track, its grid, the venue's
//! heads, the model and whether it was judged, so the same track in the same
//! venue loads at once the next time.
//!
//! The worker speaks JSON lines. A request:
//!
//! ```json
//! {"id": 1, "audio": "/abs/track.mp3",
//!  "grid": {"beats": [0.5, 1.0], "downbeats": [0.5], "beats_per_bar": 4},
//!  "library": "/abs/luma.db", "venue_id": "…", "resources_root": "/abs",
//!  "cells": [{"id": "fixture:0", "position": [0.0, 1.0, 2.0]}],
//!  "judged": false, "model": "40000"}
//! ```
//!
//! `model` names a checkpoint, `weights/<model>.pt` in the worker's folder
//! ([`models_in`]); it is left out when the folder has none.
//!
//! Any number of `{"id": 1, "progress": "…"}` and `{"id": 1, "clips": {"<id>":
//! <clip>, …}, "through": 16.0}`, each clip as a score stores it and final up
//! to beat `through`, then `{"id": 1, "ok": {}}` or `{"id": 1, "err": "…"}`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::mpsc;

use crate::models::beat_grid::BeatGrid;
use crate::preprocessing::WorkerEnvironment;
use crate::storage::StorageRoot;

const RESOURCE: &str = "light";
const CACHE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub(crate) type Clips = BTreeMap<String, luma_patterns::Clip>;

/// What a deck asks light for: its track, the track's grid, and the venue's
/// heads, `(fixture:head, position)` in the engine's order.
#[derive(Clone, Debug)]
pub(crate) struct LightRequest {
    pub audio: PathBuf,
    /// The track's audio hash.
    pub hash: String,
    pub grid: BeatGrid,
    pub venue_id: String,
    pub cells: Vec<(String, [f32; 3])>,
    /// The checkpoint to make it with, one of [`MakeLight::models`]; `None`
    /// is the worker's own default.
    pub model: Option<String>,
    /// Judge candidates and send the chosen one whole, rather than stream
    /// one as it is made.
    pub judged: bool,
}

#[derive(Debug)]
pub(crate) enum LightEvent {
    Progress(String),
    /// More clips, final up to beat `through`: what the model makes from
    /// there on may still begin. Light read from disk comes whole.
    Clips {
        clips: Clips,
        through: f64,
    },
    Done(Result<(), String>),
}

/// Hears one request's progress and then its outcome, unless its deck asks
/// again or is forgotten first.
pub(crate) type Reply = Box<dyn FnMut(LightEvent) + Send>;

pub(crate) trait MakeLight: Send + Sync {
    /// `reply` is never called
    /// before this returns: the caller may hold a lock `reply` takes.
    fn make(&self, deck: u8, urgent: bool, request: LightRequest, reply: Reply);
    fn forget(&self, deck: u8);
    /// The checkpoints light can be made with, oldest first; empty while
    /// they are not known yet, or when the worker has only its default.
    fn models(&self) -> Vec<String>;
}

/// The checkpoints in a worker's `weights` folder: the stems of its `.pt`
/// files, by number where they are numbers (training steps), numbers first,
/// then by name.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ia = a.as_bytes();
    let mut ib = b.as_bytes();
    while !ia.is_empty() && !ib.is_empty() {
        let da = ia[0].is_ascii_digit();
        let db = ib[0].is_ascii_digit();
        if da && db {
            let la = ia.iter().take_while(|c| c.is_ascii_digit()).count();
            let lb = ib.iter().take_while(|c| c.is_ascii_digit()).count();
            let na = std::str::from_utf8(&ia[..la])
                .ok()
                .and_then(|s| s.parse::<u128>().ok());
            let nb = std::str::from_utf8(&ib[..lb])
                .ok()
                .and_then(|s| s.parse::<u128>().ok());
            let ord = na.cmp(&nb).then_with(|| la.cmp(&lb));
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
            ia = &ia[la..];
            ib = &ib[lb..];
        } else {
            let ord = ia[0].cmp(&ib[0]);
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
            ia = &ia[1..];
            ib = &ib[1..];
        }
    }
    ia.len().cmp(&ib.len())
}

pub(crate) fn models_in(weights: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(weights) else {
        return Vec::new();
    };
    let mut models: Vec<String> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "pt"))
        .filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned()))
        .collect();
    models.sort_by(|a, b| match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => natural_cmp(a, b),
    });
    models
}

/// `None` when this build has no light worker: the model is not part of the
/// app, and is offered wherever a `python/light` folder is installed beside
/// the other workers.
pub(crate) fn new(
    workers: &WorkerEnvironment,
    storage: &StorageRoot,
    resources_root: &Path,
) -> Option<Arc<dyn MakeLight>> {
    if !workers.has_resource(RESOURCE) {
        return None;
    }
    let workers = workers.clone();
    let prepare = move || {
        let dir = workers.deploy_resource(RESOURCE)?;
        let version = crate::runtime::python::deployed_resource_hash(&dir)
            .ok_or_else(|| format!("{} was not deployed whole", dir.display()))?;
        let mut env = vec![("PYTHONUNBUFFERED".to_string(), PathBuf::from("1"))];
        if crate::runtime::ffmpeg::ffmpeg_dir().is_some() {
            env.push(("LUMA_FFMPEG".into(), crate::runtime::ffmpeg::ffmpeg_path()));
        }
        let python = workers.clone();
        Ok(Launch {
            program: Box::new(move || python.python()),
            args: vec![dir.join("serve.py")],
            models: models_in(&dir.join("weights")),
            dir,
            env,
            version,
        })
    };
    Some(Arc::new(LightModel::new(
        Box::new(prepare),
        storage.luma_db_path(),
        resources_root.to_path_buf(),
        storage.deck_light_dir(),
    )))
}

pub(crate) struct Launch {
    /// Finds the interpreter, each time the worker starts: the worker's
    /// folder (and the models in it) is known before Python is set up.
    pub program: Interpreter,
    pub args: Vec<PathBuf>,
    pub dir: PathBuf,
    pub env: Vec<(String, PathBuf)>,
    /// Changes whenever the worker's folder does: part of every kept
    /// result's name.
    pub version: String,
    pub models: Vec<String>,
}

pub(crate) type Interpreter = Box<dyn Fn() -> Result<PathBuf, String> + Send + Sync>;

type Prepared = Arc<Mutex<Option<Arc<Launch>>>>;

pub(crate) type Prepare = Box<dyn Fn() -> Result<Launch, String> + Send + Sync>;

enum Message {
    Make {
        deck: u8,
        urgent: bool,
        request: Box<LightRequest>,
        reply: Reply,
    },
    Forget {
        deck: u8,
    },
}

pub(crate) struct LightModel {
    messages: mpsc::UnboundedSender<Message>,
    owner: Mutex<Option<Owner>>,
    launch: Prepared,
}

impl LightModel {
    /// The worker's folder is
    /// deployed at once, on a thread of its own, so its models are known
    /// before anything asks for light.
    pub(crate) fn new(
        prepare: Prepare,
        library: PathBuf,
        resources_root: PathBuf,
        cache: PathBuf,
    ) -> Self {
        let (messages, inbox) = mpsc::unbounded_channel();
        let prepare = Arc::new(prepare);
        let launch = Prepared::default();
        {
            let (prepare, launch) = (prepare.clone(), launch.clone());
            std::thread::spawn(move || {
                prepared(&prepare, &launch).ok();
            });
        }
        Self {
            messages,
            owner: Mutex::new(Some(Owner {
                inbox,
                prepare,
                library,
                resources_root,
                cache,
                launch: launch.clone(),
                worker: None,
                next_id: 0,
            })),
            launch,
        }
    }

    fn send(&self, message: Message) {
        if let Some(owner) = self.owner.lock().expect("light model poisoned").take() {
            tokio::spawn(owner.run());
        }
        let _ = self.messages.send(message);
    }
}

impl MakeLight for LightModel {
    fn make(&self, deck: u8, urgent: bool, request: LightRequest, reply: Reply) {
        self.send(Message::Make {
            deck,
            urgent,
            request: Box::new(request),
            reply,
        });
    }

    fn forget(&self, deck: u8) {
        self.send(Message::Forget { deck });
    }

    fn models(&self) -> Vec<String> {
        self.launch
            .lock()
            .expect("light model poisoned")
            .as_ref()
            .map(|launch| launch.models.clone())
            .unwrap_or_default()
    }
}

fn prepared(prepare: &Prepare, slot: &Prepared) -> Result<Arc<Launch>, String> {
    if let Some(launch) = slot.lock().expect("light model poisoned").clone() {
        return Ok(launch);
    }
    let launch = Arc::new(prepare()?);
    *slot.lock().expect("light model poisoned") = Some(launch.clone());
    Ok(launch)
}

struct Worker {
    // Held so the process is killed and reaped when the worker is dropped.
    _child: Child,
    stdin: ChildStdin,
    replies: Lines<BufReader<ChildStdout>>,
}

struct Queued {
    seq: u64,
    urgent: bool,
    request: LightRequest,
    reply: Reply,
}

struct Flight {
    deck: u8,
    seq: u64,
    id: u64,
    out: PathBuf,
    made: Clips,
    reply: Reply,
}

#[derive(Deserialize)]
struct WorkerReply {
    id: u64,
    progress: Option<String>,
    clips: Option<Clips>,
    through: Option<f64>,
    ok: Option<Value>,
    err: Option<String>,
}

#[derive(Default)]
struct Queue {
    waiting: BTreeMap<u8, Queued>,
    /// The newest request of each deck; a reply to any other is stale.
    latest: HashMap<u8, u64>,
    seq: u64,
}

impl Queue {
    fn take(&mut self, message: Message) {
        self.seq += 1;
        match message {
            Message::Make {
                deck,
                urgent,
                request,
                reply,
            } => {
                self.latest.insert(deck, self.seq);
                let queued = Queued {
                    seq: self.seq,
                    urgent,
                    request: *request,
                    reply,
                };
                self.waiting.insert(deck, queued);
            }
            Message::Forget { deck } => {
                self.latest.insert(deck, self.seq);
                self.waiting.remove(&deck);
            }
        }
    }

    fn next(&mut self) -> Option<(u8, Queued)> {
        let deck = self
            .waiting
            .iter()
            .min_by_key(|(_, queued)| (!queued.urgent, queued.seq))
            .map(|(deck, _)| *deck)?;
        self.waiting.remove_entry(&deck)
    }
}

struct Owner {
    inbox: mpsc::UnboundedReceiver<Message>,
    prepare: Arc<Prepare>,
    library: PathBuf,
    resources_root: PathBuf,
    cache: PathBuf,
    launch: Prepared,
    worker: Option<Worker>,
    next_id: u64,
}

impl Owner {
    async fn run(mut self) {
        let mut queue = Queue::default();
        let mut flight: Option<Flight> = None;
        loop {
            while flight.is_none() {
                while let Ok(message) = self.inbox.try_recv() {
                    queue.take(message);
                }
                let Some((deck, queued)) = queue.next() else {
                    break;
                };
                flight = self.begin(deck, queued).await;
            }
            tokio::select! {
                message = self.inbox.recv() => match message {
                    Some(message) => queue.take(message),
                    None => return,
                },
                line = next_line(&mut self.worker), if flight.is_some() => {
                    let mut current = flight.take().expect("a request is in flight");
                    let fresh = queue.latest.get(&current.deck) == Some(&current.seq);
                    match self.answer(&mut current, line, fresh).await {
                        Some(outcome) if fresh => (current.reply)(LightEvent::Done(outcome)),
                        Some(_) => {}
                        None => flight = Some(current),
                    }
                }
            }
        }
    }

    /// Start answering `queued`: from disk when it was made before, else by
    /// the worker. `None` when it has been answered already.
    async fn begin(&mut self, deck: u8, mut queued: Queued) -> Option<Flight> {
        let started = self.ask(&queued.request).await;
        let (id, out) = match started {
            Ok(Asked::Kept(clips)) => {
                (queued.reply)(LightEvent::Clips {
                    clips,
                    through: f64::INFINITY,
                });
                (queued.reply)(LightEvent::Done(Ok(())));
                return None;
            }
            Ok(Asked::Worker { id, out }) => (id, out),
            Err(message) => {
                (queued.reply)(LightEvent::Done(Err(message)));
                return None;
            }
        };
        Some(Flight {
            deck,
            seq: queued.seq,
            id,
            out,
            made: Clips::new(),
            reply: queued.reply,
        })
    }

    async fn ask(&mut self, request: &LightRequest) -> Result<Asked, String> {
        let (prepare, slot) = (self.prepare.clone(), self.launch.clone());
        let launch = tokio::task::spawn_blocking(move || prepared(&prepare, &slot))
            .await
            .map_err(|error| format!("The light model did not start: {error}"))??;
        let out = self
            .cache
            .join(format!("{}.json", key(request, &launch.version)));
        if let Some(clips) = read(&out).await {
            return Ok(Asked::Kept(clips));
        }
        tokio::fs::create_dir_all(&self.cache)
            .await
            .map_err(|error| format!("Could not make {}: {error}", self.cache.display()))?;
        if self.worker.is_none() {
            self.worker = Some(start(&launch)?);
        }
        self.next_id += 1;
        let id = self.next_id;
        let line = self.request_line(id, request);
        let worker = self.worker.as_mut().expect("started above");
        if let Err(error) = worker.stdin.write_all(format!("{line}\n").as_bytes()).await {
            self.worker = None;
            return Err(format!("The light model stopped: {error}"));
        }
        Ok(Asked::Worker { id, out })
    }

    fn request_line(&self, id: u64, request: &LightRequest) -> Value {
        let mut line = json!({
            "id": id,
            "audio": request.audio,
            "grid": grid(&request.grid),
            "library": self.library,
            "venue_id": request.venue_id,
            "resources_root": self.resources_root,
            "cells": request
                .cells
                .iter()
                .map(|(id, position)| json!({ "id": id, "position": position }))
                .collect::<Vec<_>>(),
            "judged": request.judged,
        });
        if let Some(model) = &request.model {
            line["model"] = json!(model);
        }
        line
    }

    /// Take one line from the worker for `flight`. `Some` is its outcome,
    /// `None` that it is still being answered.
    async fn answer(
        &mut self,
        flight: &mut Flight,
        line: std::io::Result<Option<String>>,
        fresh: bool,
    ) -> Option<Result<(), String>> {
        let line = match line {
            Ok(Some(line)) => line,
            Ok(None) | Err(_) => {
                self.worker = None;
                return Some(Err("The light model stopped".into()));
            }
        };
        let Ok(reply) = serde_json::from_str::<WorkerReply>(&line) else {
            log::warn!("[light] the worker said something that is not a reply: {line}");
            return None;
        };
        if reply.id != flight.id {
            return None;
        }
        if let Some(error) = reply.err {
            return Some(Err(error));
        }
        if let Some(clips) = reply.clips {
            flight.made.extend(clips.clone());
            if fresh {
                (flight.reply)(LightEvent::Clips {
                    clips,
                    through: reply.through.unwrap_or(0.),
                });
            }
        }
        if reply.ok.is_some() {
            let (cache, out) = (self.cache.clone(), flight.out.clone());
            let made = std::mem::take(&mut flight.made);
            // Kept before it is said to be done, so asking again reads it.
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(error) = keep(&out, &made) {
                    log::warn!("[light] could not keep {}: {error}", out.display());
                }
                crate::perform::deck_media::evict(&cache, &out, &Default::default(), CACHE_BYTES);
            })
            .await;
            return Some(Ok(()));
        }
        if let (Some(progress), true) = (reply.progress, fresh) {
            (flight.reply)(LightEvent::Progress(progress));
        }
        None
    }
}

enum Asked {
    /// Made before, and kept.
    Kept(Clips),
    /// Asked of the worker as `id`, to write `out`.
    Worker { id: u64, out: PathBuf },
}

/// The worker's next line, or never when there is no worker.
async fn next_line(worker: &mut Option<Worker>) -> std::io::Result<Option<String>> {
    match worker {
        Some(worker) => worker.replies.next_line().await,
        None => std::future::pending().await,
    }
}

fn start(launch: &Launch) -> Result<Worker, String> {
    let program = (launch.program)()?;
    let mut command = crate::runtime::command::async_command(&program);
    command
        .args(&launch.args)
        .current_dir(&launch.dir)
        .envs(launch.env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|error| {
        format!(
            "Could not start the light model {}: {error}",
            program.display()
        )
    })?;
    let stdin = child.stdin.take().ok_or("The light model has no stdin")?;
    let stdout = child.stdout.take().ok_or("The light model has no stdout")?;
    Ok(Worker {
        _child: child,
        stdin,
        replies: BufReader::new(stdout).lines(),
    })
}

/// A grid with no downbeats counts from its
/// offset, as [`BeatGrid::timeline`] does.
fn grid(grid: &BeatGrid) -> Value {
    let downbeats = if grid.downbeats.is_empty() {
        vec![grid.downbeat_offset]
    } else {
        grid.downbeats.clone()
    };
    json!({
        "beats": grid.beats,
        "downbeats": downbeats,
        "beats_per_bar": grid.beats_per_bar,
    })
}

fn key(request: &LightRequest, version: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(request.hash.as_bytes());
    hasher.update([0]);
    hasher.update(grid(&request.grid).to_string().as_bytes());
    for (id, position) in &request.cells {
        hasher.update(id.as_bytes());
        hasher.update([0]);
        for axis in position {
            hasher.update(axis.to_le_bytes());
        }
    }
    hasher.update(version.as_bytes());
    if let Some(model) = &request.model {
        hasher.update([0]);
        hasher.update(model.as_bytes());
    }
    hasher.update([u8::from(request.judged)]);
    format!("{:x}", hasher.finalize())[..32].to_string()
}

/// Keep `clips` at `out`, whole or not at all.
fn keep(out: &Path, clips: &Clips) -> Result<(), String> {
    let part = out.with_extension("part");
    let json = serde_json::to_vec(clips).map_err(|error| error.to_string())?;
    std::fs::write(&part, json).map_err(|error| error.to_string())?;
    std::fs::rename(&part, out).map_err(|error| error.to_string())
}

/// The clips kept at `out`; `None` when there are none to read, so they are
/// made again.
async fn read(out: &Path) -> Option<Clips> {
    let out = out.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(&out).ok()?;
        match serde_json::from_slice(&bytes) {
            Ok(clips) => {
                crate::perform::deck_media::mark_used(&out);
                Some(clips)
            }
            Err(error) => {
                log::warn!("[light] {} is not clips: {error}", out.display());
                None
            }
        }
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    const STUB: &str = r#"
import json, os, sys, time
def note(text):
    with open(os.environ["STUB_LOG"], "a") as log:
        log.write(text + "\n")
note("start")
for line in sys.stdin:
    request = json.loads(line)
    name = os.path.basename(request["audio"])
    note("run " + name)
    note("model " + request.get("model", "default"))
    print(json.dumps({"id": request["id"], "progress": "listening to " + name}), flush=True)
    if name.startswith("die"):
        sys.exit(1)
    def bar(n):
        clip = {"name": name, "start": 4.0 * n, "duration": 4.0, "seed": n,
                "graph": {"version": 5, "nodes": {}}}
        print(json.dumps({"id": request["id"], "clips": {"bar%d" % n: clip}, "through": 4.0 * (n + 1)}), flush=True)
    bar(0)
    if name.startswith("slow"):
        while not os.path.exists(os.environ["STUB_GATE"]):
            time.sleep(0.01)
    bar(1)
    print(json.dumps({"id": request["id"], "ok": {}}), flush=True)
"#;

    struct Stub {
        dir: tempfile::TempDir,
        heard: HashMap<String, Clips>,
        events: mpsc::UnboundedReceiver<(String, LightEvent)>,
        sender: mpsc::UnboundedSender<(String, LightEvent)>,
    }

    impl Stub {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("serve.py"), STUB).unwrap();
            let (sender, events) = mpsc::unbounded_channel();
            Self {
                dir,
                heard: HashMap::new(),
                events,
                sender,
            }
        }

        fn model(&self) -> LightModel {
            let root = self.dir.path().to_path_buf();
            let prepare = move || {
                Ok(Launch {
                    program: Box::new(|| Ok("python3".into())),
                    args: vec![root.join("serve.py")],
                    dir: root.clone(),
                    env: vec![
                        ("STUB_LOG".into(), root.join("log")),
                        ("STUB_GATE".into(), root.join("gate")),
                    ],
                    version: "stub".into(),
                    models: models_in(&root.join("weights")),
                })
            };
            LightModel::new(
                Box::new(prepare),
                self.dir.path().join("luma.db"),
                self.dir.path().join("fixtures"),
                self.dir.path().join("light"),
            )
        }

        fn ask(&self, model: &LightModel, deck: u8, urgent: bool, song: &str) {
            self.ask_with(model, deck, urgent, song, None);
        }

        fn ask_judged(&self, model: &LightModel, deck: u8, song: &str) {
            let sender = self.sender.clone();
            let tag = song.to_string();
            model.make(
                deck,
                false,
                LightRequest {
                    judged: true,
                    ..request(song)
                },
                Box::new(move |event| {
                    let _ = sender.send((tag.clone(), event));
                }),
            );
        }

        fn ask_with(
            &self,
            model: &LightModel,
            deck: u8,
            urgent: bool,
            song: &str,
            checkpoint: Option<&str>,
        ) {
            let sender = self.sender.clone();
            let tag = song.to_string();
            model.make(
                deck,
                urgent,
                LightRequest {
                    model: checkpoint.map(str::to_string),
                    ..request(song)
                },
                Box::new(move |event| {
                    let _ = sender.send((tag.clone(), event));
                }),
            );
        }

        fn log(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.path().join("log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }

        async fn log_until(&self, ready: impl Fn(&[String]) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !ready(&self.log()) {
                assert!(
                    Instant::now() < deadline,
                    "never logged so: {:?}",
                    self.log()
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }

        fn open_gate(&self) {
            std::fs::write(self.dir.path().join("gate"), "").unwrap();
        }

        async fn next(&mut self) -> (String, LightEvent) {
            let next = tokio::time::timeout(Duration::from_secs(30), self.events.recv());
            next.await.expect("an event").unwrap()
        }

        async fn done(&mut self) -> (String, Result<Clips, String>) {
            loop {
                match self.next().await {
                    (song, LightEvent::Done(outcome)) => {
                        let made = self.heard.remove(&song).unwrap_or_default();
                        return (song, outcome.map(|()| made));
                    }
                    (song, LightEvent::Clips { clips, .. }) => {
                        self.heard.entry(song).or_default().extend(clips);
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
                downbeats: vec![0.5],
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
            judged: false,
        }
    }

    fn runs(log: &[String]) -> Vec<&str> {
        log.iter()
            .filter_map(|line| line.strip_prefix("run "))
            .collect()
    }

    #[tokio::test]
    async fn the_newest_request_of_each_deck_wins_and_a_playing_deck_goes_first() {
        let mut stub = Stub::new();
        let model = stub.model();
        stub.ask(&model, 1, false, "slow-a");
        stub.log_until(|log| runs(log) == ["slow-a"]).await;

        stub.ask(&model, 1, false, "b");
        stub.ask(&model, 2, false, "c");
        stub.ask(&model, 2, false, "d");
        stub.ask(&model, 3, false, "e");
        stub.ask(&model, 4, true, "f");
        stub.open_gate();

        let mut answered = Vec::new();
        for _ in 0..4 {
            let (song, outcome) = stub.done().await;
            assert_eq!(outcome.unwrap().len(), 2, "{song}");
            answered.push(song);
        }
        assert_eq!(answered, ["f", "b", "d", "e"]);
        assert_eq!(
            runs(&stub.log()),
            ["slow-a", "f", "b", "d", "e"],
            "slow-a ran to its end, and c never ran"
        );
        // Its first bar may have come while deck 1 still wanted it; nothing
        // after deck 1 moved on.
        assert!(stub.events.try_recv().is_err(), "slow-a was never done");
        let heard = stub.heard.remove("slow-a").unwrap_or_default();
        assert!(!heard.contains_key("bar1"), "slow-a's second bar was heard");
    }

    #[tokio::test]
    async fn a_dead_worker_starts_again_on_the_next_request() {
        let mut stub = Stub::new();
        let model = stub.model();
        stub.ask(&model, 1, false, "die");
        let (_, outcome) = stub.done().await;
        assert!(outcome.is_err(), "a worker that dies answers nothing");

        stub.ask(&model, 1, false, "song");
        let (song, outcome) = stub.done().await;
        assert_eq!(song, "song");
        assert!(outcome.is_ok());
        let starts = stub.log().iter().filter(|line| *line == "start").count();
        assert_eq!(starts, 2);
    }

    #[tokio::test]
    async fn light_made_once_is_read_from_disk_after() {
        let mut stub = Stub::new();
        let model = stub.model();
        stub.ask(&model, 1, false, "song");
        let made = stub.done().await.1.unwrap();

        stub.ask(&model, 2, false, "song");
        assert_eq!(stub.done().await.1.unwrap(), made);
        let later = stub.model();
        stub.ask(&later, 1, false, "song");
        assert_eq!(stub.done().await.1.unwrap(), made);
        assert_eq!(runs(&stub.log()), ["song"]);
        assert_eq!(stub.log().iter().filter(|line| *line == "start").count(), 1);

        let mut other = request("song");
        other.cells.pop();
        let sender = stub.sender.clone();
        later.make(
            1,
            false,
            other,
            Box::new(move |event| {
                let _ = sender.send(("other".into(), event));
            }),
        );
        assert_eq!(stub.done().await.1.unwrap().len(), 2);
        assert_eq!(runs(&stub.log()), ["song", "song"]);

        stub.ask_judged(&later, 1, "song");
        assert_eq!(stub.done().await.1.unwrap().len(), 2);
        assert_eq!(runs(&stub.log()), ["song", "song", "song"]);
    }

    #[tokio::test]
    async fn a_bars_clips_arrive_before_the_song_is_made() {
        let mut stub = Stub::new();
        let model = stub.model();
        stub.ask(&model, 1, false, "slow");
        let first = loop {
            match stub.next().await {
                (_, LightEvent::Clips { clips, through }) => break (clips, through),
                (_, LightEvent::Progress(_)) => {}
                (_, LightEvent::Done(outcome)) => panic!("done before any clip: {outcome:?}"),
            }
        };
        assert_eq!(first.0.keys().collect::<Vec<_>>(), ["bar0"]);
        assert_eq!(first.1, 4.0, "final through the first bar");
        stub.open_gate();
        let (_, rest) = stub.done().await;
        assert_eq!(rest.unwrap().keys().collect::<Vec<_>>(), ["bar1"]);
    }

    #[test]
    fn checkpoints_are_the_weights_in_training_order() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            models_in(&dir.path().join("weights")).is_empty(),
            "no folder"
        );
        let weights = dir.path().join("weights");
        std::fs::create_dir(&weights).unwrap();
        assert!(models_in(&weights).is_empty(), "an empty folder");
        for file in ["40000.pt", "9000.pt", "10000.pt", "best.pt", "notes.txt"] {
            std::fs::write(weights.join(file), "").unwrap();
        }
        assert_eq!(models_in(&weights), ["9000", "10000", "40000", "best"]);
    }

    #[tokio::test]
    async fn each_checkpoint_makes_and_keeps_light_of_its_own() {
        let mut stub = Stub::new();
        let weights = stub.dir.path().join("weights");
        std::fs::create_dir(&weights).unwrap();
        for file in ["40000.pt", "10000.pt"] {
            std::fs::write(weights.join(file), "").unwrap();
        }
        let model = stub.model();
        let deadline = Instant::now() + Duration::from_secs(30);
        while model.models().is_empty() {
            assert!(Instant::now() < deadline, "the models were never read");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(model.models(), ["10000", "40000"]);

        stub.ask_with(&model, 1, false, "song", Some("10000"));
        stub.done().await.1.unwrap();
        stub.ask_with(&model, 1, false, "song", Some("40000"));
        stub.done().await.1.unwrap();
        stub.ask_with(&model, 1, false, "song", Some("10000"));
        stub.done().await.1.unwrap();
        let log = stub.log();
        let asked: Vec<&str> = log
            .iter()
            .filter_map(|line| line.strip_prefix("model "))
            .collect();
        assert_eq!(asked, ["10000", "40000"], "the second 10000 was kept");
        let kept = std::fs::read_dir(stub.dir.path().join("light"))
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .count();
        assert_eq!(kept, 2);

        stub.ask(&model, 1, false, "other");
        stub.done().await.1.unwrap();
        assert_eq!(stub.log().last().map(String::as_str), Some("model default"));
    }
}
