//! What each frame of the window cost, from Rune's frame reports, and which
//! frames of the stage it showed.
//!
//! The window and the stage draw at rates of their own. The window's frame is
//! a redraw of the app: whether it drew, when, and the milliseconds of its
//! update (handlers, view, layout) and its encode. The stage's frame is one
//! picture of the show, which the window shows for one or more of its own
//! frames; the renderer may also draw one the window never shows.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use luma_render::StageMoment;
use rune::{FrameEncoded, FrameOutcome, FramePresented};
use serde_json::{Value, json};

/// Milliseconds per frame, over the frames of a run.
#[derive(Clone, Copy)]
pub struct Stats {
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

impl Stats {
    pub fn of(samples: &[f32]) -> Self {
        let mut sorted: Vec<f32> = samples.to_vec();
        sorted.sort_by(f32::total_cmp);
        // Nearest rank: a real frame, not a value between two.
        let rank = |q: f64| {
            let at = (q * sorted.len() as f64).ceil() as usize;
            f64::from(
                sorted
                    .get(at.clamp(1, sorted.len().max(1)) - 1)
                    .copied()
                    .unwrap_or(0.0),
            )
        };
        Self {
            mean: sorted.iter().map(|ms| f64::from(*ms)).sum::<f64>() / sorted.len().max(1) as f64,
            p50: rank(0.5),
            p95: rank(0.95),
            p99: rank(0.99),
            max: rank(1.0),
        }
    }

    pub fn json(self) -> Value {
        json!({
            "mean": self.mean, "p50": self.p50, "p95": self.p95, "p99": self.p99, "max": self.max,
        })
    }
}

/// Collects the window's and the stage's frames while recording is on.
#[derive(Clone, Default)]
pub struct Recorder {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    recording: AtomicBool,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    started: Option<Instant>,
    drawn: Vec<Drawn>,
    unchanged: usize,
    skipped: usize,
    presented: Vec<Instant>,
    /// Window frames submitted and not yet known to be on the display.
    waiting: VecDeque<Waiting>,
    /// Window frame started to window frame on the display, milliseconds.
    window_age: Vec<f32>,
    /// The stage frame the window shows now.
    stage: Option<StageFrame>,
    stage_drawn: usize,
    /// Every stage frame that reached the display: when, and which.
    stage_shown: Vec<(Instant, StageFrame)>,
}

struct Drawn {
    at: Instant,
    update_ms: Option<f64>,
    encode_ms: Option<f64>,
}

struct Waiting {
    seq: u64,
    started: Option<Instant>,
    stage: Option<StageFrame>,
}

#[derive(Clone, Copy)]
struct StageFrame {
    serial: u64,
    asked: Instant,
}

impl Recorder {
    /// Listen for the stage's frames. Once per process.
    pub fn watch_stage(&self) {
        let recorder = self.clone();
        luma_render::watch_frames(move |moment| {
            if !recorder.recording() {
                return;
            }
            let mut state = recorder.state();
            match moment {
                StageMoment::Drawn => state.stage_drawn += 1,
                StageMoment::Taken { serial, asked } => {
                    state.stage = Some(StageFrame { serial, asked });
                }
            }
        });
    }

    pub fn encoded(&self, frame: &FrameEncoded) {
        if !self.shared.recording.load(Ordering::Relaxed) {
            return;
        }
        let mut state = self.state();
        match frame.outcome() {
            FrameOutcome::Drawn => {
                state.drawn.push(Drawn {
                    at: frame.at(),
                    update_ms: frame.update_ms(),
                    encode_ms: frame.encode_ms(),
                });
                let stage = state.stage;
                state.waiting.push_back(Waiting {
                    seq: frame.seq(),
                    started: frame.started(),
                    stage,
                });
            }
            FrameOutcome::Unchanged => state.unchanged += 1,
            _ => state.skipped += 1,
        }
    }

    pub fn presented(&self, frame: &FramePresented) {
        if !self.shared.recording.load(Ordering::Relaxed) {
            return;
        }
        let mut state = self.state();
        // Frames are reported in order, so one before this never will be.
        while state.waiting.front().is_some_and(|w| w.seq < frame.seq()) {
            state.waiting.pop_front();
        }
        let waiting = state
            .waiting
            .pop_front_if(|waiting| waiting.seq == frame.seq());
        let Some(at) = frame.presented_at() else {
            return;
        };
        state.presented.push(at);
        let Some(waiting) = waiting else { return };
        if let Some(started) = waiting.started {
            state.window_age.push(ms_between(started, at));
        }
        if let Some(stage) = waiting.stage
            && state
                .stage_shown
                .last()
                .is_none_or(|(_, last)| last.serial != stage.serial)
        {
            state.stage_shown.push((at, stage));
        }
    }

    pub fn recording(&self) -> bool {
        self.shared.recording.load(Ordering::Relaxed)
    }

    pub fn start(&self) {
        *self.state() = State {
            started: Some(Instant::now()),
            ..State::default()
        };
        self.shared.recording.store(true, Ordering::Relaxed);
    }

