//! What each frame of the window cost, from Rune's frame reports.
//!
//! It reports each frame: whether it drew, when, and
//! the milliseconds of its update (handlers, view, layout) and its encode.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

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

/// Collects the window's frames while recording is on. Fed on the UI thread.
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
}

struct Drawn {
    at: Instant,
    update_ms: Option<f64>,
    encode_ms: Option<f64>,
}

impl Recorder {
    pub fn encoded(&self, frame: &FrameEncoded) {
        if !self.shared.recording.load(Ordering::Relaxed) {
            return;
        }
        let mut state = self.state();
        match frame.outcome() {
            FrameOutcome::Drawn => state.drawn.push(Drawn {
                at: frame.at(),
                update_ms: frame.update_ms(),
                encode_ms: frame.encode_ms(),
            }),
            FrameOutcome::Unchanged => state.unchanged += 1,
            _ => state.skipped += 1,
        }
    }

    pub fn presented(&self, frame: &FramePresented) {
        if !self.shared.recording.load(Ordering::Relaxed) {
            return;
        }
        if let Some(at) = frame.presented_at() {
            self.state().presented.push(at);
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
}

fn intervals(at: impl Iterator<Item = Instant>) -> Vec<f32> {
    let at: Vec<Instant> = at.collect();
    at.windows(2)
        .map(|pair| (pair[1] - pair[0]).as_secs_f32() * 1000.0)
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
            (!samples.is_empty()).then(|| Stats::of(&samples))
        };
        let presented = intervals(state.presented.iter().copied());
        Self {
            seconds: state.started.map_or(0.0, |at| at.elapsed().as_secs_f64()),
            drawn: state.drawn.len(),
            unchanged: state.unchanged,
            skipped: state.skipped,
            interval: Stats::of(&intervals(state.drawn.iter().map(|frame| frame.at))),
            update: cut(|frame| frame.update_ms),
            encode: cut(|frame| frame.encode_ms),
            presented: (!presented.is_empty())
                .then(|| (state.presented.len(), Stats::of(&presented))),
        }
    }

    pub fn table(&self) -> String {
        let fps = |frames: usize| frames as f64 / self.seconds.max(f64::EPSILON);
        let mut out = format!(
            "{} frames drawn in {:.1} s: {:.1} fps  ({} unchanged, {} skipped)\n",
            self.drawn,
            self.seconds,
            fps(self.drawn),
            self.unchanged,
            self.skipped
        );
        out += &format!(
            "\n{:<58} {:>7} {:>7} {:>7} {:>7}\n",
            "UI thread  (ms per drawn frame)", "mean", "p50", "p95", "max"
        );
        let row = |name: &str, ms: Option<Stats>| {
            let text = ms.map_or("  (not reported)".to_owned(), |ms| {
                format!(
                    "{:>7.2} {:>7.2} {:>7.2} {:>7.2}",
                    ms.mean, ms.p50, ms.p95, ms.max
                )
            });
            format!("  {name:<56} {text}\n")
        };
        out += &row("drawn to drawn", Some(self.interval));
        out += &row("  update: handlers, view, layout", self.update);
        out += &row("  encode", self.encode);
        match self.presented {
            Some((frames, ms)) => {
                out += &format!("  presented {frames} ({:.1} fps)\n", fps(frames));
                out += &row("present to present", Some(ms));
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
            "presented": self.presented.map(|(frames, ms)| json!({ "frames": frames, "interval": ms.json() })),
        })
    }
}
