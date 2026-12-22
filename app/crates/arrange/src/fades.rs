//! A curve over the clip other than a fade shape is drawn but has no
//! handles; the sheet's curve editor edits it. An alpha wired any other way
//! has no one line to draw.

use luma_arrange_doc::{Clip, ClipId};
use luma_patterns as p;
use luma_ui::ladder;
use luma_ui::node::{NodeFlags, Role, paint_node};
use p::clip_graph::{ClipGraph, Input, Kind, Node};
use rune::{Cursor, El};

use crate::beat_grid::{SNAP_CAPTURE_DRAG, snap};
use crate::editor::{Cursor as Span, Editor};
use crate::input::{Gesture, Initial};
use crate::paint::{Pen, body, clip_box, fade};

const ALPHA: &str = "alpha";

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Level {
    Flat(f64),
    Curve(p::Envelope),
}

const INSET: f32 = 3.;
const GRAB: f32 = 6.;
const LINE_GRAB: f32 = 4.;
const MARK: f32 = 6.;
const BEND_MIN: f32 = 16.;
const BODY_MIN: f32 = 12.;
const WIDTH_MIN: f32 = 24.;
const EPSILON: f64 = 1e-9;

fn raised(ease: p::Ease, by: f64) -> p::Ease {
    let Some([x1, y1, x2, y2]) = ease.handles() else {
        return ease;
    };
    let lift = |y: f64| (y + by).clamp(0., 1.);
    let raised = [x1, lift(y1), x2, lift(y2)];
    let line = p::Ease::Linear.handles().unwrap();
    if raised
        .iter()
        .zip(line)
        .all(|(a, b)| (a - b).abs() <= EPSILON)
    {
        p::Ease::Linear
    } else {
        p::Ease::Bezier(raised)
    }
}

/// Fade lengths are shares of the clip, 0–1, and never sum past 1. Each fade
/// has an ease, local to the fade, so its shape keeps when the fade or the
/// level changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Fades {
    pub(crate) level: f64,
    pub(crate) fade_in: f64,
    pub(crate) fade_out: f64,
    pub(crate) bend_in: p::Ease,
    pub(crate) bend_out: p::Ease,
}

impl Fades {
    pub(crate) fn flat(level: f64) -> Self {
        Self {
            level: level.clamp(0., 1.),
            fade_in: 0.,
            fade_out: 0.,
            bend_in: p::Ease::Linear,
            bend_out: p::Ease::Linear,
        }
    }

    pub(crate) fn of_curve(curve: &p::Envelope) -> Option<Self> {
        if curve.points.is_empty() {
            return None;
        }
        let points: Vec<(f64, f64)> = curve
            .points
            .iter()
            .map(|point| (point.x, point.value))
            .collect();
        let zero = |v: f64| v.abs() <= EPSILON;
        let last = points.len() - 1;
        let (mut first, mut end) = (0, last);
        let mut fades = Self::flat(points[0].1);
        if last >= 1 && zero(points[0].1) && points[1].1 > EPSILON && curve.ease(0) != p::Ease::Hold
        {
            fades.fade_in = points[1].0;
            fades.bend_in = curve.ease(0);
            first = 1;
        }
        if end > first
            && zero(points[end].1)
            && points[end - 1].1 > EPSILON
            && curve.ease(end - 1) != p::Ease::Hold
        {
            fades.fade_out = 1. - points[end - 1].0;
            fades.bend_out = curve.ease(end - 1);
            end -= 1;
        }
        let level = points[first].1;
        if !(0. ..=1.).contains(&level)
            || points[first..=end]
                .iter()
                .any(|(_, v)| (v - level).abs() > EPSILON)
        {
            return None;
        }
        fades.level = level;
        Some(fades)
    }

    pub(crate) fn value(self) -> Level {
        let level = self.level.clamp(0., 1.);
        let fade_in = self.fade_in.clamp(0., 1.);
        let fade_out = self.fade_out.clamp(0., 1. - fade_in);
        if fade_in <= EPSILON && fade_out <= EPSILON {
            return Level::Flat(level);
        }
        let mut points = Vec::with_capacity(4);
        let mut eases = Vec::with_capacity(3);
        if fade_in > EPSILON {
            points.push([0., 0.]);
            eases.push(self.bend_in);
            points.push([fade_in, level]);
        } else {
            points.push([0., level]);
        }
        let hold = 1. - fade_out;
        if fade_out > EPSILON {
            if hold > points.last().unwrap()[0] + EPSILON {
                eases.push(p::Ease::Linear);
                points.push([hold, level]);
            }
            eases.push(self.bend_out);
            points.push([1., 0.]);
        } else if points.last().unwrap()[0] < 1. - EPSILON {
            eases.push(p::Ease::Linear);
            points.push([1., level]);
        }
        Level::Curve(p::Envelope::eased(points, &eases))
    }

    pub(crate) fn with_fade_in(self, share: f64) -> Self {
        Self {
            fade_in: share.clamp(0., 1. - self.fade_out),
            ..self
        }
    }

    pub(crate) fn with_fade_out(self, share: f64) -> Self {
        Self {
            fade_out: share.clamp(0., 1. - self.fade_in),
            ..self
        }
    }
}

pub(crate) enum Alpha {
    Fades(Fades),
    Custom(p::Envelope),
}

