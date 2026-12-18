//! Coordinates are written as stroke centres, `floor(x) + 0.5`, as the
//! canvas 2D timeline drew them.

use std::collections::HashSet;
use std::rc::Rc;

use luma_arrange_doc::{Clip, ClipId};
use luma_lib::models::beat_grid::BeatGrid;
use luma_ui::ladder;
use rune::{Color, Shape};

use crate::beat_grid::{Grid, mean_lengths};
use crate::editor::Cursor;
use crate::fades;
use crate::insertion::InsertMenu;
use crate::layout::{
    CLIP_HEADER, HEADER_HEIGHT, Layout, TRACK_AREA_Y, View, WAVEFORM_HEIGHT, lane_count,
};
use crate::preview::BODY_ALPHA;
use crate::waveform::Peaks;

#[derive(Clone, Default)]
pub(crate) struct Scene {
    pub(crate) clips: Rc<[Clip]>,
    pub(crate) pictured: HashSet<ClipId>,
    pub(crate) peaks: Option<Rc<Peaks>>,
    /// The GPU strip draws the waveform, over [`under`] and under [`over`].
    pub(crate) gpu: bool,
    pub(crate) beats: Option<Rc<BeatGrid>>,
    pub(crate) adjusting: bool,
    pub(crate) view: View,
    pub(crate) selected: Vec<ClipId>,
    pub(crate) cursor: Option<Cursor>,
    pub(crate) audition: crate::composite::Audition,
    pub(crate) loop_region: Option<(f64, f64)>,
    pub(crate) menu: Option<InsertMenu>,
    pub(crate) duration: f64,
    pub(crate) playhead: f32,
}

impl Scene {
    pub(crate) fn layout(&self, height: f32) -> Layout {
        Layout::new(lane_count(&self.clips), height, self.view)
    }
}

/// A [`Shape`] cannot clip by itself.
pub(crate) struct Pen {
    pub(crate) shape: Shape,
    /// `[left, top, right, bottom]`.
    pub(crate) band: [f32; 4],
}

impl Pen {
    pub(crate) fn rect(&mut self, [x, y, w, h]: [f32; 4], color: Color) {
        let [left, top, right, bottom] = self.band;
        let (x0, y0) = (x.max(left), y.max(top));
        let (x1, y1) = ((x + w).min(right), (y + h).min(bottom));
        if x1 > x0 && y1 > y0 && color.a > 0. {
            let shape = std::mem::take(&mut self.shape);
            self.shape = shape.rect([x0, y0, x1 - x0, y1 - y0], color);
        }
    }

    pub(crate) fn hairline(&mut self, x: f32, top: f32, bottom: f32, width: f32, color: Color) {
        self.rect([x + 0.5 - width / 2., top, width, bottom - top], color);
    }

    pub(crate) fn outline(&mut self, [x, y, w, h]: [f32; 4], width: f32, color: Color) {
        self.rect([x, y, w, width], color);
        self.rect([x, y + h - width, w, width], color);
        self.rect([x, y + width, width, h - 2. * width], color);
        self.rect([x + w - width, y + width, width, h - 2. * width], color);
    }

    pub(crate) fn within(&mut self, band: [f32; 4], draw: impl FnOnce(&mut Self)) {
        let outer = self.band;
        self.band = [
            band[0].max(outer[0]),
            band[1].max(outer[1]),
            band[2].min(outer[2]),
            band[3].min(outer[3]),
        ];
        draw(self);
        self.band = outer;
    }

    pub(crate) fn fill(&mut self, points: Vec<[f32; 2]>, color: Color) {
        let shape = std::mem::take(&mut self.shape);
        self.shape = shape.fill(points, color);
    }

    pub(crate) fn stroke(&mut self, points: Vec<[f32; 2]>, width: f32, color: Color) {
        let shape = std::mem::take(&mut self.shape);
        self.shape = shape.stroke(points, width, color);
    }
}

pub(crate) fn fade(color: Color, alpha: f32) -> Color {
    color.alpha(alpha)
}

/// The loop is the only mark on this canvas that describes *playback* rather
/// than the score, and a wash in the same family as the clips under it would
/// read as another layer of them.
pub(crate) fn loop_band() -> Color {
    luma_ui::color::rgb(0xeab308)
}

