use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use luma_lib::models::beat_grid::BeatGrid;
use luma_lib::models::perform::{DeckAudio, DeckMatch, LightStatus, PerformDeck, Tempo};
use luma_lib::models::waveforms::WaveformSignal;
use luma_ui::Borders as _;
use luma_ui::color::{ColorExt as _, rgb};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{Enabled, fonts, glass, ladder};
use rune::shape::Shape;
use rune::{Color, El, LiveRev, Tx, canvas_with_live, col, el, row, text};

pub use luma_arrange_doc::ClipSpan;
use luma_core::Luma;
use luma_core::stage_links::{GpuWaveform, WaveformLayout, WaveformView};

use crate::ticker::Clock;

/// One deck's GPU waveform strip, kept across frames so a frame redraws only
/// what moved.
pub type StripFn = Rc<dyn Fn(GpuWaveform, WaveformLayout) -> El>;
/// Top and bottom together, in points: the CPU columns' reach leaves the
/// same.
const WAVE_PADDING: f32 = 6.;
/// How far the GPU strip softens the shape along time, in points.
const WAVE_SMOOTHING: f32 = 1.;

/// Seconds of track the waveform shows until it is zoomed.
pub const DEFAULT_SPAN: f64 = 12.;
const MIN_SPAN: f64 = 3.;
const MAX_SPAN: f64 = 96.;
const ZOOM_STEP: f64 = 1.5;
/// How far a modified wheel zooms, per point scrolled.
const ZOOM_PER_PIXEL: f32 = 0.004;
/// Where the playhead sits across the waveform: what's coming up gets most of
/// it.
const PLAYHEAD: f64 = 0.25;
const WAVE_HEIGHT: f32 = 60.;
/// The virtual deck has the room the others would take.
const VIRTUAL_WAVE_HEIGHT: f32 = 96.;
const LANE_HEIGHT: f32 = 15.;
const LANE_GAP: f32 = 2.;
const MAX_LANES: usize = 4;
const LEFT_WIDTH: f32 = 190.;
const RIGHT_WIDTH: f32 = 96.;
const OVERVIEW_HEIGHT: f32 = 20.;
const MIN_BEAT_GAP: f32 = 5.;
const PLAYED_DIM: f32 = 0.62;
const BEATS_PER_BAR: f64 = 4.;
const CLICK_COLUMN: f32 = 2.;
/// How fast a click dies away, per beat.
const CLICK_DECAY: f32 = 5.;
/// How hard a beat hits, against the bar's.
const CLICK_BEAT: f32 = 0.55;
const MIN_CLICK_GAP: f32 = 8.;
/// Peak bins per second of a CPU waveform: at the closest zoom (3 s across a
/// deck about 600 points wide) one bin is one point.
const BINS_PER_SECOND: f64 = 200.;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WaveKey {
    Media(String),
    Track(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum GridKey {
    /// The player's own grid for its track, and which version of it.
    Media(String, u64),
    Track(String),
}

/// While its own track is on the way a deck waits for it rather than building
/// a library track's waveform for two seconds.
pub fn wave_key(deck: &PerformDeck) -> Option<WaveKey> {
    match &deck.audio {
        DeckAudio::Ready { hash, .. } => Some(WaveKey::Media(hash.clone())),
        DeckAudio::Fetching { .. } => None,
        DeckAudio::Unavailable | DeckAudio::Failed { .. } => {
            track_id(deck).map(|id| WaveKey::Track(id.to_owned()))
        }
    }
}

pub fn grid_key(deck: &PerformDeck) -> Option<GridKey> {
    match &deck.audio {
        DeckAudio::Ready {
            hash,
            grid: Some(grid),
        } => Some(GridKey::Media(hash.clone(), *grid)),
        _ => track_id(deck).map(|id| GridKey::Track(id.to_owned())),
    }
}

fn track_id(deck: &PerformDeck) -> Option<&str> {
    match &deck.track {
        DeckMatch::Matched { track_id, .. } => Some(track_id),
        _ => None,
    }
}

pub enum WaveState {
    Loading,
    Ready(Rc<Wave>),
    Failed,
}

/// A track's peaks, per band, as the GPU waveform normalises and compresses
/// them (`luma_render`'s `waveform.wgsl`), binned for drawing on the CPU
/// until the GPU waveform is built.
#[derive(Clone)]
pub struct Wave {
    peaks: Arc<[[f32; 3]]>,
    ceilings: [f32; 3],
    pub duration: f64,
    /// The track on the GPU, which the stage's compositor draws from the
    /// whole signal, smooth at any zoom.
    pub gpu: Option<GpuWaveform>,
}

impl Wave {
    /// Build on a worker: a track is millions of samples.
    pub fn build(signal: &WaveformSignal, rate: f64) -> Self {
        let samples = signal.bands[0].len();
        let duration = samples as f64 / rate;
        let per_bin = (rate / BINS_PER_SECOND).max(1.) as usize;
        let gains = [signal.gains.low, signal.gains.mid, signal.gains.high];
        let peaks: Vec<[f32; 3]> = (0..samples.div_ceil(per_bin))
            .map(|bin| {
                let (first, last) = (bin * per_bin, ((bin + 1) * per_bin).min(samples));
                std::array::from_fn(|band| {
                    let peak = signal.bands[band][first..last]
                        .iter()
                        .fold(0f32, |p, s| p.max(s.abs()));
                    let normalized = if gains[band] > 0. {
                        (peak / gains[band]).clamp(0., 1.)
                    } else {
                        0.
                    };
                    (1. + 9. * normalized).log10()
                })
            })
            .collect();
        Self {
            peaks: peaks.into(),
            ceilings: signal.ceilings,
            duration,
            gpu: None,
        }
    }

    fn peak(&self, from: f64, to: f64) -> [f32; 3] {
        let first = (from * BINS_PER_SECOND).floor().max(0.) as usize;
        let last = ((to * BINS_PER_SECOND).ceil().max(0.) as usize).min(self.peaks.len());
        let mut peak = [0f32; 3];
        for bin in self.peaks.get(first..last).unwrap_or_default() {
            for band in 0..3 {
                peak[band] = peak[band].max(bin[band]);
            }
        }
        peak
    }
}

#[derive(Default)]
pub struct TrackView {
    pub wave: Option<Rc<Wave>>,
    /// The deck's strip, once its wave is on the GPU.
    pub strip: Option<StripFn>,
    pub loading: bool,
    pub beats: Option<Rc<BeatGrid>>,
    pub clips: Option<Rc<Vec<ClipSpan>>>,
}

#[derive(Clone)]
pub struct DeckLook {
    pub span: f64,
    pub zoom: Rc<dyn Fn(&mut Luma, f64, &mut Tx)>,
    pub clock: Rc<RefCell<Clock>>,
    pub rev: LiveRev,
}

pub fn zoomed(span: f64, factor: f64) -> f64 {
    (span * factor).clamp(MIN_SPAN, MAX_SPAN)
}

/// Bar and beat at `t`, both from 1.
pub fn bar_beat(grid: &BeatGrid, t: f32) -> (usize, usize) {
    let bar = grid.downbeats.partition_point(|at| *at <= t);
    let from = bar
        .checked_sub(1)
        .map_or(f32::MIN, |last| grid.downbeats[last] - 1e-3);
    let beat =
        grid.beats.partition_point(|at| *at <= t) - grid.beats.partition_point(|at| *at < from);
    (bar.max(1), beat.max(1))
}

fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

pub fn status(deck: &PerformDeck) -> String {
    match &deck.track {
        DeckMatch::Unknown => return "Nothing loaded".to_string(),
        DeckMatch::Matching => return "Matching…".to_string(),
        DeckMatch::Matched {
            has_score: true, ..
        } => return "Score driving".to_string(),
        DeckMatch::Failed { message } => return message.clone(),
        DeckMatch::Matched { .. } | DeckMatch::Unmatched => {}
    }
    match &deck.light {
        LightStatus::Off => unlit_reason(deck).to_string(),
        LightStatus::Making { progress } if progress.is_empty() => "Making light…".to_string(),
        LightStatus::Making { progress } => format!("Making light… {progress}"),
        LightStatus::Ready => "Light from audio".to_string(),
        LightStatus::Failed { message } => message.clone(),
        LightStatus::Unavailable => NO_SCORE.to_string(),
    }
}

/// What an unscored deck says where no light model is installed.
const NO_SCORE: &str = "No score for this track";

fn unlit_reason(deck: &PerformDeck) -> &'static str {
    match deck.audio {
        DeckAudio::Fetching { .. } => "Getting the track's audio…",
        _ => "Waiting for light…",
    }
}

pub fn mix_share(deck: &PerformDeck, decks: &[PerformDeck]) -> f64 {
    if !deck.playing {
        return 0.;
    }
    let total: f64 = decks
        .iter()
        .filter(|d| d.playing)
        .map(|d| d.volume.max(0.))
        .sum();
    if total <= 0. {
        0.
    } else {
        (deck.volume.max(0.) / total).clamp(0., 1.)
    }
}

fn source(deck: &PerformDeck) -> (String, String, bool) {
    match (&deck.track, &deck.light) {
        (
            DeckMatch::Matched {
                has_score: true, ..
            },
            _,
        ) => ("Score".into(), "Scored".into(), false),
        (_, LightStatus::Ready) => ("Live model".into(), "Fully generated".into(), false),
        (_, LightStatus::Making { progress }) if progress.is_empty() => {
            ("Live model".into(), "Generating…".into(), false)
        }
        (_, LightStatus::Making { progress }) => {
            ("Live model".into(), format!("Generating {progress}"), false)
        }
        (_, LightStatus::Failed { message }) => ("Live model".into(), message.clone(), true),
        (DeckMatch::Matching, _) => ("Matching…".into(), String::new(), false),
        (DeckMatch::Failed { message }, _) => ("No light".into(), message.clone(), true),
        (DeckMatch::Unknown, LightStatus::Off | LightStatus::Unavailable) => {
            ("No light".into(), String::new(), false)
        }
        (_, LightStatus::Unavailable) => ("No light".into(), NO_SCORE.into(), false),
        (_, LightStatus::Off) => ("Live model".into(), unlit_reason(deck).into(), false),
    }
}

fn state_word(deck: &PerformDeck) -> &'static str {
    if deck.playing {
        "Playing"
    } else if deck.position <= 0.05 {
        "Cued"
    } else {
        "Paused"
    }
}