impl Alpha {
    fn curve(&self) -> p::Envelope {
        match self {
            Self::Fades(fades) => match fades.value() {
                Level::Curve(curve) => curve,
                Level::Flat(level) => p::Envelope::linear(vec![[0., level], [1., level]]),
            },
            Self::Custom(curve) => curve.clone(),
        }
    }
}

fn over_clip<'a>(graph: &'a ClipGraph, out: &str) -> Option<(&'a str, &'a Node)> {
    let id = graph.nodes.get(out)?.inputs.get(ALPHA)?.source()?;
    let curve = graph.nodes.get(id)?;
    let shared = graph
        .nodes
        .iter()
        .flat_map(|(at, node)| node.wires().map(move |(name, from)| (at, name, from)))
        .any(|(at, name, from)| from == id && (at != out || name != ALPHA));
    if curve.kind != Kind::Curve || curve.setting("kind") != Some("number") || shared {
        return None;
    }
    let time = graph.nodes.get(curve.inputs.get("x")?.source()?)?;
    let zero = |name: &str| match time.inputs.get(name) {
        None => true,
        Some(Input::Number(v)) => *v == 0.,
        Some(_) => false,
    };
    let once = !["every", "on", "duration"]
        .iter()
        .any(|input| time.inputs.contains_key(*input));
    (time.kind == Kind::Time && once && zero("delay") && zero("phase")).then_some((id, curve))
}

/// `None` for an alpha that is random, audio, space or a per-hit curve: those
/// change on their own and have no one line to draw.
pub(crate) fn alpha(clip: &Clip) -> Option<Alpha> {
    alpha_of(&clip.core.as_ref()?.graph)
}

fn alpha_of(graph: &ClipGraph) -> Option<Alpha> {
    let (out, node) = graph.output()?;
    match node.inputs.get(ALPHA) {
        None => return Some(Alpha::Fades(Fades::flat(1.))),
        Some(Input::Number(v)) => return Some(Alpha::Fades(Fades::flat(*v))),
        _ => {}
    }
    let (_, curve) = over_clip(graph, out)?;
    let bound = |name: &str, empty: f64| match curve.inputs.get(name) {
        None => Some(empty),
        Some(Input::Number(v)) => Some(*v),
        Some(_) => None,
    };
    let (low, high) = (bound("low", 0.)?, bound("high", 1.)?);
    let shape = match curve.inputs.get("shape") {
        None => p::Envelope::linear(vec![[0., 0.], [1., 1.]]),
        Some(Input::Points(points)) => points.clone(),
        Some(_) => return None,
    };
    if low == 0.
        && high == 0.
        && let Some(f) = Fades::of_curve(&shape)
    {
        return Some(Alpha::Fades(Fades { level: 0., ..f }));
    }
    let line = shape.map(|v| low + v * (high - low));
    Some(match Fades::of_curve(&line) {
        Some(fades) => Alpha::Fades(fades),
        None => Alpha::Custom(line),
    })
}

/// `false` when `value` is already stored, so an idle drag records no edit.
pub(crate) fn store(clips: &mut [Clip], id: &str, value: &Level) -> bool {
    clips
        .iter_mut()
        .find(|clip| clip.id.as_ref() == id)
        .is_some_and(|clip| set(clip, |graph| write(graph, value)))
}

/// At zero opacity a flat line would lose the fade handles. Keep their
/// shape and mute the curve with its upper bound instead.
pub(crate) fn write_fades(graph: &mut ClipGraph, fades: Fades) {
    if fades.level > EPSILON || (fades.fade_in <= EPSILON && fades.fade_out <= EPSILON) {
        write(graph, &fades.value());
        return;
    }
    write(graph, &Fades { level: 1., ..fades }.value());
    let id = graph
        .output()
        .and_then(|(out, _)| over_clip(graph, out))
        .map(|(id, _)| id.to_owned());
    if let Some(id) = id {
        graph
            .nodes
            .get_mut(&id)
            .unwrap()
            .inputs
            .insert("high".into(), Input::Number(fades.level));
    }
}

fn write(graph: &mut ClipGraph, value: &Level) {
    let Some(out) = graph.output().map(|(id, _)| id.to_owned()) else {
        return;
    };
    let points = match value {
        Level::Flat(level) => {
            if let Some(node) = graph.nodes.get_mut(&out) {
                node.inputs.insert(ALPHA.into(), Input::Number(*level));
            }
            luma_arrange_sheet::edit::prune(graph);
            return;
        }
        Level::Curve(points) => Input::Points(points.clone()),
    };
    if let Some(id) = over_clip(graph, &out).map(|(id, _)| id.to_owned()) {
        let curve = graph.nodes.get_mut(&id).expect("the alpha curve");
        curve.inputs.insert("shape".into(), points);
        curve.inputs.remove("low");
        curve.inputs.remove("high");
        return;
    }
    let time = graph.next_id(Kind::Time);
    graph.nodes.insert(time.clone(), Node::new(Kind::Time));
    let curve = graph.next_id(Kind::Curve);
    graph.nodes.insert(
        curve.clone(),
        Node::new(Kind::Curve)
            .with_setting("kind", "number")
            .with_input("x", Input::wire(time))
            .with_input("shape", points),
    );
    if let Some(node) = graph.nodes.get_mut(&out) {
        node.inputs.insert(ALPHA.into(), Input::wire(curve));
    }
    luma_arrange_sheet::edit::prune(graph);
}