/// In canvas points.
pub(crate) fn clip_box(view: View, layout: Layout, clip: &Clip) -> [f32; 4] {
    let x = view.x_of(clip.start);
    let width = ((clip.end - clip.start) as f32 * view.zoom).floor().max(4.);
    [x, layout.top(clip.row) + 1., width, layout.lane - 2.]
}

/// The beat grid goes down *before* the waveform and the clips, so its lines
/// run under both, which is what makes a clip's translucent body show the
/// beats through it.
pub(crate) fn under(scene: &Scene, [width, height]: [f32; 2], shape: Shape) -> Shape {
    let mut pen = Pen {
        shape,
        band: [0., 0., width, height],
    };
    let view = scene.view;
    let (start, end) = view.visible(width);
    match &scene.beats {
        Some(beats) => beat_grid(&mut pen, beats, view, start, end, height),
        None => time_ruler(&mut pen, view, start, end),
    }
    if let Some(peaks) = scene.peaks.as_ref().filter(|_| !scene.gpu) {
        peaks.paint(
            &mut pen,
            [0., HEADER_HEIGHT, width, WAVEFORM_HEIGHT],
            crate::waveform::Span::View(view),
            [
                ladder::waveform_low(),
                ladder::waveform_mid(),
                ladder::waveform_high(),
            ],
        );
    }
    // A scrolled block runs *under* the waveform rather than over it.
    let layout = scene.layout(height);
    pen.within([0., TRACK_AREA_Y, width, height], |pen| {
        lanes(pen, layout, width);
        for clip in scene.clips.iter() {
            if clip.end < start || clip.start > end {
                continue;
            }
            let selected = scene.selected.contains(&clip.id);
            plate(
                pen,
                clip_box(view, layout, clip),
                clip,
                selected,
                scene.pictured.contains(&clip.id),
            );
        }
    });
    pen.shape
}

pub(crate) fn over(scene: &Scene, [width, height]: [f32; 2], shape: Shape) -> Shape {
    let mut pen = Pen {
        shape,
        band: [0., 0., width, height],
    };
    let view = scene.view;
    let (start, end) = view.visible(width);
    let layout = scene.layout(height);
    let solo = scene.audition.focus(&scene.clips);
    pen.within([0., TRACK_AREA_Y, width, height], |pen| {
        for clip in scene.clips.iter() {
            if clip.end < start || clip.start > end {
                continue;
            }
            let selected = scene.selected.contains(&clip.id);
            let box_ = clip_box(view, layout, clip);
            if !scene.audition.includes(clip, solo) {
                pen.rect(box_, ladder::background().alpha(0.65));
            }
            fades::paint(pen, box_, clip, selected);
            frame(pen, box_, selected);
        }
        if let Some(cursor) = scene.cursor.filter(|cursor| !cursor.audio) {
            paint_cursor(pen, layout, cursor, view, start, end);
        }
        if let Some(menu) = scene.menu {
            insertion(pen, layout, menu, view);
        }
    });
    if let Some(beats) = scene.beats.as_deref().filter(|_| scene.adjusting) {
        grid_over_waveform(&mut pen, beats, view, start, end);
    }
    if let Some(cursor) = scene.cursor.filter(|cursor| cursor.audio) {
        pen.within([0., HEADER_HEIGHT, width, TRACK_AREA_Y], |pen| {
            paint_audio_cursor(pen, cursor, view, start, end);
        });
    }
    if let Some(region) = scene.loop_region {
        paint_loop(&mut pen, region, view, width, height);
    }
    pen.shape
}

/// What is not a lane is left as the canvas's own ground: darkening it would
/// be depth below the ground, which this ladder does not have.
fn lanes(pen: &mut Pen, layout: Layout, width: f32) {
    for lane in 0..layout.rows {
        let top = layout.top(lane);
        let alpha = if lane % 2 == 0 { 0.2 } else { 0.15 };
        pen.rect([0., top, width, layout.lane], fade(ladder::card(), alpha));
        pen.rect(
            [0., top + layout.lane - 0.5, width, 1.],
            fade(ladder::foreground(), 0.08),
        );
    }
}

