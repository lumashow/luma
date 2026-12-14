use std::rc::Rc;

use luma_ui_base::color::{hsla, to_srgb};
use luma_ui_base::node::{AgentNode, Role};
use luma_ui_base::{Borders as _, fonts, glass, instant_paint, ladder, radius, rpx};
use rune::{Color, El, LineCap, Path, Shape, canvas_with, col, el, row, text};

use crate::number::format_value;
use crate::paint;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Transport {
    pub seed: u64,
    /// Beats since the clip start, the time origin playback evaluates the
    /// random from; 0 while the playhead is outside the clip.
    pub beat: f64,
    pub playing: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    /// Beats per event of the random's time: each event draws a new value.
    /// `None` is one draw for the clip.
    pub every: Option<f64>,
    /// The share of each event that eases to the next value.
    pub glide: f64,
    /// The blob size, a share of the rig; `None` is one value for all heads.
    pub scale: Option<f64>,
    pub contrast: f64,
    pub held: Vec<String>,
}

/// The random at a head: the settings, the clip's seed, the head's place
/// (U, V, Z, 0–1 over the rig) and the beats since the clip start. `None`
/// when the settings give no value.
pub type Sampler = Rc<dyn Fn(&Settings, u64, [f64; 3], f64) -> Option<f64>>;

const SPAN: f64 = 16.;
const HEADS: usize = 48;
const SAMPLED: [f64; 3] = [0.15, 0.5, 0.85];
const STEPS: usize = 128;
const GRAPH_H: f32 = 58.;
const RIG_H: f32 = 14.;

pub struct RandomPreview {
    id: String,
    settings: Option<Settings>,
    sampler: Sampler,
}

impl RandomPreview {
    pub fn new(id: impl Into<String>, sampler: Sampler) -> Self {
        Self {
            id: id.into(),
            settings: None,
            sampler,
        }
    }

    pub fn set_value(&mut self, settings: Settings) {
        self.settings = Some(settings);
    }

    /// The host builds this again whenever the transport moves; a paused
    /// track costs no rebuilds.
    pub fn view(&self, transport: Transport) -> El {
        let id = &self.id;
        let Some(settings) = self.settings.clone() else {
            return el().agent_node(Role::Card, format!("{id} preview"));
        };
        let beat = transport.beat;
        let sampler = self.sampler.clone();
        let at = |i: usize, beats: f64| {
            sampler(&settings, transport.seed, [place(i), 0.5, 0.5], beats)
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0., 1.))
        };
        let page = (beat / SPAN).floor() * SPAN;
        let cursor = ((beat - page) / SPAN) as f32;
        let lines: Vec<Vec<Option<f64>>> = SAMPLED
            .iter()
            .map(|share| {
                let head = (share * (HEADS - 1) as f64).round() as usize;
                (0..=STEPS)
                    .map(|k| at(head, page + SPAN * k as f64 / STEPS as f64))
                    .collect()
            })
            .collect();
        let heads: Vec<Option<f64>> = (0..HEADS).map(|i| at(i, beat)).collect();
        let readable = heads.iter().all(Option::is_some);
        let graph = el()
            .w_full()
            .h(rpx(GRAPH_H))
            .child(
                canvas_with(move |[w, h], _| {
                    let rect = [0., 0., w, h];
                    let mut shape = paint::grid(Shape::new(), rect, SPAN, false);
                    for (index, line) in lines.iter().enumerate() {
                        shape = stroke_line(shape, rect, line, line_color(index));
                    }
                    shape
                })
                .absolute(0., 0.)
                .w_full()
                .h_full(),
            )
            .child(
                row()
                    .absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .child(el().h_full().w_frac(cursor.clamp(0., 1.)))
                    .child(
                        el().w(0.).h_full().child(
                            el().absolute(-rpx(0.5), 0.)
                                .w(rpx(1.))
                                .h_full()
                                .fill(ladder::foreground_alpha(0.35)),
                        ),
                    ),
            )
            .agent_node(Role::Text, format!("{id} over time"));
        let rig = canvas_with(move |[w, h], _| paint_heads([0., 0., w, h], &heads))
            .w_full()
            .h(rpx(RIG_H))
            .agent_node(Role::Text, format!("{id} along the rig"));
        let note = |words: String, alpha: f32| {
            text(words)
                .font(fonts::sans(rpx(11.), fonts::REGULAR))
                .color(ladder::foreground_alpha(alpha))
        };
        let mut card = instant_paint(col())
            .w_full()
            .gap(rpx(6.))
            .padding(rpx(9.))
            .radius(rpx(radius::ROW))
            .border_all(1., glass::hairline(0.08))
            .fill(glass::ink(0.03))
            .child(title(
                "Over time",
                format!("{} beats, 3 points", format_value(SPAN)),
            ))
            .child(graph)
            .child(title("Along the rig", format!("{HEADS} points")))
            .child(rig);
        if !readable {
            card = card.child(note("These settings give no value to show".into(), 0.5));
        }
        if !settings.held.is_empty() {
            card = card.child(note(
                format!("Shown with {}", settings.held.join(", ")),
                0.4,
            ));
        }
        card.agent_node(Role::Card, format!("{id} preview"))
    }
}