fn mix_amber() -> Color {
    rgb(0xF2A33A)
}

fn words(s: impl Into<String>, size: f32, weight: f32, color: Color) -> El {
    text(s).font(fonts::sans(size, weight)).color(color)
}

pub fn card_label(deck: &PerformDeck, beats: Option<&BeatGrid>) -> String {
    let title = if deck.title.is_empty() {
        "—".to_string()
    } else {
        deck.title.clone()
    };
    let mut readout = clock(deck.position);
    if deck.bpm > 0. {
        readout.push_str(&format!("   {:.1} BPM", deck.bpm));
    }
    if let Some(grid) = beats {
        let (bar, beat) = bar_beat(grid, deck.position as f32);
        readout.push_str(&format!("   {bar}.{beat}"));
    }
    format!("Deck {}: {title} · {readout} · {}", deck.id, status(deck))
}

pub fn strip(
    deck: &PerformDeck,
    share: f64,
    view: TrackView,
    look: DeckLook,
    (remaining, left): (rune::LiveText, String),
    controls: Option<El>,
    lane_width: Option<f32>,
) -> El {
    let status = status(deck);
    let span = look.span;
    let id = deck.id;
    let title = if deck.title.is_empty() {
        "—".to_string()
    } else {
        deck.title.clone()
    };
    let tempo = (deck.bpm > 0.).then(|| format!("{:.1} BPM", deck.bpm));
    let name = format!("Deck {}", deck.id);
    let duration = view.wave.as_ref().map(|wave| wave.duration);
    let virtual_deck = controls.is_some();
    let clips = view.clips.clone().filter(|clips| !clips.is_empty());
    let lanes = clips.as_ref().map_or(0, |clips| {
        clips
            .iter()
            .map(|clip| clip.row + 1)
            .max()
            .unwrap_or(0)
            .min(MAX_LANES)
    });
    let lanes_height = lanes as f32 * (LANE_HEIGHT + LANE_GAP);
    let wave_height = if virtual_deck {
        VIRTUAL_WAVE_HEIGHT
    } else {
        WAVE_HEIGHT
    };

    let progress = {
        let clock = look.clock.clone();
        el().w_full()
            .h(6.0)
            .radius(3.0)
            .clip_rounded(3.0)
            .fill(rgb(0x2A2A2A))
            .child(
                canvas_with_live(&look.rev, move |[w, h], _, shape| {
                    let Some(duration) = duration.filter(|d| *d > 0.) else {
                        return shape;
                    };
                    let done = (clock.borrow().deck_now(id) / duration).clamp(0., 1.) as f32;
                    shape.rounded_rect([0., 0., w * done, h], 3.0, rgb(0x9A9A9A))
                })
                .w_full()
                .h_full(),
            )
    };

    let waves = match view.wave.clone() {
        Some(wave) => {
            let gpu = wave
                .gpu
                .clone()
                .zip(view.strip.clone())
                .map(|(gpu, strip)| gpu_detail(gpu, &strip, look.clock.clone(), id, span));
            let cpu = gpu.is_none();
            let clock = look.clock.clone();
            let beats = view.beats.clone();
            let detail = canvas_with_live(&look.rev, move |[w, h], _, shape| {
                let now = clock.borrow().deck_now(id);
                paint_detail(shape, [w, h], &wave, cpu, beats.as_deref(), now, span)
            })
            .absolute(0., 0.)
            .w_full()
            .h_full();
            well(el().w_full().h_full().children(gpu).child(detail))
                .on_wheel(zoom_wheel(look.zoom.clone()))
                .on_magnify(zoom_pinch(look.zoom.clone()))
                .h(wave_height)
        }
        None => well(waiting(&deck.audio, view.loading)).h(wave_height),
    };
    let lane_strip = clips.map(|clips| {
        // Rune draws no text inside a canvas, so the clips' names are
        // elements laid out at the track's position when the view was built
        // and slid with the deck by a live offset the canvas sets as it
        // paints.
        let built_at = look.clock.borrow().deck_now(id);
        let slide = rune::Live::new([0.0_f32, 0.0]);
        let labels = lane_width
            .map(|width| clip_labels(&clips, built_at, span, width))
            .unwrap_or_else(el)
            .live_offset(&slide);
        let clock = look.clock.clone();
        let lanes = canvas_with_live(&look.rev, move |[w, h], _, shape| {
            let now = clock.borrow().deck_now(id);
            slide.set([-((now - built_at) / span) as f32 * w, 0.]);
            paint_clips(shape, [w, h], &clips, now, span)
        })
        .w_full()
        .h_full();
        el().key(format!("live/lanes-{id}"))
            .w_full()
            .h(lanes_height - LANE_GAP)
            .clip_rounded(0.0)
            .child(lanes)
            .child(labels)
    });

    let in_mix = share > 0.;
    let badge = el()
        .size(22.0, 22.0)
        .radius(4.0)
        .items_center()
        .justify_center()
        .fill(if in_mix {
            mix_amber()
        } else {
            glass::ink(0.12)
        })
        .child(words(
            if virtual_deck {
                "V".to_string()
            } else {
                deck.id.to_string()
            },
            12.,
            fonts::SEMIBOLD,
            if in_mix {
                rgb(0x141414)
            } else {
                ladder::foreground()
            },
        ));
    let word = state_word(deck);
    let mut meta = row().mt(6.0).gap(10.0);
    if let Some(tempo) = &tempo {
        meta = meta.child(words(
            tempo.clone(),
            12.,
            fonts::REGULAR,
            glass::ink(glass::TEXT_SECONDARY),
        ));
    }
    if duration.is_some() {
        meta = meta.child(
            words(left, 12., fonts::REGULAR, glass::ink(glass::TEXT_SECONDARY))
                .live_text(&remaining),
        );
    }
    meta = meta.child(words(
        word,
        12.,
        fonts::REGULAR,
        match word {
            "Paused" => rgb(0xF5C04A),
            "Cued" => glass::ink(glass::TEXT_TERTIARY),
            _ => ladder::foreground(),
        },
    ));
    let mut top = col()
        .child(
            row().gap(8.0).items_start().child(badge).child(
                col()
                    .min_w(0.0)
                    .shrink()
                    .child(title_text(title.clone()))
                    .child(
                        words(
                            if deck.artist.is_empty() {
                                status.clone()
                            } else {
                                deck.artist.clone()
                            },
                            12.,
                            fonts::REGULAR,
                            glass::ink(glass::TEXT_TERTIARY),
                        )
                        .truncate(),
                    ),
            ),
        )
        .child(meta);
    if let Some(controls) = controls {
        top = top.child(el().mt(12.0).child(controls));
    }
    let left = col()
        .w(LEFT_WIDTH)
        .min_w(0.0)
        .justify_between()
        .gap(8.0)
        .child(top);
    let mut middle = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .justify_end()
        .gap(4.0)
        .child(progress)
        .child(waves);
    if let Some(lanes) = lane_strip {
        middle = middle.child(lanes);
    }

    let (lit_by, ready, warn) = source(deck);
    let percent = (share * 100.).round() as u32;
    let right = col()
        .w(RIGHT_WIDTH)
        .justify_between()
        .gap(8.0)
        .child(
            col()
                .child(words(
                    "In the mix",
                    11.5,
                    fonts::REGULAR,
                    glass::ink(glass::TEXT_TERTIARY),
                ))
                .child(words(
                    format!("{percent}%"),
                    22.,
                    fonts::SEMIBOLD,
                    if in_mix {
                        ladder::foreground()
                    } else {
                        glass::ink(glass::TEXT_TERTIARY)
                    },
                ))
                .child(
                    row()
                        .mt(4.0)
                        .h(4.0)
                        .radius(2.0)
                        .fill(glass::ink(0.10))
                        .child(
                            el().h_full()
                                .w_frac(share as f32)
                                .radius(2.0)
                                .fill(mix_amber()),
                        ),
                )
                .agent_node(Role::Text, format!("{name} in the mix {percent}%")),
        )
        .child(
            col()
                .child(words(lit_by, 12., fonts::MEDIUM, ladder::foreground()))
                .child(words(
                    ready,
                    11.5,
                    fonts::REGULAR,
                    if warn {
                        ladder::status_warn()
                    } else {
                        glass::ink(glass::TEXT_TERTIARY)
                    },
                )),
        );

    row()
        .key(format!("live/deck-{}", deck.id))
        .hover_group()
        .w_full()
        .gap(14.0)
        .px(14.0)
        .py(12.0)
        .border_b(1.0, glass::hairline(0.10))
        .child(left)
        .child(middle)
        .child(right)
        .agent_node(Role::Card, card_label(deck, view.beats.as_deref()))
}