fn plate(pen: &mut Pen, box_: [f32; 4], clip: &Clip, selected: bool, pictured: bool) {
    let [x, y, w, _] = box_;
    pen.rect([x, y, w, CLIP_HEADER], clip.color);
    if !pictured {
        let alpha = if selected { 1. } else { BODY_ALPHA };
        pen.rect(body(box_), fade(clip.color, alpha));
    }
}

pub(crate) fn body([x, y, w, h]: [f32; 4]) -> [f32; 4] {
    [x, y + CLIP_HEADER, w, h - CLIP_HEADER]
}

/// The mark is narrower than the 8px the pointer gets.
const HANDLE_MARK: f32 = 6.;

const GRIP_SPACING: f32 = 4.;

fn frame(pen: &mut Pen, box_: [f32; 4], selected: bool) {
    let [x, y, w, _] = box_;
    pen.outline(
        box_,
        if selected { 1.5 } else { 1. },
        fade(ladder::foreground(), if selected { 0.9 } else { 0.35 }),
    );
    pen.rect(
        [x, y + CLIP_HEADER, w, 1.],
        fade(ladder::foreground(), 0.35),
    );
    if !selected {
        return;
    }
    for left in [x, x + w - HANDLE_MARK] {
        pen.rect(
            [left, y, HANDLE_MARK, CLIP_HEADER],
            fade(ladder::foreground(), 0.9),
        );
        // A round dot would look the same at this size.
        let centre = y + CLIP_HEADER / 2.;
        for step in -1..=1 {
            pen.rect(
                [
                    left + HANDLE_MARK / 2. - 1.,
                    centre + step as f32 * GRIP_SPACING - 1.,
                    2.,
                    2.,
                ],
                fade(ladder::background(), 0.5),
            );
        }
    }
}

fn paint_audio_cursor(pen: &mut Pen, cursor: Cursor, view: View, start: f64, end: f64) {
    let accent = ladder::accent();
    let Some((from, to)) = cursor.span() else {
        if cursor.start < start || cursor.start > end {
            return;
        }
        pen.hairline(
            view.x_of(cursor.start),
            HEADER_HEIGHT,
            TRACK_AREA_Y,
            2.,
            accent,
        );
        return;
    };
    if to < start || from > end {
        return;
    }
    let (left, right) = (view.x_of(from), view.x_of(to));
    let box_ = [left, HEADER_HEIGHT + 1., right - left, WAVEFORM_HEIGHT - 2.];
    pen.rect(box_, fade(accent, 0.18));
    pen.outline(box_, 2., accent);
}

fn paint_cursor(pen: &mut Pen, layout: Layout, cursor: Cursor, view: View, start: f64, end: f64) {
    let (min_row, max_row) = cursor.rows();
    let top = layout.top(min_row);
    let height = (max_row - min_row + 1) as f32 * layout.lane;
    let accent = ladder::accent();
    let Some((from, to)) = cursor.span() else {
        if cursor.start < start || cursor.start > end {
            return;
        }
        pen.hairline(view.x_of(cursor.start), top, top + height, 2., accent);
        return;
    };
    if to < start || from > end {
        return;
    }
    let (left, right) = (view.x_of(from), view.x_of(to));
    let box_ = [left, top, right - left, height];
    pen.rect(box_, fade(accent, 0.15));
    pen.outline(box_, 2., accent);
}

fn paint_loop(pen: &mut Pen, (from, to): (f64, f64), view: View, width: f32, height: f32) {
    let (left, right) = (view.x_of(from), view.x_of(to));
    if right < 0. || left > width {
        return;
    }
    let (clipped_left, clipped_right) = (left.max(0.), right.min(width));
    pen.rect(
        [
            clipped_left,
            HEADER_HEIGHT,
            clipped_right - clipped_left,
            height - HEADER_HEIGHT,
        ],
        fade(loop_band(), 0.12),
    );
    for edge in [left, right] {
        pen.hairline(edge, HEADER_HEIGHT, height, 1., fade(loop_band(), 0.7));
    }
}

