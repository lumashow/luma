//! What the GPU spent on the stage's frames, from the renderer's timestamps.
//!
//! The renderer times one stage frame in sixteen. `LUMA_PROFILE_DETAIL=1`
//! has it bracket every pass of those frames as well; the brackets overlap
//! and wait on one another, so they rank passes and do not add up.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use luma_render::FrameTimings;
use serde_json::{Value, json};

use crate::frames::Stats;

/// Collects the timed stage frames while recording is on.
pub struct Watch {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    recording: AtomicBool,
    frames: Mutex<Vec<FrameTimings>>,
}

impl Watch {
    /// Listen for timed frames. Once per process.
    pub fn install() -> Self {
        let shared = Arc::new(Shared::default());
        let sink = Arc::clone(&shared);
        luma_render::watch_timings(move |timings| {
            if sink.recording.load(Ordering::Relaxed) {
                sink.frames
                    .lock()
                    .expect("gpu watch poisoned")
                    .push(timings.clone());
            }
        });
        Self { shared }
    }

    pub fn start(&self) {
        self.shared
            .frames
            .lock()
            .expect("gpu watch poisoned")
            .clear();
        self.shared.recording.store(true, Ordering::Relaxed);
    }

    /// Stop, and account for every frame timed since [`Self::start`].
    pub fn stop(&self) -> Report {
        self.shared.recording.store(false, Ordering::Relaxed);
        let frames = std::mem::take(&mut *self.shared.frames.lock().expect("gpu watch poisoned"));
        Report::new(&frames)
    }
}

pub struct Report {
    /// Stage frames timed.
    pub frames: usize,
    /// The renderer's cuts of a frame, then its passes, largest first:
    /// milliseconds per timed frame.
    pub rows: Vec<(String, Stats)>,
}

impl Report {
    fn new(frames: &[FrameTimings]) -> Self {
        let cut = |name: &str, of: fn(&FrameTimings) -> f64| {
            let samples: Vec<f32> = frames.iter().map(|frame| of(frame) as f32).collect();
            (name.to_owned(), Stats::of(&samples))
        };
        let mut rows = vec![
            cut("whole frame", |frame| frame.gpu_total_ms),
            cut("  shadows, depth and scene", |frame| frame.gpu_scene_ms),
            cut("  haze after the scene", |frame| frame.gpu_volumetric_ms),
            cut("  composite and post", |frame| frame.gpu_composite_ms),
        ];
        // A pass that runs several times a frame is one row: their sum.
        let mut passes: BTreeMap<&str, Vec<f32>> = BTreeMap::new();
        for (index, frame) in frames.iter().enumerate() {
            for pass in &frame.passes {
                let samples = passes
                    .entry(pass.name)
                    .or_insert_with(|| vec![0.0; frames.len()]);
                samples[index] += (pass.end_ms - pass.start_ms) as f32;
            }
        }
        let mut passes: Vec<_> = passes
            .into_iter()
            .map(|(name, samples)| (format!("pass {name}"), Stats::of(&samples)))
            .collect();
        passes.sort_by(|a, b| b.1.mean.total_cmp(&a.1.mean));
        rows.extend(passes);
        Self {
            frames: frames.len(),
            rows,
        }
    }

    pub fn table(&self) -> String {
        let mut out = format!(
            "\n{:<58} {:>7} {:>7} {:>7} {:>7}\n",
            format!("GPU  (ms per stage frame, {} timed)", self.frames),
            "mean",
            "p50",
            "p95",
            "max"
        );
        for (name, ms) in &self.rows {
            out += &format!(
                "  {name:<56} {:>7.2} {:>7.2} {:>7.2} {:>7.2}\n",
                ms.mean, ms.p50, ms.p95, ms.max
            );
        }
        out
    }

    pub fn json(&self) -> Value {
        json!({
            "frames": self.frames,
            "rows": self.rows.iter().map(|(name, ms)| json!({
                "name": name.trim(),
                "ms": ms.json(),
            })).collect::<Vec<_>>(),
        })
    }
}