pub fn empty_strip(id: u8) -> El {
    row()
        .w_full()
        .items_center()
        .gap(8.0)
        .px(14.0)
        .py(10.0)
        .border_b(1.0, glass::hairline(0.10))
        .child(
            el().size(22.0, 22.0)
                .radius(4.0)
                .items_center()
                .justify_center()
                .fill(glass::ink(0.08))
                .child(words(
                    id.to_string(),
                    12.,
                    fonts::SEMIBOLD,
                    glass::ink(glass::TEXT_TERTIARY),
                )),
        )
        .child(words(
            "No track loaded",
            14.,
            fonts::REGULAR,
            glass::ink(glass::TEXT_TERTIARY),
        ))
        .agent_node(Role::Card, format!("Deck {id}: No track loaded"))
}

fn paint_clips(
    mut shape: Shape,
    [width, height]: [f32; 2],
    clips: &[ClipSpan],
    now: f64,
    span: f64,
) -> Shape {
    let left_time = now - span * PLAYHEAD;
    let x = |time: f64| ((time - left_time) / span) as f32 * width;
    for clip in clips.iter().filter(|clip| clip.row < MAX_LANES) {
        let (from, to) = (x(clip.start).max(0.), x(clip.end).min(width));
        // A hair apart from its neighbours, as the board draws them.
        let to = to - 1.;
        if to <= from {
            continue;
        }
        let top = clip.row as f32 * (LANE_HEIGHT + LANE_GAP);
        let (h, s) = hue_saturation(clip.color);
        shape = shape.rounded_rect(
            [from, top, to - from, LANE_HEIGHT],
            2.0,
            luma_ui::color::hsla(h, s * 0.55, 0.22, 1.),
        );
    }
    let playhead = width * PLAYHEAD as f32;
    shape = paint_played(shape, height, playhead);
    paint_head(shape, height, playhead)
}

