//! `luma-perf`: play a real score in the real window and say where each frame
//! went.
//!
//! ```sh
//! LUMA_CONFIG_DIR=/path/to/a/library/copy \
//!     luma-perf --venue mainstage --track Nexum --from 60 --seconds 20
//! ```
//!
//! It opens the window `Luma` opens, walks to the venue and the track's
//! newest score by pressing what a person presses, moves the playhead to
//! `--from`, plays, and records every frame for `--seconds`. The report is
//! the stage's frame rate, shown and drawn, the rate the window redrew at,
//! what the UI thread spent on each of its frames, and what the GPU spent on
//! the stage.
//!
//! `--attach 'perf record -g -p {pid} -o perf.data'` runs a profiler over
//! exactly the recorded seconds: the command starts when recording does, with
//! `{pid}` replaced by this process's id, and is interrupted when it stops.
//!
//! `LUMA_CONFIG_DIR` must be a copy of a library (`scripts/perf/copy_library.py`):
//! opening one runs migrations and stores session state. It never syncs.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::drive::{Driver, Node, center, find, read_nodes};
use crate::{frames, gpu};
use serde_json::json;

struct Args {
    venue: String,
    track: String,
    /// Track seconds at which recording starts.
    from: f32,
    /// Seconds recorded.
    seconds: f32,
    /// Where the JSON report goes. Not `--out`: Rune reads this process's
    /// arguments too, and its `--out` dumps every frame at a fixed rate.
    report: Option<PathBuf>,
    /// A command to run while recording: see the module docs.
    attach: Option<String>,
    /// Whether presents wait for the display. Off, the frame rate is what the
    /// frames cost rather than the display's refresh.
    vsync: bool,
    /// Controls pressed, in order, once the score is open: `(role, label)`.
    presses: Vec<(String, String)>,
    /// Where a PNG of the paused window at `--from` goes, before playing.
    /// Not `--snap`, which Rune reads for itself.
    still: Option<PathBuf>,
}

impl Args {
    fn parse() -> Result<Self, String> {
        let mut args = Self {
            venue: String::new(),
            track: String::new(),
            from: 0.0,
            seconds: 20.0,
            report: None,
            attach: None,
            vsync: true,
            presses: Vec::new(),
            still: None,
        };
        let mut words = std::env::args().skip(1);
        while let Some(flag) = words.next() {
            let value = words.next().ok_or(format!("{flag} needs a value"))?;
            let number = || {
                value
                    .parse::<f32>()
                    .map_err(|_| format!("{flag} takes seconds, not {value:?}"))
            };
            match flag.as_str() {
                "--venue" => args.venue = value,
                "--track" => args.track = value,
                "--from" => args.from = number()?,
                "--seconds" => args.seconds = number()?,
                "--report" => args.report = Some(PathBuf::from(value)),
                "--still" => args.still = Some(PathBuf::from(value)),
                "--attach" => args.attach = Some(value),
                "--vsync" => {
                    args.vsync = match value.as_str() {
                        "on" => true,
                        "off" => false,
                        _ => return Err(format!("--vsync takes on or off, not {value:?}")),
                    }
                }
                "--press" => {
                    let (role, label) = value
                        .split_once(':')
                        .ok_or(format!("--press takes ROLE:LABEL, not {value:?}"))?;
                    args.presses.push((role.to_owned(), label.to_owned()));
                }
                _ => return Err(format!("unknown flag {flag}")),
            }
        }
        if args.venue.is_empty() || args.track.is_empty() {
            return Err("--venue and --track are required".into());
        }
        Ok(args)
    }
}