fn place(i: usize) -> f64 {
    i as f64 / (HEADS - 1) as f64
}

fn title(name: &'static str, detail: String) -> El {
    row()
        .items_end()
        .gap(rpx(6.))
        .child(
            text(name)
                .font(fonts::sans(rpx(11.), fonts::MEDIUM))
                .color(ladder::foreground_alpha(0.7)),
        )
        .child(
            text(detail)
                .font(fonts::sans(rpx(11.), fonts::REGULAR))
                .color(ladder::foreground_alpha(0.4)),
        )
}

/// `color`'s HSL, from its sRGB encoding.
fn to_hsl(color: Color) -> [f32; 3] {
    let [r, g, b, _] = to_srgb(color);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.;
    let d = max - min;
    if d == 0. {
        return [0., 0., l];
    }
    let s = d / (1. - (2. * l - 1.).abs());
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.)
    } else if max == g {
        (b - r) / d + 2.
    } else {
        (r - g) / d + 4.
    };
    [h / 6., s, l]
}

fn line_color(index: usize) -> Color {
    let [h, s, l] = to_hsl(ladder::accent());
    let lift = [0.16, 0.04, -0.08][index % 3];
    hsla(h, s, (l + lift).clamp(0., 1.), 0.95)
}

fn head_color(level: f64) -> Color {
    hsla(36. / 360., 0.55, level.clamp(0., 1.) as f32 * 0.86, 1.)
}

/// `values`, 0–1 with y up, evenly across `rect`; a missing value breaks
/// the line.
fn stroke_line(mut shape: Shape, rect: paint::Rect, values: &[Option<f64>], color: Color) -> Shape {
    let last = values.len().saturating_sub(1).max(1) as f64;
    let mut path: Option<Path> = None;
    for (k, value) in values.iter().enumerate() {
        let Some(v) = value else {
            if let Some(done) = path.take() {
                shape = shape.stroke_path(&done, rpx(1.25), LineCap::Round, color);
            }
            continue;
        };
        let at = paint::at(rect, [k as f64 / last, *v]);
        path = Some(match path {
            Some(p) => p.line_to(at),
            None => Path::new().move_to(at),
        });
    }
    if let Some(done) = path {
        shape = shape.stroke_path(&done, rpx(1.25), LineCap::Round, color);
    }
    shape
}

fn paint_heads(rect: paint::Rect, heads: &[Option<f64>]) -> Shape {
    let count = heads.len().max(1) as f32;
    let width = rect[2] / count;
    let mut shape = Shape::new();
    for (i, level) in heads.iter().enumerate() {
        let cell = [
            rect[0] + width * i as f32,
            rect[1],
            width - rpx(1.),
            rect[3],
        ];
        let color = level.map_or(ladder::foreground_alpha(0.06), head_color);
        shape = shape.rounded_rect(cell, rpx(2.), color);
    }
    shape
}