/// HSL hue and saturation, 0..1, of `color` in sRGB.
fn hue_saturation(color: Color) -> (f32, f32) {
    let [r, g, b, _] = luma_ui::color::to_srgb(color);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (l, d) = ((max + min) / 2., max - min);
    if d <= f32::EPSILON {
        return (0., 0.);
    }
    let s = d / (1. - (2. * l - 1.).abs());
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.)
    } else if max == g {
        (b - r) / d + 2.
    } else {
        (r - g) / d + 4.
    };
    (h / 6., s)
}

fn clip_labels(clips: &[ClipSpan], now: f64, span: f64, width: f32) -> El {
    let left_time = now - span * PLAYHEAD;
    let x = |time: f64| ((time - left_time) / span) as f32 * width;
    let mut layer = el().absolute(0.0, 0.0).w(width).h_full();
    for clip in clips.iter().filter(|clip| clip.row < MAX_LANES) {
        let (from, to) = (x(clip.start).max(0.), x(clip.end) - 1.);
        if to - from <= 18. {
            continue;
        }
        let (h, s) = hue_saturation(clip.color);
        let top = clip.row as f32 * (LANE_HEIGHT + LANE_GAP);
        layer = layer.child(
            el().absolute(from, top)
                .size(to - from, LANE_HEIGHT)
                .clip_rounded(2.0)
                .pl(4.0)
                .child(
                    words(
                        clip.label.to_string(),
                        10.,
                        fonts::REGULAR,
                        luma_ui::color::hsla(h, s.min(0.9), 0.86, 1.),
                    )
                    .truncate(),
                ),
        );
    }
    layer
}