pub fn main() {
    let args = Args::parse().unwrap_or_else(|error| {
        eprintln!(
            "luma-perf: {error}\n\
             usage: luma-perf --venue NAME --track NAME [--from S] [--seconds S] [--report FILE] \
             [--attach COMMAND] [--vsync on|off] [--press ROLE:LABEL]... [--still FILE]"
        );
        std::process::exit(2);
    });
    let Some(library) = std::env::var_os("LUMA_CONFIG_DIR").map(PathBuf::from) else {
        eprintln!("luma-perf: set LUMA_CONFIG_DIR to a copy of a library; it is written to");
        std::process::exit(2);
    };
    env_logger::Builder::new()
        .parse_filters(&std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".to_owned()))
        .format_timestamp_millis()
        .init();
    // A copy must not sync: it would answer for the library it was copied from.
    luma_core::runtime::Runtime {
        config_dir: Some(library),
        cloud: false,
        ..Default::default()
    }
    .install();
    let library = luma_core::Library::open_desktop().unwrap_or_else(|error| {
        eprintln!("luma-perf: could not open the library: {error}");
        std::process::exit(1);
    });

    let frames = frames::Recorder::default();
    frames.watch_stage();
    let gpu = gpu::Watch::install();
    let nodes = Arc::new(Mutex::new(Vec::new()));
    let socket = std::env::temp_dir().join(format!("luma-perf-{}.sock", std::process::id()));
    let app = luma_app::app(library)
        .vsync(args.vsync)
        .args(["--inspect-socket".to_owned(), socket.display().to_string()])
        .on_frame_drawn({
            let nodes = Arc::clone(&nodes);
            let frames = frames.clone();
            // Reading every element took a tenth of the UI thread's frame,
            // and nothing reads them while recording.
            move |rt| {
                if !frames.recording() {
                    *nodes.lock().unwrap_or_else(|e| e.into_inner()) = read_nodes(rt);
                }
            }
        })
        .on_frame_encoded({
            let frames = frames.clone();
            move |frame| frames.encoded(frame)
        })
        .on_frame_presented({
            let frames = frames.clone();
            move |frame| frames.presented(frame)
        });
    let handle = app.handle();
    std::thread::spawn(move || {
        let outcome = Driver::connect(nodes, &socket, handle)
            .and_then(|driver| run(&driver, &args, &frames, &gpu).map(|()| driver));
        std::fs::remove_file(&socket).ok();
        match outcome {
            // The report is out; the app's own quit is not what is measured.
            Ok(_) => leave(0),
            Err(error) => {
                eprintln!("luma-perf: {error}");
                leave(1);
            }
        }
    });
    app.run();
    leave(0);
}

/// End the process without libc's exit handlers, which tear the GPU driver
/// down under threads still using it (a segfault after the report, measured).
fn leave(code: i32) -> ! {
    use std::io::Write as _;
    std::io::stdout().flush().ok();
    std::io::stderr().flush().ok();
    // SAFETY: `_exit` takes any status and does not return.
    unsafe { libc::_exit(code) }
}

fn run(
    driver: &Driver,
    args: &Args,
    frames: &frames::Recorder,
    gpu: &gpu::Watch,
) -> Result<(), String> {
    open_score(driver, &args.venue, &args.track)?;
    // The clip previews and the waveform load after the timeline shows.
    driver.wait(Duration::from_secs(3));
    // The first run of a build compiles them, and draws no stage until then.
    driver.until("the shaders to compile", |nodes| {
        (!nodes.iter().any(|node| node.label == "Compiling shaders…")).then_some(())
    })?;
    for (role, label) in &args.presses {
        driver.press(role, label)?;
        driver.wait(Duration::from_millis(300));
    }
    seek(driver, args.from)?;
    if let Some(still) = &args.still {
        // A seek seeds the haze and runs a second of air over it; the bounce
        // takes a few frames to settle.
        driver.wait(Duration::from_secs(3));
        driver.snap(still)?;
    }
    driver.action("luma::PlayPause")?;
    driver.until(
        &format!("the transport to reach {} s", args.from),
        |nodes| clock(nodes).filter(|(at, _)| *at >= args.from).map(|_| ()),
    )?;

    let nodes = driver.nodes();
    let size = |label: &str| {
        find(&nodes, "card", label).map(|node| format!("{}x{}", node.bounds[2], node.bounds[3]))
    };
    let attached = args.attach.as_deref().map(attach).transpose()?;
    frames.start();
    gpu.start();
    driver.wait(Duration::from_secs_f32(args.seconds));
    let report = frames.stop();
    let gpu = gpu.stop();
    if let Some(mut attached) = attached {
        // What Ctrl-C would send: a profiler writes its file on it.
        // SAFETY: the id is this process's own child, still unreaped.
        unsafe { libc::kill(attached.id() as libc::pid_t, libc::SIGINT) };
        let _ = attached.wait();
    }
    // Proof the transport ran: a paused show redraws nothing. The nodes
    // read before recording are stale until the next frame draws.
    let past = args.from + args.seconds * 0.5;
    let ended = driver.until(&format!("the transport to pass {past} s"), |nodes| {
        clock(nodes).map(|(at, _)| at).filter(|at| *at >= past)
    });
    driver.action("luma::PlayPause")?;

    // Other work on the machine shows in every number below.
    let load = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|text| text.split_whitespace().next().map(str::to_owned))
        .map_or(String::new(), |load| format!("  load {load}"));
    let profile = if cfg!(debug_assertions) {
        "dev"
    } else {
        "release"
    };
    println!(
        "{} / {}  from {} s for {} s  ({profile} build)  stage {}  timeline {}{load}",
        args.venue,
        args.track,
        args.from,
        args.seconds,
        size("Stage").unwrap_or_else(|| "hidden".into()),
        size("Waveform").unwrap_or_else(|| "hidden".into()),
    );
    println!("{}{}", report.table(), gpu.table());
    ended?;
    if let Some(out) = &args.report {
        let body = json!({
            "frames": report.json(),
            "gpu": gpu.json(),
            "run": {
                "venue": args.venue,
                "track": args.track,
                "from": args.from,
                "seconds": args.seconds,
                "profile": profile,
            },
        });
        std::fs::write(out, format!("{body:#}\n"))
            .map_err(|error| format!("could not write {}: {error}", out.display()))?;
    }
    Ok(())
}