    pub fn stop(&self) -> Report {
        self.shared.recording.store(false, Ordering::Relaxed);
        let state = std::mem::take(&mut *self.state());
        Report::new(&state)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Report {
    seconds: f64,
    drawn: usize,
    unchanged: usize,
    skipped: usize,
    /// Drawn to drawn.
    interval: Stats,
    update: Option<Stats>,
    encode: Option<Stats>,
    /// Present to present, when the platform says when a frame reached the
    /// display (X11 does not).
    presented: Option<(usize, Stats)>,
    /// Window frame started to the same frame on the display: how old what a
    /// person typed or scrolled is when they see it.
    window_age: Option<Stats>,
    /// Stage frames the renderer finished drawing.
    stage_drawn: usize,
    /// Stage frames that reached the display.
    stage_shown: usize,
    /// Stage frames asked for between two that were shown, and not shown.
    stage_dropped: usize,
    /// One stage frame on the display to the next.
    stage_interval: Option<Stats>,
    /// A stage frame's inputs read to the frame on the display.
    stage_age: Option<Stats>,
    /// Stage frames shown in each whole second of the recording.
    stage_seconds: Vec<usize>,
}

fn ms_between(from: Instant, to: Instant) -> f32 {
    to.saturating_duration_since(from).as_secs_f32() * 1000.0
}

fn some(samples: &[f32]) -> Option<Stats> {
    (!samples.is_empty()).then(|| Stats::of(samples))
}

fn intervals(at: impl Iterator<Item = Instant>) -> Vec<f32> {
    let at: Vec<Instant> = at.collect();
    at.windows(2)
        .map(|pair| ms_between(pair[0], pair[1]))
        .collect()
}

impl Report {
    fn new(state: &State) -> Self {
        let cut = |of: fn(&Drawn) -> Option<f64>| {
            let samples: Vec<f32> = state
                .drawn
                .iter()
                .filter_map(of)
                .map(|ms| ms as f32)
                .collect();
            some(&samples)
        };
        let shown = &state.stage_shown;
        let stage_age: Vec<f32> = shown
            .iter()
            .map(|(at, frame)| ms_between(frame.asked, *at))
            .collect();
        let presented = intervals(state.presented.iter().copied());
        let seconds = state.started.map_or(0.0, |at| at.elapsed().as_secs_f64());
        let mut stage_seconds = vec![0; seconds as usize];
        for (at, _) in shown {
            let second = state.started.map_or(0, |from| (*at - from).as_secs());
            if let Some(frames) = stage_seconds.get_mut(second as usize) {
                *frames += 1;
            }
        }
        Self {
            seconds,
            drawn: state.drawn.len(),
            unchanged: state.unchanged,
            skipped: state.skipped,
            interval: Stats::of(&intervals(state.drawn.iter().map(|frame| frame.at))),
            update: cut(|frame| frame.update_ms),
            encode: cut(|frame| frame.encode_ms),
            presented: (!presented.is_empty())
                .then(|| (state.presented.len(), Stats::of(&presented))),
            window_age: some(&state.window_age),
            stage_drawn: state.stage_drawn,
            stage_shown: shown.len(),
            stage_dropped: shown
                .windows(2)
                .map(|pair| (pair[1].1.serial - pair[0].1.serial) as usize - 1)
                .sum(),
            stage_interval: some(&intervals(shown.iter().map(|(at, _)| *at))),
            stage_age: some(&stage_age),
            stage_seconds,
        }
    }

    pub fn table(&self) -> String {
        let fps = |frames: usize| frames as f64 / self.seconds.max(f64::EPSILON);
        let mut out = format!(
            "stage: {:.1} fps shown, {:.1} fps drawn  ({} never shown)\n\
             window: {:.1} fps redrawn, whether or not the stage had a new frame  \
             ({} frames in {:.1} s, {} unchanged, {} skipped)\n",
            fps(self.stage_shown),
            fps(self.stage_drawn),
            self.stage_dropped,
            fps(self.drawn),
            self.drawn,
            self.seconds,
            self.unchanged,
            self.skipped
        );
        // A song's mean hides the look that halves its rate.
        if let Some((second, frames)) = self
            .stage_seconds
            .iter()
            .enumerate()
            .min_by_key(|(_, frames)| **frames)
        {
            out += &format!("slowest second: {frames} stage frames shown, {second} s in\n");
        }
        out += &format!(
            "\n{:<58} {:>7} {:>7} {:>7} {:>7} {:>7}\n",
            "Stage frames on the display  (ms)", "mean", "p50", "p95", "p99", "max"
        );
        let row = |name: &str, ms: Option<Stats>| {
            let text = ms.map_or("  (not reported)".to_owned(), |ms| {
                format!(
                    "{:>7.2} {:>7.2} {:>7.2} {:>7.2} {:>7.2}",
                    ms.mean, ms.p50, ms.p95, ms.p99, ms.max
                )
            });
            format!("  {name:<56} {text}\n")
        };
        out += &row("shown to shown", self.stage_interval);
        out += &row("inputs read to shown", self.stage_age);
        out += "\nWindow frames  (ms per frame the UI thread drew)\n";
        out += &row("drawn to drawn", Some(self.interval));
        out += &row("  update: handlers, view, layout", self.update);
        out += &row("  encode", self.encode);
        match self.presented {
            Some((frames, ms)) => {
                out += &format!("  presented {frames} ({:.1} fps)\n", fps(frames));
                out += &row("present to present", Some(ms));
                out += &row("started to on the display", self.window_age);
            }
            None => out += "  the platform reported no present times\n",
        }
        out
    }

    pub fn json(&self) -> Value {
        json!({
            "seconds": self.seconds,
            "drawn": self.drawn,
            "unchanged": self.unchanged,
            "skipped": self.skipped,
            "interval": self.interval.json(),
            "update": self.update.map(Stats::json),
            "encode": self.encode.map(Stats::json),
            "started_to_display": self.window_age.map(Stats::json),
            "stage": {
                "shown": self.stage_shown,
                "drawn": self.stage_drawn,
                "never_shown": self.stage_dropped,
                "interval": self.stage_interval.map(Stats::json),
                "age": self.stage_age.map(Stats::json),
                "each_second": self.stage_seconds,
            },
            "presented": self.presented.map(|(frames, ms)| json!({ "frames": frames, "interval": ms.json() })),
        })
    }
}