fn title_text(title: String) -> El {
    words(title, 13., fonts::MEDIUM, ladder::foreground())
        .min_w(0.0)
        .truncate()
}

fn info_row(leading: El, title: El, subtitle: &str, reading: Option<String>, meta: El) -> El {
    let mut readings = col().items_end().gap(1.0);
    if let Some(reading) = reading {
        readings = readings.child(
            text(reading)
                .font(fonts::sans(13., fonts::MEDIUM))
                .color(ladder::foreground()),
        );
    }
    row()
        .w_full()
        .items_center()
        .gap(10.0)
        .px(10.0)
        .py(8.0)
        .child(leading)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(1.0)
                .child(title)
                .child(
                    words(subtitle, 11., fonts::REGULAR, ladder::foreground_alpha(0.5)).truncate(),
                ),
        )
        .child(readings.child(meta))
}

fn hover_tray() -> El {
    row()
        .radius(luma_ui::radius::CONTROL)
        .fill(glass::scrim(0.6))
        .group_opacity(0.0, 1.0)
}

fn zoom_controls(look: &DeckLook, group: &str, name: &str) -> El {
    let span = look.span;
    let button = |icon: IconName, factor: f64, label: &'static str, key: &str| {
        let zoom = look.zoom.clone();
        let enabled = if zoomed(span, factor) == span {
            Enabled::No
        } else {
            Enabled::Yes
        };
        luma_ui::icon_button(icon, enabled)
            .key(format!("live/{group}-{key}"))
            .on_press_tx(move |s: &mut Luma, tx| zoom(s, factor, tx))
            .map(|el| el.help(label))
            .agent_node(Role::Button, format!("{name} {label}"))
            .el()
    };
    hover_tray()
        .child(button(IconName::Minus, ZOOM_STEP, "Zoom out", "zoom-out"))
        .child(button(IconName::Plus, 1. / ZOOM_STEP, "Zoom in", "zoom-in"))
}

/// A plain scroll is left to the panel.
fn zoom_wheel(
    zoom: Rc<dyn Fn(&mut Luma, f64, &mut Tx)>,
) -> impl Fn(&mut Luma, rune::WheelEvent, &mut Tx) -> bool + 'static {
    move |s, event, tx| {
        if !(event.mods.ctrl || event.mods.cmd) {
            return false;
        }
        zoom(s, f64::from(-event.dy * ZOOM_PER_PIXEL).exp(), tx);
        true
    }
}

/// Ctrl with the wheel comes through [`zoom_wheel`].
fn zoom_pinch(
    zoom: Rc<dyn Fn(&mut Luma, f64, &mut Tx)>,
) -> impl Fn(&mut Luma, rune::MagnifyEvent, &mut Tx) -> bool + 'static {
    move |s, event, tx| {
        if event.wheel {
            return false;
        }
        zoom(s, 1. / f64::from(1. + event.delta).max(0.1), tx);
        true
    }
}