/// Add mode and insert mode are told apart by their shape, because the
/// pointer is in the same place for both.
pub(crate) fn insertion(pen: &mut Pen, layout: Layout, menu: InsertMenu, view: View) {
    let accent = ladder::accent();
    let left = view.x_of(menu.start);
    let width = (view.x_of(menu.end) - left).max(2.);
    if menu.insert {
        let top = layout.top(menu.row);
        pen.hairline(left, top - 1., top + 1., width, accent);
        return;
    }
    let box_ = [left, layout.top(menu.row), width, layout.lane];
    pen.rect(box_, fade(accent, 0.1));
    pen.outline(box_, 1., fade(accent, 0.4));
}

/// Behind the waveform, the loud parts of a track cover the very lines being
/// lined up.
fn grid_over_waveform(pen: &mut Pen, beats: &BeatGrid, view: View, start: f64, end: f64) {
    let mut line = |time: f32, alpha: f32| {
        let time = f64::from(time);
        if time >= start && time <= end {
            pen.hairline(
                view.x_of(time),
                HEADER_HEIGHT,
                TRACK_AREA_Y,
                1.,
                fade(ladder::primary(), alpha),
            );
        }
    };
    match Grid::at(beats, view.zoom).0 {
        Grid::Beat(_) => {
            beats.beats.iter().for_each(|beat| line(*beat, 0.4));
            beats.downbeats.iter().for_each(|bar| line(*bar, 0.95));
        }
        Grid::Bars(every) => beats
            .downbeats
            .iter()
            .step_by(every as usize)
            .for_each(|bar| line(*bar, 0.95)),
    }
}

/// These are ordered, and the order is the contract: a numbered bar reads
/// before a plain one, a bar before a beat, a beat before its subdivisions.
const NUMBERED_BAR: f32 = 0.11;
const BAR: f32 = 0.075;
const BEAT: f32 = 0.045;
const SUBDIVISION: f32 = 0.025;
const TICK: f32 = 0.35;

fn lerp(from: f32, to: f32, amount: f32) -> f32 {
    from + (to - from) * amount
}

/// Quiet hairlines in the ground's own grey: the clips are the picture and
/// the grid is the paper under it.
fn beat_grid(pen: &mut Pen, beats: &BeatGrid, view: View, start: f64, end: f64, height: f32) {
    let (grid, fade_in) = Grid::at(beats, view.zoom);
    let (beat_length, bar_length) = mean_lengths(beats);
    let labels = Labels::at(bar_length * view.zoom);
    let mut line = |x: f32, top: f32, bottom: f32, alpha: f32| {
        if alpha > 0. {
            pen.hairline(x, top, bottom, 1., fade(ladder::foreground(), alpha));
        }
    };

    // Millisecond-rounded, which is what de-duplicates a downbeat against the
    // beat it sits on. Exact float equality would draw both, a hair apart.
    let downbeats: HashSet<i64> = beats
        .downbeats
        .iter()
        .map(|time| (f64::from(*time) * 1000.).round() as i64)
        .collect();

    if let Grid::Beat(divisions) = grid {
        let tick = ((view.zoom - 80.) / 40.).clamp(0., 1.);
        for (index, beat) in beats.beats.iter().enumerate() {
            let beat = f64::from(*beat);
            let next = beats
                .beats
                .get(index + 1)
                .map_or(beat + f64::from(beat_length), |next| f64::from(*next));
            if next < start {
                continue;
            }
            if beat > end {
                break;
            }
            for part in 1..divisions {
                let finest = divisions == 2 || part % 2 == 1;
                let x = view.x_of(beat + (next - beat) * f64::from(part) / f64::from(divisions));
                line(
                    x,
                    HEADER_HEIGHT,
                    height,
                    SUBDIVISION * if finest { fade_in } else { 1. },
                );
            }
            if beat < start || downbeats.contains(&((beat * 1000.).round() as i64)) {
                continue;
            }
            let presence = if divisions == 1 { fade_in } else { 1. };
            let x = view.x_of(beat);
            line(x, HEADER_HEIGHT, height, BEAT * presence);
            line(
                x,
                HEADER_HEIGHT - 5.,
                HEADER_HEIGHT,
                TICK * 0.5 * presence * tick,
            );
        }
    }

    let bleed = 40. / f64::from(view.zoom);
    for (index, downbeat) in beats.downbeats.iter().enumerate() {
        let downbeat = f64::from(*downbeat);
        if downbeat < start - bleed || downbeat > end {
            continue;
        }
        let major = labels.weight(index);
        let presence = match grid {
            Grid::Beat(_) => 1.,
            Grid::Bars(n) if index % n as usize != 0 => 0.,
            Grid::Bars(n) if index % (2 * n as usize) != 0 => fade_in,
            Grid::Bars(_) => 1.,
        };
        let weight = lerp(presence, 1., major);
        if weight <= 0. {
            continue;
        }
        let x = view.x_of(downbeat);
        line(
            x,
            HEADER_HEIGHT - lerp(8., 16., major),
            HEADER_HEIGHT,
            TICK * weight,
        );
        line(
            x,
            HEADER_HEIGHT,
            height,
            lerp(BAR * presence, NUMBERED_BAR, major),
        );
    }
}

