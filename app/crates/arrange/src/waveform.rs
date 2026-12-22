//! The track's waveform. The stage's compositor draws it on the GPU from the
//! whole signal (`luma_render::waveform`), smooth and as detailed as the zoom
//! allows; until that is built, or with no stage, [`Peaks`] draws the stored
//! band envelopes on the CPU, the bands laid low, then mid, then high, as the
//! shader blends them.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use luma_core::Luma;
use luma_core::stage_links::{GpuWaveform, WaveformLayout, WaveformView};
use luma_core::workspace::Target;
use luma_lib::models::waveforms::TrackWaveform;
use luma_ui::ladder;
use rune::{Color, El};

use crate::layout::View;
use crate::paint::{Pen, Scene};

/// Top and bottom together, in points.
const PADDING: f32 = 8.;
/// How far the GPU strips soften the shape along time, in points.
const SMOOTHING: f32 = 1.;
/// A waveform built before the stage adopts the window's device would sit on
/// a device the window cannot sample, so the build waits for it.
const READY_WAIT: Duration = Duration::from_millis(250);
const READY_TRIES: u32 = 40;

type StripFn = Rc<dyn Fn(GpuWaveform, WaveformLayout) -> El>;

/// The track on the GPU, and the timeline's and the minimap's strips of it,
/// each kept across frames so a scroll redraws only what it shows.
pub(crate) struct Gpu {
    waveform: GpuWaveform,
    timeline: StripFn,
    minimap: StripFn,
}

impl Gpu {
    /// The view is read as the strip paints, so a scroll or a zoom moves it
    /// without a build.
    pub(crate) fn timeline(&self, scene: Rc<RefCell<Scene>>) -> El {
        let layout: WaveformLayout = Rc::new(move |_| {
            let view = scene.borrow().view;
            Some((
                WaveformView {
                    start: view.time_at(0.),
                    seconds_per_point: 1. / f64::from(view.zoom),
                    padding: PADDING,
                    smoothing: SMOOTHING,
                    colors: [
                        ladder::background(),
                        ladder::waveform_low(),
                        ladder::waveform_mid(),
                        ladder::waveform_high(),
                    ],
                },
                0.,
            ))
        });
        (self.timeline)(self.waveform.clone(), layout)
    }

    /// The whole track across the strip.
    pub(crate) fn minimap(&self, scene: Rc<RefCell<Scene>>) -> El {
        let layout: WaveformLayout = Rc::new(move |[width, _]| {
            let duration = scene.borrow().duration;
            (duration > 0. && width > 0.).then(|| {
                (
                    WaveformView {
                        start: 0.,
                        seconds_per_point: duration / f64::from(width),
                        padding: PADDING,
                        smoothing: SMOOTHING,
                        colors: [
                            ladder::background(),
                            ladder::waveform_overview(),
                            ladder::waveform_overview(),
                            ladder::waveform_overview(),
                        ],
                    },
                    0.,
                )
            })
        });
        (self.minimap)(self.waveform.clone(), layout)
    }
}

/// Builds the track's GPU waveform for the editor at `target`, once the stage
/// can take it. With no stage, or if it cannot be built, the CPU draws.
pub(crate) fn load_gpu(s: &Luma, target: &Target, track: String, tries: u32) {
    let Some(link) = s.stage.waveform.as_ref() else {
        return;
    };
    if !(link.ready)() {
        if tries < READY_TRIES {
            let target = target.clone();
            s.after_if(READY_WAIT, move |s, _| {
                load_gpu(s, &target, track, tries + 1);
                false
            });
        }
        return;
    }
    let (build, strip) = (link.build, link.strip);
    let signal = s.library.track_waveform_signal(&track);
    let built = async move {
        let signal = signal.await.map_err(|error| error.to_string())?;
        build(&signal)
    };
    let target = target.clone();
    s.spawn(built, move |s, built, _| match built {
        Ok(waveform) => {
            crate::edit_tab(s, &target, |editor| {
                editor.gpu = Some(Gpu {
                    waveform,
                    timeline: strip(),
                    minimap: strip(),
                });
            });
        }
        Err(error) => log::warn!("Could not build the track's GPU waveform: {error}"),
    });
}

/// The CPU draws until the next GPU has the waveforms.
pub(crate) fn gpu_lost(s: &mut Luma) {
    let mut lost = Vec::new();
    for (target, editor) in &mut crate::arrange(s).editors {
        editor.gpu = None;
        if let Target::Score { track, .. } = target {
            lost.push((target.clone(), track.clone()));
        }
    }
    for (target, track) in lost {
        load_gpu(s, &target, track, 0);
    }
}

pub(crate) struct Peaks {
    bands: [Vec<f32>; 3],
    duration: f64,
}

#[derive(Clone, Copy)]
pub(crate) enum Span {
    View(View),
    Track,
}

impl Peaks {
    pub(crate) fn of(waveform: &TrackWaveform) -> Option<Self> {
        let bands = waveform
            .bands
            .as_ref()
            .or(waveform.preview_bands.as_ref())?;
        if bands.low.is_empty() || waveform.duration_seconds <= 0. {
            return None;
        }
        Some(Self {
            bands: [bands.low.clone(), bands.mid.clone(), bands.high.clone()],
            duration: waveform.duration_seconds,
        })
    }

    /// `[from, to)` is in seconds.
    fn peak(&self, band: usize, from: f64, to: f64) -> f32 {
        let samples = &self.bands[band];
        let rate = samples.len() as f64 / self.duration;
        let first = (from * rate).floor().max(0.) as usize;
        let last = ((to * rate).ceil() as usize).min(samples.len());
        if first >= samples.len() || to <= 0. {
            return 0.;
        }
        samples[first..last.max(first + 1).min(samples.len())]
            .iter()
            .copied()
            .fold(0., f32::max)
    }

    pub(crate) fn paint(
        &self,
        pen: &mut Pen,
        [x, y, w, h]: [f32; 4],
        span: Span,
        colors: [Color; 3],
    ) {
        let half = ((h - PADDING) / 2.).max(0.);
        let centre = y + h / 2.;
        let columns = w.ceil().max(0.) as usize;
        let (start, per_column) = match span {
            Span::View(view) => (view.time_at(0.), 1. / f64::from(view.zoom)),
            Span::Track => (0., self.duration / f64::from(w.max(1.))),
        };
        for (band, color) in colors.into_iter().enumerate() {
            // A run of equal columns is one rectangle, which a quiet passage
            // or a zoomed-in view has many of.
            let mut run: Option<(usize, f32)> = None;
            for column in 0..=columns {
                let height = if column < columns {
                    let from = start + per_column * column as f64;
                    if from > self.duration {
                        0.
                    } else {
                        (self.peak(band, from, from + per_column).min(1.) * half).round()
                    }
                } else {
                    -1.
                };
                match run {
                    Some((_, value)) if value == height => {}
                    Some((first, value)) => {
                        if value > 0. {
                            pen.rect(
                                [
                                    x + first as f32,
                                    centre - value,
                                    (column - first) as f32,
                                    value * 2.,
                                ],
                                color,
                            );
                        }
                        run = Some((column, height));
                    }
                    None => run = Some((column, height)),
                }
            }
        }
    }
}