fn well(content: El) -> El {
    el().w_full()
        .clip_rounded(0.0)
        .fill(ladder::card())
        .child(content)
}

fn waiting(audio: &DeckAudio, loading: bool) -> El {
    let note = |said: String| {
        el().w_full()
            .h_full()
            .items_center()
            .justify_center()
            .px(10.0)
            .child(
                words(
                    said.clone(),
                    11.,
                    fonts::REGULAR,
                    ladder::foreground_alpha(0.5),
                )
                .truncate(),
            )
            .agent_node(Role::Text, said)
    };
    match audio {
        DeckAudio::Fetching { progress } => {
            let done = progress.clamp(0., 1.);
            let percent = (done * 100.).round();
            row()
                .w_full()
                .h_full()
                .items_center()
                .px(12.0)
                .child(
                    row()
                        .w_full()
                        .h(3.0)
                        .radius(1.5)
                        .fill(glass::hairline(0.12))
                        .child(
                            el().h_full()
                                .w_frac(done as f32)
                                .radius(1.5)
                                .fill(ladder::primary()),
                        ),
                )
                .agent_node(
                    Role::Text,
                    format!("Getting audio from the deck, {percent}%"),
                )
        }
        DeckAudio::Failed { message } => note(message.clone()),
        _ if loading => {
            note("Preparing waveform…".into()).agent_node(Role::Text, "Preparing waveform")
        }
        _ => el().w_full().h_full(),
    }
}

/// The deck's waveform on the GPU, under [`paint_detail`]'s playhead, ticks
/// and dimming. The deck's clock is read as the strip paints, so playback
/// moves it without a build.
fn gpu_detail(
    gpu: GpuWaveform,
    strip: &StripFn,
    clock: Rc<RefCell<Clock>>,
    id: u8,
    span: f64,
) -> El {
    let layout: WaveformLayout = Rc::new(move |[width, _]| {
        if width <= 0. {
            return None;
        }
        let per_point = span / f64::from(width);
        let left_time = clock.borrow().deck_now(id) - span * PLAYHEAD;
        // Before the track starts, the picture starts right of the edge.
        let lead = (-left_time / per_point).max(0.) as f32;
        Some((
            WaveformView {
                start: left_time.max(0.),
                seconds_per_point: per_point,
                padding: WAVE_PADDING,
                smoothing: WAVE_SMOOTHING,
                colors: [
                    ladder::card(),
                    ladder::waveform_low(),
                    ladder::waveform_mid(),
                    ladder::waveform_high(),
                ],
            },
            lead,
        ))
    });
    strip(gpu, layout).absolute(0., 0.).w_full().h_full()
}

/// `cpu` draws the track's columns; with the GPU strip under it, only the
/// marks over the waveform.
fn paint_detail(
    mut shape: Shape,
    [width, height]: [f32; 2],
    wave: &Wave,
    cpu: bool,
    grid: Option<&BeatGrid>,
    now: f64,
    span: f64,
) -> Shape {
    if width <= 0. || height <= 0. {
        return shape;
    }
    let per_point = span / f64::from(width);
    let left_time = now - span * PLAYHEAD;
    // A whole point of the scroll, so the sampling doesn't shimmer as it
    // moves.
    let start = (left_time / per_point).floor();
    let shift = ((start * per_point - left_time) / per_point) as f32;
    let middle = height / 2.;
    let reach = ((height - WAVE_PADDING) * 0.5).max(0.);
    let colors = [
        ladder::waveform_low(),
        ladder::waveform_mid(),
        ladder::waveform_high(),
    ];
    let columns = if cpu { width.ceil() as i64 } else { -1 };
    for column in 0..=columns {
        let from = (start + column as f64) * per_point;
        if from + per_point < 0. || from > wave.duration {
            continue;
        }
        let peak = wave.peak(from, from + per_point);
        let x = column as f32 + shift;
        for band in 0..3 {
            let half = peak[band] * wave.ceilings[band] * reach;
            if half > 0.25 {
                shape = shape.rect([x, middle - half, 1.0, half * 2.], colors[band]);
            }
        }
    }
    let playhead = width * PLAYHEAD as f32;
    shape = paint_played(shape, height, playhead);
    if let Some(grid) = grid {
        let from = left_time as f32;
        let to = (left_time + span) as f32;
        let first = grid.beats.partition_point(|at| *at < from);
        let mut last = f32::NEG_INFINITY;
        for at in grid.beats[first..].iter().take_while(|at| **at <= to) {
            let is_bar = grid
                .downbeats
                .binary_search_by(|down| down.total_cmp(at))
                .is_ok();
            let x = ((f64::from(*at) - left_time) / span) as f32 * width;
            if !is_bar && x - last < MIN_BEAT_GAP {
                continue;
            }
            last = x;
            shape = paint_tick(shape, height, x, is_bar);
        }
    }
    paint_head(shape, height, playhead)
}

fn paint_played(shape: Shape, height: f32, x: f32) -> Shape {
    shape.rect(
        [0., 0., x.max(0.), height],
        rgb(0x141414).opacity(PLAYED_DIM),
    )
}