pub(crate) struct BarLabel {
    pub(crate) time: f64,
    pub(crate) number: usize,
    pub(crate) alpha: f32,
}

/// A number is drawn to the *right* of its downbeat, so a downbeat just left
/// of the span still owes it a label.
pub(crate) fn bar_labels(beats: &BeatGrid, zoom: f32, start: f64, end: f64) -> Vec<BarLabel> {
    let (_, bar_length) = mean_lengths(beats);
    let labels = Labels::at(bar_length * zoom);
    let bleed = 40. / f64::from(zoom);
    beats
        .downbeats
        .iter()
        .enumerate()
        .filter_map(|(index, downbeat)| {
            let time = f64::from(*downbeat);
            let alpha = labels.weight(index);
            (time >= start - bleed && time <= end && alpha > 0.).then_some(BarLabel {
                time,
                number: index + 1,
                alpha,
            })
        })
        .collect()
}

struct Labels {
    level: u32,
    blend: f32,
}

/// In pixels.
const LABEL_SPACING: f32 = 80.;

impl Labels {
    fn at(bar: f32) -> Self {
        let exact = (LABEL_SPACING / bar.max(f32::EPSILON)).log2().max(0.);
        let level = exact.floor();
        let blend = exact - level;
        Self {
            level: (level as u32).min(30),
            // Smoothstep, so each change eases in and out.
            blend: blend * blend * (3. - 2. * blend),
        }
    }

    fn weight(&self, index: usize) -> f32 {
        let rank = if index == 0 {
            u32::MAX
        } else {
            index.trailing_zeros()
        };
        if rank > self.level {
            1.
        } else if rank == self.level {
            1. - self.blend
        } else {
            0.
        }
    }
}

fn time_ruler(pen: &mut Pen, view: View, start: f64, end: f64) {
    let interval = time_interval(view.zoom);
    let first = (start / interval as f64).floor() as i64 * interval;
    let mut tick = first;
    while (tick as f64) <= end {
        let major = tick % 10 == 0;
        pen.hairline(
            view.x_of(tick as f64),
            HEADER_HEIGHT - if major { 10. } else { 5. },
            HEADER_HEIGHT,
            1.,
            if major {
                ladder::border()
            } else {
                ladder::card()
            },
        );
        tick += i64::from(interval);
    }
}

fn time_interval(zoom: f32) -> i64 {
    if zoom < 50. { 5 } else { 1 }
}

pub(crate) fn time_labels(zoom: f32, start: f64, end: f64) -> Vec<(f64, String)> {
    let interval = time_interval(zoom);
    let first = (start / interval as f64).floor() as i64 * interval;
    (0..)
        .map(|step| first + step * interval)
        .take_while(|tick| (*tick as f64) <= end)
        .filter(|tick| tick % 10 == 0)
        .map(|tick| (tick as f64, format!("{}:{:02}", tick / 60, tick % 60)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::Labels;

    #[test]
    fn bar_numbers_change_without_a_jump() {
        let mut previous: Option<Labels> = None;
        let mut bar = 200_f32;
        while bar > 2. {
            let labels = Labels::at(bar);
            if let Some(previous) = &previous {
                for index in 0..256 {
                    assert!((labels.weight(index) - previous.weight(index)).abs() < 0.05);
                }
            }
            previous = Some(labels);
            bar *= 0.995;
        }
        let labels = Labels::at(40.);
        assert_eq!(
            [labels.weight(0), labels.weight(1), labels.weight(2)],
            [1., 0., 1.]
        );
    }
}