/// Start the `--attach` command.
fn attach(command: &str) -> Result<std::process::Child, String> {
    let command = command.replace("{pid}", &std::process::id().to_string());
    let mut words = command.split_whitespace();
    let program = words.next().ok_or("--attach needs a command")?;
    std::process::Command::new(program)
        .args(words)
        .spawn()
        .map_err(|error| format!("could not run {program}: {error}"))
}

/// Open `venue`: from the venue picker when the app opens on it, else from
/// the title bar's venue menu, since the app reopens the last venue it showed.
fn open_venue(driver: &Driver, venue: &str) -> Result<(), String> {
    let trigger = |nodes: &[Node]| {
        let within = |[x, y, ..]: [f32; 4], [bx, by, bw, bh]: [f32; 4]| {
            x >= bx && x < bx + bw && y >= by && y < by + bh
        };
        let bar = find(nodes, "card", "Title bar")?.bounds;
        let lights = find(nodes, "card", "Window controls").map(|node| node.bounds);
        // The bar's last button of its own, after the track tabs: not a
        // window light, not the agent toggle.
        nodes
            .iter()
            .filter(|node| {
                node.role == "button"
                    && node.bounds[2] > 0.0
                    && within(node.bounds, bar)
                    && !lights.is_some_and(|lights| within(node.bounds, lights))
                    && !node.label.ends_with(" agent")
            })
            .max_by(|a, b| a.bounds[0].total_cmp(&b.bounds[0]))
            .cloned()
    };
    let shown = driver.until("the venue picker or a venue", |nodes| {
        if find(nodes, "card", "Venue dialog").is_some() {
            return Some(None);
        }
        trigger(nodes).map(Some)
    })?;
    match shown {
        None => {
            driver.press("card", venue)?;
            driver.until("the venue picker to leave", |nodes| {
                find(nodes, "card", "Venue dialog").is_none().then_some(())
            })
        }
        Some(open) if open.label == venue => Ok(()),
        Some(other) => {
            driver.click(center(other.bounds))?;
            driver.until("the venue menu", |nodes| {
                find(nodes, "row", "Switch venue…").map(|_| ())
            })?;
            driver.press("row", "Switch venue…")?;
            driver.until("the venue picker", |nodes| {
                find(nodes, "card", "Venue dialog").map(|_| ())
            })?;
            driver.press("card", venue)?;
            driver.until(&format!("{venue} to open"), |nodes| {
                trigger(nodes)
                    .filter(|open| open.label == venue)
                    .map(|_| ())
            })
        }
    }
}

/// Open `venue`, then the newest score of `track`, and wait for its timeline.
fn open_score(driver: &Driver, venue: &str, track: &str) -> Result<(), String> {
    open_venue(driver, venue)?;
    let open = |nodes: &[Node]| {
        let title = format!("{track} · #");
        nodes
            .iter()
            .any(|node| node.role == "button" && node.label.starts_with(&title))
            && find(nodes, "card", "Track list").is_none()
    };
    // A venue comes back in the mode and on the score it was left in.
    driver.wait(Duration::from_secs(1));
    if !open(&driver.nodes()) {
        if find(&driver.nodes(), "card", "Track list").is_none() {
            driver.action("luma::ShowTrackList")?;
        }
        driver.until("the track list", |nodes| {
            find(nodes, "card", "Track list").map(|_| ())
        })?;
        driver.until("the tracks to load", |nodes| {
            (!nodes.iter().any(|node| node.label == "Loading tracks…")).then_some(())
        })?;
        let scores = format!("Scores of {track}");
        if find(&driver.nodes(), "card", &scores).is_none() {
            if !search_track(driver, track, open)? {
                return driver.until("the timeline", |nodes| {
                    find(nodes, "card", "Waveform").map(|_| ())
                });
            }
            driver.press("row", track)?;
        }
        // The scores column lists the newest score first.
        let row = driver.until(&format!("a score of {track}"), |nodes| {
            let [_, top, _, height] = find(nodes, "card", &scores)?.bounds;
            nodes
                .iter()
                .filter(|node| node.role == "row" && node.label.starts_with('#'))
                .filter(|node| {
                    node.bounds[1] >= top && node.bounds[1] + node.bounds[3] <= top + height
                })
                .min_by(|a, b| a.bounds[1].total_cmp(&b.bounds[1]))
                .cloned()
        })?;
        driver.click(center(row.bounds))?;
        driver.until("the score to open", |nodes| open(nodes).then_some(()))?;
    }
    driver.until("the timeline", |nodes| {
        find(nodes, "card", "Waveform").map(|_| ())
    })
}