fn paint_tick(shape: Shape, height: f32, x: f32, is_bar: bool) -> Shape {
    shape.rect(
        [x, 0., 1., height],
        Color::WHITE.opacity(if is_bar { 0.28 } else { 0.08 }),
    )
}

fn paint_head(shape: Shape, height: f32, x: f32) -> Shape {
    shape.rect([x - 1., 0., 2., height], Color::WHITE)
}

pub fn tempo_strip(
    tempo: Tempo,
    look: DeckLook,
    (meta, said): (rune::LiveText, String),
    tap: El,
    nudges: Vec<El>,
) -> El {
    let span = look.span;
    let zoom_tray = zoom_controls(&look, "deck-tempo", "Tempo");
    let bpm = format!("{:.1}", tempo.bpm);
    let title = title_text("Tap tempo".into());
    let bar = {
        let clock = look.clock.clone();
        canvas_with_live(&look.rev, move |[w, h], _, shape| {
            let beat = clock
                .borrow()
                .beat_now()
                .map_or(tempo.beat, |(beat, _)| beat);
            paint_tempo_bar(shape, [w, h], beat)
        })
        .w_full()
        .h_full()
    };
    let beats = {
        let clock = look.clock.clone();
        canvas_with_live(&look.rev, move |[w, h], _, shape| {
            let (beat, bpm) = clock.borrow().beat_now().unwrap_or((tempo.beat, tempo.bpm));
            paint_tempo_beats(shape, [w, h], beat, bpm, span)
        })
        .w_full()
        .h_full()
    };
    let mut tray = hover_tray();
    for nudge in nudges {
        tray = tray.child(nudge);
    }
    col()
        .key("live/deck-tempo")
        .hover_group()
        .w_full()
        .child(info_row(
            tap,
            title,
            "Tap in time to set the beat",
            Some(bpm.clone()),
            text(said)
                .font(fonts::sans(10.5, fonts::REGULAR))
                .color(ladder::foreground_alpha(0.5))
                .live_text(&meta),
        ))
        .child(well(bar).h(OVERVIEW_HEIGHT))
        .child(
            well(beats)
                .on_wheel(zoom_wheel(look.zoom.clone()))
                .on_magnify(zoom_pinch(look.zoom.clone()))
                .h(WAVE_HEIGHT)
                .child(tray.pin(Some(6.0), None, None, Some(6.0)))
                .child(zoom_tray.pin(None, None, Some(6.0), Some(6.0))),
        )
        .agent_node(Role::Card, format!("Tapped tempo: {bpm} BPM"))
}

pub fn tempo_meta(beat: f64) -> String {
    let whole = beat.floor() as i64;
    format!(
        "BPM  ·  {}.{}",
        whole.div_euclid(4) + 1,
        whole.rem_euclid(4) + 1
    )
}

pub fn remaining(duration: f64, position: f64) -> String {
    format!("−{}", clock(duration - position))
}

fn paint_tempo_bar(shape: Shape, [width, height]: [f32; 2], beat: f64) -> Shape {
    let start = (beat / BEATS_PER_BAR).floor() * BEATS_PER_BAR;
    let shape = paint_click(shape, [width, height], start, BEATS_PER_BAR, 2.);
    let x = ((beat - start) / BEATS_PER_BAR) as f32 * width;
    paint_head(paint_played(shape, height, x), height, x)
}

fn paint_tempo_beats(
    mut shape: Shape,
    [width, height]: [f32; 2],
    beat: f64,
    bpm: f64,
    span: f64,
) -> Shape {
    let across = span * bpm / 60.;
    if across <= 0. || width <= 0. {
        return shape;
    }
    let from = beat - across * PLAYHEAD;
    shape = paint_click(shape, [width, height], from, across, 6.);
    let playhead = width * PLAYHEAD as f32;
    shape = paint_played(shape, height, playhead);
    let every = click_unit(width, across);
    for hit in (from / every).ceil() as i64..=((from + across) / every).floor() as i64 {
        let x = ((hit as f64 * every - from) / across) as f32 * width;
        shape = paint_tick(shape, height, x, hit.rem_euclid(BEATS_PER_BAR as i64) == 0);
    }
    paint_head(shape, height, playhead)
}

fn click_unit(width: f32, beats: f64) -> f64 {
    let mut every = 1.;
    while width < MIN_CLICK_GAP * (beats / every) as f32 {
        every *= BEATS_PER_BAR;
    }
    every
}