fn set(clip: &mut Clip, edit: impl FnOnce(&mut ClipGraph)) -> bool {
    let Some(core) = clip.core.as_mut() else {
        return false;
    };
    let mut graph = core.graph.clone();
    edit(&mut graph);
    if graph == core.graph {
        return false;
    }
    std::sync::Arc::make_mut(core).graph = graph;
    clip.refresh();
    true
}

pub(crate) fn faded(clip: &Clip) -> Option<Fades> {
    match alpha(clip)? {
        Alpha::Fades(fades) if fades.fade_in > EPSILON || fades.fade_out > EPSILON => Some(fades),
        _ => None,
    }
}

/// `length` is in seconds. The fades keep the same lengths in time: a DAW's
/// fades do not stretch with the clip.
pub(crate) fn refit(clip: &mut Clip, fades: Fades, length: f64) {
    let now = (clip.end - clip.start).max(EPSILON);
    let (fade_in, fade_out) = (fades.fade_in * length, fades.fade_out * length);
    let refit = Fades {
        fade_in: 0.,
        fade_out: 0.,
        ..fades
    }
    .with_fade_in(fade_in / now)
    .with_fade_out(fade_out / now);
    set(clip, |graph| write_fades(graph, refit));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    FadeIn,
    FadeOut,
    BendIn,
    BendOut,
    Segment(usize),
}

impl Part {
    fn label(self) -> String {
        match self {
            Self::FadeIn => "fade in".into(),
            Self::FadeOut => "fade out".into(),
            Self::BendIn => "fade in bend".into(),
            Self::BendOut => "fade out bend".into(),
            Self::Segment(index) => format!("fade {}", index + 1),
        }
    }