/// Bring `track`'s row into the list, which mounts only the rows in view, by
/// searching for it. A search typed before the field took focus is lost, so
/// it is cleared and typed again until the row shows. The field is labelled
/// with its text once it has some, so it is found once, while empty.
///
/// The venue may still bring back the score it was left on, which closes
/// the list: false when that score is `open` instead.
fn search_track(
    driver: &Driver,
    track: &str,
    open: impl Fn(&[Node]) -> bool,
) -> Result<bool, String> {
    if find(&driver.nodes(), "row", track).is_some() {
        return Ok(true);
    }
    let mut asked = Instant::now();
    let field = driver.until("the input \"Search tracks\" or the score", |nodes| {
        if open(nodes) {
            return Some(None);
        }
        if let Some(node) = find(nodes, "input", "Search tracks") {
            return Some(Some(center(node.bounds)));
        }
        // Something closed the list before it took the search: open it again.
        let closed = find(nodes, "card", "Track list").is_none();
        if closed && asked.elapsed() > Duration::from_secs(2) {
            asked = Instant::now();
            let _ = driver.action("luma::ShowTrackList");
        }
        None
    })?;
    let Some(field) = field else {
        return Ok(false);
    };
    for _ in 0..3 {
        driver.click(field)?;
        driver.wait(Duration::from_millis(300));
        for _ in 0..40 {
            driver.key("Backspace")?;
        }
        driver.type_text(track)?;
        for _ in 0..50 {
            if find(&driver.nodes(), "row", track).is_some() {
                return Ok(true);
            }
            driver.wait(Duration::from_millis(200));
        }
    }
    let nodes = driver.nodes();
    let said: Vec<&str> = nodes
        .iter()
        .filter(|node| matches!(node.role.as_str(), "input" | "row"))
        .map(|node| node.label.as_str())
        .collect();
    Err(format!(
        "searching for {track:?} never showed its row; inputs and rows: {}",
        said.join(", ")
    ))
}

/// The transport's readout, `M:SS / M:SS`: where it is, and the track's length.
fn clock(nodes: &[Node]) -> Option<(f32, f32)> {
    let seconds = |text: &str| {
        let (minutes, seconds) = text.split_once(':')?;
        (seconds.len() == 2).then_some(())?;
        Some(minutes.parse::<f32>().ok()? * 60.0 + seconds.parse::<f32>().ok()?)
    };
    nodes
        .iter()
        .filter(|node| node.role == "text")
        .find_map(|node| {
            let (at, length) = node.label.split_once(" / ")?;
            Some((seconds(at)?, seconds(length)?))
        })
}

/// Put the playhead a few seconds before `target`, by pressing the ruler.
///
/// The ruler seeks to the time under the pointer, and which time that is
/// depends on the zoom and the scroll, so this bisects the ruler's width by
/// the transport's readout. The minimap first brings `target` into view.
fn seek(driver: &Driver, target: f32) -> Result<(), String> {
    let settle = Duration::from_millis(400);
    let (_, length) = driver.until("the transport", clock)?;
    if target <= 0.0 {
        return Ok(());
    }
    if let Some(minimap) = find(&driver.nodes(), "slider", "Timeline minimap") {
        let [x, _, width, _] = minimap.bounds;
        let (_, y) = center(minimap.bounds);
        driver.click((x + width * (target / length.max(1.0)).clamp(0.0, 1.0), y))?;
        driver.wait(settle);
    }
    let ruler = driver.until("the ruler", |nodes| {
        find(nodes, "card", "Ruler").map(|node| node.bounds)
    })?;
    let (_, y) = center(ruler);
    let (mut low, mut high) = (0.0_f32, 1.0_f32);
    let mut at = 0.0;
    for _ in 0..12 {
        let mid = (low + high) / 2.0;
        driver.click((ruler[0] + ruler[2] * mid, y))?;
        driver.wait(settle);
        (at, _) = clock(&driver.nodes()).ok_or("the transport's readout went away")?;
        if at < target - 4.0 {
            low = mid;
        } else if at > target - 1.0 {
            high = mid;
        } else {
            return Ok(());
        }
    }
    // The ruler does not reach that far back: playing gets there.
    if at < target {
        return Ok(());
    }
    Err(format!(
        "could not put the playhead before {target} s; the ruler reaches back to {at} s"
    ))
}