/// Its columns sit on a fixed lattice of beats, so it does not shimmer as it
/// scrolls.
fn paint_click(
    mut shape: Shape,
    [width, height]: [f32; 2],
    from: f64,
    beats: f64,
    padding: f32,
) -> Shape {
    if beats <= 0. || width <= 0. {
        return shape;
    }
    let every = click_unit(width, beats);
    let (from, beats) = (from / every, beats / every);
    let per_column = beats * f64::from(CLICK_COLUMN / width);
    let first = (from / per_column).floor() as i64;
    let columns = (width / CLICK_COLUMN).ceil() as i64 + 1;
    let middle = height / 2.;
    let reach = (height / 2. - padding).max(1.);
    for column in first..first + columns {
        let start = column as f64 * per_column;
        // The column past the end would show the next bar's hit.
        if start >= from + beats - per_column * 1e-3 {
            break;
        }
        let end = (start + per_column).min(from + beats);
        // A column wide enough to hold a hit shows the hit, at any zoom.
        let on_beat = start.ceil() < end;
        let on_bar = (start / BEATS_PER_BAR).ceil() < end / BEATS_PER_BAR
            || (!on_beat && start.floor().rem_euclid(BEATS_PER_BAR) == 0.);
        let since = if on_beat { 0. } else { start - start.floor() };
        let level = if on_bar { 1. } else { CLICK_BEAT } * (-CLICK_DECAY * since as f32).exp();
        let half = (reach * level).max(0.5);
        let x = ((start - from) / per_column) as f32 * CLICK_COLUMN;
        shape = shape.rect(
            [x, middle - half, CLICK_COLUMN, half * 2.],
            if on_bar {
                ladder::waveform_mid()
            } else {
                ladder::waveform_low()
            },
        );
    }
    shape
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> BeatGrid {
        let beats: Vec<f32> = (0..16).map(|index| index as f32 * 0.5).collect();
        BeatGrid {
            downbeats: beats.iter().copied().step_by(4).collect(),
            beats,
            bpm: 120.,
            downbeat_offset: 0.,
            beats_per_bar: 4,
        }
    }

    #[test]
    fn bar_and_beat_count_from_one() {
        let grid = grid();
        assert_eq!(bar_beat(&grid, 0.1), (1, 1));
        assert_eq!(bar_beat(&grid, 1.6), (1, 4));
        assert_eq!(bar_beat(&grid, 2.0), (2, 1));
        assert_eq!(bar_beat(&grid, 4.75), (3, 2));
    }

    #[test]
    fn before_the_first_beat_is_the_first_bar() {
        let mut grid = grid();
        for at in grid.beats.iter_mut().chain(&mut grid.downbeats) {
            *at += 1.;
        }
        assert_eq!(bar_beat(&grid, 0.5), (1, 1));
    }

    #[test]
    fn a_click_thins_out_rather_than_crowding() {
        assert_eq!(click_unit(320., 8.), 1., "room for every beat");
        for beats in [24., 80., 192., 320.] {
            let every = click_unit(320., beats);
            assert!(
                320. / (beats / every) >= f64::from(MIN_CLICK_GAP),
                "{beats}"
            );
        }
        assert!(click_unit(320., 320.) > click_unit(320., 24.));
    }

    fn deck(audio: DeckAudio, track: DeckMatch) -> PerformDeck {
        PerformDeck {
            id: 1,
            title: String::new(),
            artist: String::new(),
            bpm: 120.,
            position: 0.,
            rate: 1.,
            playing: false,
            track,
            audio,
            light: LightStatus::Off,
            volume: 1.,
        }
    }

    fn matched() -> DeckMatch {
        DeckMatch::Matched {
            track_id: "library".into(),
            title: String::new(),
            artist: String::new(),
            has_score: true,
            manual: false,
        }
    }

    #[test]
    fn the_players_track_and_grid_win_over_the_library_track() {
        let ready = deck(
            DeckAudio::Ready {
                hash: "track".into(),
                grid: Some(7),
            },
            matched(),
        );
        assert_eq!(wave_key(&ready), Some(WaveKey::Media("track".into())));
        assert_eq!(grid_key(&ready), Some(GridKey::Media("track".into(), 7)));
    }

    #[test]
    fn a_deck_with_no_track_of_its_own_falls_back_to_its_library_track() {
        let failed = deck(
            DeckAudio::Failed {
                message: "gone".into(),
            },
            matched(),
        );
        assert_eq!(wave_key(&failed), Some(WaveKey::Track("library".into())));
        assert_eq!(grid_key(&failed), Some(GridKey::Track("library".into())));
        let fetching = deck(DeckAudio::Fetching { progress: 0.5 }, matched());
        assert_eq!(
            wave_key(&fetching),
            None,
            "it waits for the deck's own track"
        );
    }

    #[test]
    fn a_track_with_no_score_is_lit_from_its_audio_and_a_score_wins() {
        let with = |track: DeckMatch, light: LightStatus| {
            status(&PerformDeck {
                light,
                ..deck(DeckAudio::Unavailable, track)
            })
        };
        let making = LightStatus::Making {
            progress: "Listening".into(),
        };
        let said = with(DeckMatch::Unmatched, making.clone());
        assert!(said.contains("Listening"), "{said}");
        assert_eq!(
            with(DeckMatch::Unmatched, LightStatus::Ready),
            "Light from audio",
            "light drives"
        );
        let failed = LightStatus::Failed {
            message: "This track has no beat grid to make light on".into(),
        };
        assert_eq!(
            with(DeckMatch::Unmatched, failed),
            "This track has no beat grid to make light on",
            "a track that cannot be lit says why"
        );
        assert_eq!(
            with(matched(), making),
            with(matched(), LightStatus::Off),
            "a score drives whatever the light"
        );
    }
}