    pub(crate) fn cursor(self, dragging: bool) -> Cursor {
        match self {
            Self::FadeIn | Self::FadeOut => Cursor::ResizeEw,
            Self::BendIn | Self::BendOut if dragging => Cursor::Grabbing,
            Self::BendIn | Self::BendOut => Cursor::Grab,
            Self::Segment(_) => Cursor::ResizeNs,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Grab {
    pub(crate) part: Part,
    /// A plain value is one flat segment.
    curve: p::Envelope,
    fades: Option<Fades>,
}

/// In canvas points.
#[derive(Clone, Copy)]
struct Frame {
    left: f32,
    width: f32,
    top: f32,
    height: f32,
    /// `[x, y, w, h]`.
    body: [f32; 4],
}

impl Frame {
    fn of(box_: [f32; 4]) -> Self {
        let body = body(box_);
        Self {
            left: body[0],
            width: body[2],
            top: body[1] + INSET,
            height: (body[3] - 2. * INSET).max(1.),
            body,
        }
    }

    fn x(self, progress: f64) -> f32 {
        self.left + progress as f32 * self.width
    }

    fn y(self, value: f64) -> f32 {
        self.top + (1. - value.clamp(0., 1.) as f32) * self.height
    }

    fn editable(self) -> bool {
        self.width >= WIDTH_MIN && self.body[3] >= BODY_MIN
    }
}

fn handles(frame: Frame, fades: Fades) -> Vec<(Part, [f32; 2])> {
    if !frame.editable() {
        return Vec::new();
    }
    let top = frame.y(fades.level);
    let curve = match fades.value() {
        Level::Curve(curve) => Some(curve),
        Level::Flat(_) => None,
    };
    let on_line = |x: f64| {
        frame.y(curve
            .as_ref()
            .map_or(fades.level / 2., |curve| curve.sample(x)))
    };
    let mut handles = vec![
        (Part::FadeIn, [frame.x(fades.fade_in), top]),
        (Part::FadeOut, [frame.x(1. - fades.fade_out), top]),
    ];
    if fades.fade_in as f32 * frame.width >= BEND_MIN {
        let x = fades.fade_in / 2.;
        handles.push((Part::BendIn, [frame.x(x), on_line(x)]));
    }
    if fades.fade_out as f32 * frame.width >= BEND_MIN {
        let x = 1. - fades.fade_out / 2.;
        handles.push((Part::BendOut, [frame.x(x), on_line(x)]));
    }
    handles
}

fn hit(box_: [f32; 4], clip: &Clip, [x, y]: [f32; 2]) -> Option<Grab> {
    let frame = Frame::of(box_);
    if !frame.editable()
        || x < frame.left - GRAB
        || x > frame.left + frame.width + GRAB
        || y < frame.body[1]
        || y > frame.body[1] + frame.body[3]
    {
        return None;
    }
    let alpha = alpha(clip)?;
    let fades = match &alpha {
        Alpha::Fades(fades) => Some(*fades),
        Alpha::Custom(_) => None,
    };
    let curve = alpha.curve();
    let grab = |part| {
        Some(Grab {
            part,
            curve: curve.clone(),
            fades,
        })
    };
    let near = |c: [f32; 2]| (c[0] - x).abs() <= GRAB && (c[1] - y).abs() <= GRAB;
    if let Some((part, _)) = fades
        .map(|fades| handles(frame, fades))
        .unwrap_or_default()
        .into_iter()
        .find(|(_, c)| near(*c))
    {
        return grab(part);
    }
    let progress = f64::from((x - frame.left) / frame.width);
    if (y - frame.y(curve.sample(progress.clamp(0., 1.)))).abs() > LINE_GRAB {
        return None;
    }
    let index = curve
        .points
        .windows(2)
        .position(|pair| (pair[0].x..=pair[1].x).contains(&progress))?;
    grab(Part::Segment(index))
}

/// `span` is the clip's seconds, `time` the pointer's time, snapped; `rise` is
/// how far the pointer went up and `height` the line's travel from 0 to 1, in
/// points.
fn moved(grab: &Grab, span: (f64, f64), time: f64, rise: f32, height: f32) -> Level {
    match (grab.part, grab.fades) {
        (Part::Segment(index), _) => lift(&grab.curve, index, f64::from(rise / height.max(1.))),
        (part, Some(fades)) => {
            dragged(part, fades, span, time, f64::from(rise / height.max(1.))).value()
        }
        (_, None) => Level::Curve(grab.curve.clone()),
    }
}

/// Eases are local to their segments, so every segment keeps its shape.
fn lift(curve: &p::Envelope, index: usize, by: f64) -> Level {
    let mut curve = curve.clone();
    for point in curve.points.iter_mut().skip(index).take(2) {
        point.value = (point.value + by).clamp(0., 1.);
    }
    match Fades::of_curve(&curve) {
        Some(fades) => fades.value(),
        None => Level::Curve(curve),
    }
}

/// `rise` is in alpha. A bend follows the pointer: the middle of a cubic
/// moves 3/4 of what its two handles move. A fade-out's ease runs downward,
/// so raising it lowers its handles.
fn dragged(part: Part, fades: Fades, span: (f64, f64), time: f64, rise: f64) -> Fades {
    let length = (span.1 - span.0).max(EPSILON);
    match part {
        Part::FadeIn => fades.with_fade_in((time - span.0) / length),
        Part::FadeOut => fades.with_fade_out((span.1 - time) / length),
        Part::BendIn | Part::BendOut if fades.level > EPSILON => {
            let by = rise / fades.level / 0.75;
            if part == Part::BendIn {
                Fades {
                    bend_in: raised(fades.bend_in, by),
                    ..fades
                }
            } else {
                Fades {
                    bend_out: raised(fades.bend_out, -by),
                    ..fades
                }
            }
        }
        Part::BendIn | Part::BendOut => fades,
        Part::Segment(_) => fades,
    }
}

fn travel(box_: [f32; 4]) -> f32 {
    Frame::of(box_).height
}

/// `left` starts first and `right` starts inside it and ends after it.
fn crossfade(clips: &mut [Clip], left: &str, right: &str) -> bool {
    let span = |id: &str| {
        clips
            .iter()
            .find(|clip| clip.id.as_ref() == id)
            .map(|clip| (clip.start, clip.end))
    };
    let (Some(a), Some(b)) = (span(left), span(right)) else {
        return false;
    };
    let overlap = a.1 - b.0;
    if !(a.0 < b.0 && b.0 < a.1 && a.1 < b.1) || overlap <= 0. {
        return false;
    }
    let fades = |id: &str| {
        clips
            .iter()
            .find(|clip| clip.id.as_ref() == id)
            .and_then(alpha)
            .and_then(|alpha| match alpha {
                Alpha::Fades(fades) => Some(fades),
                Alpha::Custom(_) => None,
            })
    };
    let (Some(out), Some(into)) = (fades(left), fades(right)) else {
        return false;
    };
    let out = out.with_fade_out(overlap / (a.1 - a.0)).value();
    let into = into.with_fade_in(overlap / (b.1 - b.0)).value();
    let changed = store(clips, left, &out);
    store(clips, right, &into) || changed
}

pub(crate) fn paint(pen: &mut Pen, box_: [f32; 4], clip: &Clip, selected: bool) {
    let Some(alpha) = alpha(clip) else {
        return;
    };
    let frame = Frame::of(box_);
    if frame.width < 2. || frame.body[3] < 4. {
        return;
    }
    let line = outline(frame, &alpha);
    let body_top = frame.body[1];
    let weight = if selected { 1.5 } else { 1. };
    let ink = fade(ladder::foreground(), if selected { 0.9 } else { 0.6 });
    let shade = fade(ladder::background(), 0.4);
    match line[..] {
        [from, to] if from[1] == to[1] => {
            // A level, nearly every clip, is two boxes rather than two
            // tessellated paths.
            let width = to[0] - from[0];
            pen.rect([from[0], body_top, width, from[1] - body_top], shade);
            pen.rect([from[0], from[1] - weight / 2., width, weight], ink);
        }
        _ => {
            let mut region = vec![[frame.left, body_top], [frame.left + frame.width, body_top]];
            region.extend(line.iter().rev());
            // Pen clips only rects to its band; a clip scrolled under the
            // waveform must not shade it.
            let polygon = clip_polygon(region, pen.band);
            pen.fill(polygon, shade);
            for run in clip_polyline(&line, pen.band) {
                pen.stroke(run, weight, ink);
            }
        }
    }
    let Alpha::Fades(fades) = alpha else {
        return;
    };
    let [left, top, right, bottom] = pen.band;
    let fill = fade(ladder::foreground(), if selected { 0.95 } else { 0.7 });
    let border = fade(ladder::background(), 0.6);
    for (_, [x, y]) in handles(frame, fades) {
        let r = MARK / 2.;
        if x - r < left || x + r > right || y - r < top || y + r > bottom {
            continue;
        }
        let shape = std::mem::take(&mut pen.shape);
        pen.shape = shape.rounded_rect([x - r, y - r, MARK, MARK], r, fill);
        pen.stroke(ring([x, y], r - 0.5), 1., border);
    }
}

fn ring([x, y]: [f32; 2], r: f32) -> Vec<[f32; 2]> {
    const STEPS: usize = 16;
    (0..=STEPS)
        .map(|i| {
            let a = i as f32 / STEPS as f32 * std::f32::consts::TAU;
            [x + r * a.cos(), y + r * a.sin()]
        })
        .collect()
}

/// Sutherland–Hodgman against `[left, top, right, bottom]`.
fn clip_polygon(mut points: Vec<[f32; 2]>, [left, top, right, bottom]: [f32; 4]) -> Vec<[f32; 2]> {
    type Inside = fn([f32; 2], f32) -> bool;
    type Cross = fn([f32; 2], [f32; 2], f32) -> [f32; 2];
    fn at_x(a: [f32; 2], b: [f32; 2], x: f32) -> [f32; 2] {
        let t = (x - a[0]) / (b[0] - a[0]);
        [x, a[1] + t * (b[1] - a[1])]
    }
    fn at_y(a: [f32; 2], b: [f32; 2], y: f32) -> [f32; 2] {
        let t = (y - a[1]) / (b[1] - a[1]);
        [a[0] + t * (b[0] - a[0]), y]
    }
    let edges: [(f32, Inside, Cross); 4] = [
        (left, |p, e| p[0] >= e, at_x),
        (right, |p, e| p[0] <= e, at_x),
        (top, |p, e| p[1] >= e, at_y),
        (bottom, |p, e| p[1] <= e, at_y),
    ];
    for (edge, inside, cross) in edges {
        let Some(&last) = points.last() else {
            break;
        };
        let mut out = Vec::with_capacity(points.len() + 2);
        let mut prev = last;
        for &point in &points {
            match (inside(prev, edge), inside(point, edge)) {
                (true, true) => out.push(point),
                (true, false) => out.push(cross(prev, point, edge)),
                (false, true) => {
                    out.push(cross(prev, point, edge));
                    out.push(point);
                }
                (false, false) => {}
            }
            prev = point;
        }
        points = out;
    }
    points
}

/// Liang–Barsky per segment.
fn clip_polyline(line: &[[f32; 2]], [left, top, right, bottom]: [f32; 4]) -> Vec<Vec<[f32; 2]>> {
    let mut runs: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut open = false;
    for pair in line.windows(2) {
        let ([x0, y0], [x1, y1]) = (pair[0], pair[1]);
        let (dx, dy) = (x1 - x0, y1 - y0);
        let (mut t0, mut t1) = (0f32, 1f32);
        let mut keep = true;
        for (p, q) in [
            (-dx, x0 - left),
            (dx, right - x0),
            (-dy, y0 - top),
            (dy, bottom - y0),
        ] {
            if p == 0. {
                if q < 0. {
                    keep = false;
                    break;
                }
            } else {
                let t = q / p;
                if p < 0. {
                    t0 = t0.max(t);
                } else {
                    t1 = t1.min(t);
                }
            }
        }
        if !keep || t0 > t1 {
            open = false;
            continue;
        }
        let a = [x0 + t0 * dx, y0 + t0 * dy];
        let b = [x0 + t1 * dx, y0 + t1 * dy];
        match runs.last_mut() {
            Some(run) if open && t0 == 0. => run.push(b),
            _ => runs.push(vec![a, b]),
        }
        open = t1 == 1.;
    }
    runs
}

fn outline(frame: Frame, alpha: &Alpha) -> Vec<[f32; 2]> {
    // Both ends, every key and each side of it, so holds keep their corners;
    // and, inside a bend only, enough even samples for it to read as a curve.
    // A straight segment needs nothing between its keys.
    let curve = alpha.curve();
    let bent = |x: f64| {
        curve.points.windows(2).enumerate().any(|(index, pair)| {
            pair[0].x < x
                && x < pair[1].x
                && !matches!(curve.ease(index), p::Ease::Linear | p::Ease::Hold)
        })
    };
    let mut xs: Vec<f64> = curve.points.iter().map(|point| point.x).collect();
    xs.extend([0., 1.]);
    let steps = (frame.width / 3.).clamp(8., 256.) as usize;
    xs.extend(
        (1..steps)
            .map(|i| i as f64 / steps as f64)
            .filter(|x| bent(*x)),
    );
    xs.retain(|x| (0. ..=1.).contains(x));
    xs.sort_by(f64::total_cmp);
    xs.dedup_by(|a, b| (*a - *b).abs() <= EPSILON);
    let mut line = Vec::with_capacity(xs.len() * 2);
    for x in xs {
        let before = curve.sample((x - 1e-7).max(0.));
        let after = curve.sample(x);
        line.push([frame.x(x), frame.y(before)]);
        if (after - before).abs() > EPSILON {
            line.push([frame.x(x), frame.y(after)]);
        }
    }
    line
}

/// A segment's node is placed a fifth of the way along it, clear of the
/// handles. In the same coordinates as `box_`.
pub(crate) fn nodes(box_: [f32; 4], clip: &Clip) -> Vec<El> {
    let Some(alpha) = alpha(clip) else {
        return Vec::new();
    };
    let frame = Frame::of(box_);
    if !frame.editable() {
        return Vec::new();
    }
    let node = |part: Part, [x, y]: [f32; 2]| {
        paint_node(
            Role::Slider,
            format!("{} {}", clip.label, part.label()),
            [x - GRAB / 2., y - GRAB / 2., GRAB, GRAB],
            NodeFlags::default(),
        )
    };
    let mut nodes = Vec::new();
    if let Alpha::Fades(fades) = alpha {
        for (part, centre) in handles(frame, fades) {
            nodes.push(node(part, centre));
        }
    }
    let curve = alpha.curve();
    for (index, pair) in curve.points.windows(2).enumerate() {
        let at = pair[0].x + (pair[1].x - pair[0].x) * 0.2;
        nodes.push(node(
            Part::Segment(index),
            [frame.x(at), frame.y(curve.sample(at))],
        ));
    }
    nodes
}

impl Editor {
    /// `at` is in canvas points.
    fn alpha_under(&self, at: [f32; 2]) -> Option<(&Clip, [f32; 4], Grab)> {
        let (layout, view) = (self.layout(), self.view);
        let row = layout.row_at(at[1])?;
        self.clips
            .iter()
            .filter(|clip| clip.row == row)
            .find_map(|clip| {
                let box_ = clip_box(view, layout, clip);
                hit(box_, clip, at).map(|grab| (clip, box_, grab))
            })
    }

    pub(crate) fn hover_alpha(&mut self, at: [f32; 2]) -> bool {
        let over = self.alpha_under(at).map(|(_, _, grab)| grab.part);
        let changed = over != self.alpha_hover;
        self.alpha_hover = over;
        changed
    }

    pub(crate) fn press_alpha(&mut self, at: [f32; 2]) -> bool {
        let Some((clip, box_, grab)) = self.alpha_under(at) else {
            return false;
        };
        let (id, row, start, end) = (clip.id.clone(), clip.row, clip.start, clip.end);
        let travel = travel(box_);
        self.selected = vec![id.clone()];
        self.cursor = Some(Span {
            row,
            row_end: None,
            start,
            end: Some(end),
            audio: false,
        });
        // The point an undo comes back to; dropped on release if nothing
        // changed.
        self.checkpoint();
        self.gesture = Some(Gesture::Alpha {
            clip: id,
            grab,
            origin: at,
            travel,
        });
        true
    }

    /// Measured from the press, not from the canvas: selecting the clip opens
    /// the sheet, and that can move the canvas under the pointer.
    pub(crate) fn drag_alpha(&mut self, gesture: &Gesture, at: [f32; 2]) {
        let Gesture::Alpha {
            clip,
            grab,
            origin,
            travel,
        } = gesture
        else {
            return;
        };
        let Some(span) = self
            .clips
            .iter()
            .find(|held| &held.id == clip)
            .map(|held| (held.start, held.end))
        else {
            return;
        };
        let zoom = self.view.zoom;
        let fades = grab.fades.unwrap_or(Fades::flat(1.));
        let grabbed = match grab.part {
            Part::FadeOut => span.1 - fades.fade_out * (span.1 - span.0),
            _ => span.0 + fades.fade_in * (span.1 - span.0),
        };
        let time = grabbed + f64::from((at[0] - origin[0]) / zoom);
        let mut time = snap(self.beats.as_deref(), time, zoom, SNAP_CAPTURE_DRAG);
        // A fade pulled back to its own edge is gone, whatever the grid says.
        for edge in [span.0, span.1] {
            if ((time - edge) * f64::from(zoom)).abs() < f64::from(SNAP_CAPTURE_DRAG) {
                time = edge;
            }
        }
        let rise = origin[1] - at[1];
        let value = moved(grab, span, time, rise, *travel);
        let mut clips = self.clips.to_vec();
        if store(&mut clips, clip, &value) {
            self.replace_clips(clips);
        }
    }

    pub(crate) fn crossfade(&mut self, initial: &[Initial]) -> Vec<ClipId> {
        let mut clips = self.clips.to_vec();
        let mut touched: Vec<ClipId> = Vec::new();
        for held in initial {
            let Some(moved) = self.clips.iter().find(|clip| clip.id == held.id) else {
                continue;
            };
            for other in self.clips.iter() {
                if other.z != moved.z || initial.iter().any(|was| was.id == other.id) {
                    continue;
                }
                if held.start < other.end && other.start < held.end {
                    continue;
                }
                let (left, right) = if other.start < moved.start {
                    (other, moved)
                } else {
                    (moved, other)
                };
                if crossfade(&mut clips, &left.id, &right.id) {
                    for id in [&left.id, &right.id] {
                        if !touched.contains(id) {
                            touched.push(id.clone());
                        }
                    }
                }
            }
        }
        if !touched.is_empty() {
            self.replace_clips(clips);
        }
        touched
    }
}

#[cfg(test)]
mod tests {
    use super::{Alpha, Fades, Frame, Level, Part, alpha_of, dragged, lift, outline, write};
    use luma_patterns as p;
    use p::clip_graph::{ClipGraph, Kind, Node};

    fn curve(value: Level) -> p::Envelope {
        match value {
            Level::Curve(curve) => curve,
            other => panic!("expected a curve, got {other:?}"),
        }
    }

    fn numbers(points: &[[f64; 2]], eases: &[p::Ease]) -> p::Envelope {
        p::Envelope::eased(points.to_vec(), eases)
    }

    #[test]
    fn no_fade_is_a_plain_value() {
        assert_eq!(Fades::flat(0.7).value(), Level::Flat(0.7));
    }

    #[test]
    fn a_fade_in_rises_holds_and_reads_back() {
        let fades = Fades::flat(0.8).with_fade_in(0.25);
        let curve = curve(fades.value());
        assert_eq!(curve, numbers(&[[0., 0.], [0.25, 0.8], [1., 0.8]], &[]));
        assert_eq!(Fades::of_curve(&curve), Some(fades));
    }

    fn same(a: Fades, b: Fades) -> bool {
        let near = |x: f64, y: f64| (x - y).abs() < 1e-9;
        let bend = |a: p::Ease, b: p::Ease| match (a.handles(), b.handles()) {
            (Some(a), Some(b)) => a.iter().zip(b).all(|(x, y)| near(*x, y)),
            _ => a == b,
        };
        near(a.level, b.level)
            && near(a.fade_in, b.fade_in)
            && near(a.fade_out, b.fade_out)
            && bend(a.bend_in, b.bend_in)
            && bend(a.bend_out, b.bend_out)
    }

    #[test]
    fn both_fades_with_bends_round_trip() {
        let fades = Fades {
            bend_in: p::Ease::EaseInOut,
            ..Fades::flat(1.).with_fade_in(0.2).with_fade_out(0.3)
        };
        let curve = curve(fades.value());
        assert_eq!(curve.points.len(), 4);
        assert_eq!(curve.ease(0), p::Ease::EaseInOut);
        assert_eq!(
            [curve.ease(1), curve.ease(2)],
            [p::Ease::Linear, p::Ease::Linear]
        );
        assert!((curve.sample(0.1) - 0.5).abs() < 1e-9);
        assert!((curve.sample(0.85) - 0.5).abs() < 1e-9);
        let back = Fades::of_curve(&curve).unwrap();
        assert!(same(back, fades), "{back:?}");
    }

    #[test]
    fn the_outline_draws_the_curve_with_its_corners() {
        let fades = Fades::flat(0.8).with_fade_in(0.25);
        let frame = Frame::of([10., 20., 400., 60.]);
        let line = outline(frame, &Alpha::Fades(fades));
        let at = |x: f64, value: f64| [frame.x(x), frame.y(value)];
        assert_eq!(line.first(), Some(&at(0., 0.)));
        let [cx, cy] = at(0.25, 0.8);
        assert!(
            line.iter()
                .any(|[x, y]| (x - cx).abs() < 1e-3 && (y - cy).abs() < 1e-3),
            "the fade's corner: {line:?}"
        );
        assert_eq!(line.last(), Some(&at(1., 0.8)));
        let curve = curve(fades.value());
        for [x, y] in line {
            let progress = f64::from((x - frame.left) / frame.width);
            assert!(
                (y - frame.y(curve.sample(progress))).abs() < 1e-3,
                "{x} {y}"
            );
        }
    }

    #[test]
    fn fades_never_overlap() {
        let fades = Fades::flat(1.).with_fade_in(0.7).with_fade_out(0.6);
        assert!((fades.fade_out - 0.3).abs() < 1e-12);
        assert_eq!(curve(fades.value()).points.len(), 3);
    }

    #[test]
    fn shipped_ramps_and_swells_are_fades() {
        let ramp = numbers(&[[0., 0.], [1., 1.]], &[]);
        let fades = Fades::of_curve(&ramp).unwrap();
        assert_eq!((fades.fade_in, fades.fade_out, fades.level), (1., 0., 1.));
        let swell = p::presets().curve("Swell").unwrap();
        let fades = Fades::of_curve(swell).unwrap();
        assert_eq!((fades.fade_in, fades.fade_out), (0.5, 0.5));
        assert!(same(fades, Fades::of_curve(&curve(fades.value())).unwrap()));
        let back = curve(fades.value());
        for i in 0..=20 {
            let x = f64::from(i) / 20.;
            assert!((back.sample(x) - swell.sample(x)).abs() < 1e-9, "{x}");
        }
    }

    #[test]
    fn other_curves_are_custom() {
        for curve in [
            numbers(&[[0., 0.2], [0.5, 0.9], [1., 0.2]], &[]),
            numbers(&[[0., 0.], [0.5, 1.], [1., 0.]], &[p::Ease::Hold; 2]),
            numbers(&[[0., 1.], [0.4, 0.5], [1., 0.5]], &[]),
        ] {
            assert_eq!(Fades::of_curve(&curve), None, "{curve:?}");
        }
    }

    #[test]
    fn dragging_the_handles() {
        let flat = Fades::flat(1.);
        let span = (10., 14.);
        let fade_in = dragged(Part::FadeIn, flat, span, 11., 0.);
        assert!((fade_in.fade_in - 0.25).abs() < 1e-12);
        let fade_out = dragged(Part::FadeOut, fade_in, span, 12., 0.);
        assert!((fade_out.fade_out - 0.5).abs() < 1e-12);
        assert!((dragged(Part::FadeIn, fade_out, span, 13.9, 0.).fade_in - 0.5).abs() < 1e-12);
        assert_eq!(dragged(Part::FadeIn, fade_in, span, 9., 0.).fade_in, 0.);
        assert_eq!(
            dragged(Part::FadeIn, fade_in, span, 10., 0.).value(),
            Level::Flat(1.)
        );
        let middle = |fades: Fades| curve(fades.value()).sample(fades.fade_in / 2.);
        let bent = dragged(Part::BendIn, fade_in, span, 0., 0.1);
        assert!(
            (middle(bent) - (middle(fade_in) + 0.1)).abs() < 1e-3,
            "{}",
            middle(bent)
        );
        assert!(matches!(curve(bent.value()).ease(0), p::Ease::Bezier(_)));
        assert!(same(Fades::of_curve(&curve(bent.value())).unwrap(), bent));
        let sagging = dragged(Part::BendIn, bent, span, 0., -0.2);
        assert!(middle(sagging) < middle(fade_in));
        let straight = dragged(Part::BendIn, bent, span, 0., -0.1);
        assert_eq!(curve(straight.value()).ease(0), p::Ease::Linear);
        let hard = dragged(Part::BendIn, fade_in, span, 0., 5.);
        assert!(curve(hard.value()).validate().is_ok());
        assert_eq!(
            curve(hard.value()).ease(0).handles().map(|h| [h[1], h[3]]),
            Some([1., 1.])
        );
        let fade_out = dragged(Part::FadeOut, flat, span, 13., 0.);
        let end = |fades: Fades| curve(fades.value()).sample(1. - fades.fade_out / 2.);
        let lifted = dragged(Part::BendOut, fade_out, span, 0., 0.1);
        assert!(
            (end(lifted) - (end(fade_out) + 0.1)).abs() < 1e-3,
            "{}",
            end(lifted)
        );
    }

    #[test]
    fn lifting_a_segment_moves_both_its_points() {
        let flat = numbers(&[[0., 1.], [1., 1.]], &[]);
        assert_eq!(lift(&flat, 0, -0.25), Level::Flat(0.75));
        assert_eq!(lift(&flat, 0, -2.), Level::Flat(0.));
        let fade = curve(Fades::flat(1.).with_fade_in(0.25).value());
        let lowered = Fades::flat(0.5).with_fade_in(0.25).value();
        assert_eq!(lift(&fade, 1, -0.5), lowered);
        let bent = Fades {
            bend_in: p::Ease::EaseInOut,
            ..Fades::flat(1.).with_fade_in(0.25)
        };
        let lowered_bent = lift(&curve(bent.value()), 1, -0.5);
        let back = Fades::of_curve(&curve(lowered_bent)).unwrap();
        assert!(same(back, Fades { level: 0.5, ..bent }), "{back:?}");
        assert_eq!(
            lift(&curve(lowered), 0, 0.75),
            Level::Curve(numbers(&[[0., 0.75], [0.25, 1.], [1., 0.5]], &[]))
        );
    }

    #[test]
    fn an_alpha_over_events_or_a_shifted_time_has_no_one_line() {
        let mut graph = ClipGraph::new([("color1".to_owned(), Node::new(Kind::Color))]);
        write(&mut graph, &Fades::flat(1.).with_fade_in(0.25).value());
        assert!(alpha_of(&graph).is_some());
        let time = graph
            .nodes
            .iter()
            .find(|(_, node)| node.kind == Kind::Time)
            .map(|(id, _)| id.clone())
            .unwrap();
        for (name, value) in [
            ("every", 1.),
            ("duration", 2.),
            ("delay", 0.5),
            ("phase", 90.),
        ] {
            let mut moved = graph.clone();
            let node = moved.nodes.get_mut(&time).unwrap();
            node.inputs
                .insert(name.into(), p::clip_graph::Input::Number(value));
            assert!(alpha_of(&moved).is_none(), "a time with {name} has a line");
        }
    }

    #[test]
    fn muting_and_restoring_opacity_preserves_the_fade_handles() {
        let mut graph = ClipGraph::new([("color1".to_owned(), Node::new(Kind::Color))]);
        let f = Fades::flat(0.8).with_fade_in(0.25).with_fade_out(0.125);
        for level in [0.8, 0., 0.7] {
            super::write_fades(&mut graph, Fades { level, ..f });
            graph.check().unwrap();
            let Some(Alpha::Fades(back)) = alpha_of(&graph) else {
                panic!()
            };
            assert_eq!(back, Fades { level, ..f });
        }
    }

    #[test]
    fn a_fade_is_stored_as_a_curve_over_the_clip_and_a_level_takes_it_back() {
        let mut graph = ClipGraph::new([("color1".to_owned(), Node::new(Kind::Color))]);
        let fades = Fades::flat(0.8).with_fade_in(0.25);
        write(&mut graph, &fades.value());
        assert!(graph.check().is_ok(), "{:?}", graph.check());
        assert_eq!(graph.nodes.len(), 3);
        match alpha_of(&graph) {
            Some(Alpha::Fades(back)) => assert_eq!(back, fades),
            _ => panic!("the fade does not read back"),
        }
        write(&mut graph, &fades.with_fade_out(0.25).value());
        assert_eq!(graph.nodes.len(), 3);
        write(&mut graph, &Level::Flat(0.5));
        assert_eq!(graph.nodes.len(), 1);
        assert!(matches!(alpha_of(&graph), Some(Alpha::Fades(f)) if f == Fades::flat(0.5)));
    }
}
