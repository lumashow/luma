//! The scan plan: one projector's elements become one point stream.
//!
//! A beam is the scanner dwelling on one direction; a line, ring or polygon
//! is the scanner moving with the light on. Between them, and over an
//! element's dark stretches, the light is off while the mirrors jump. The
//! frame aims for [`FRAME_RATE`] scans a second: the points the jumps and
//! the lit strokes need come first, and what is left of the budget is
//! shared out as dwell on the beams. A frame with more to draw than the
//! budget runs long, and so refreshes slower, as a real projector would;
//! [`LaserFrame::scans`] says how slow.
//!
//! Brightness is power times time: a projector that splits a frame over
//! sixteen beams gives each a sixteenth of the time, and so a sixteenth of
//! the light. Nothing here hides that.
//!
//! How far the mirrors may move between two points comes from the
//! projector: a scanner run at its rated points a second follows the same
//! angle per point whatever that rating is, so the steps are in degrees and
//! a wider scan takes more points to cross.
use super::{Projector, Settings, Window};
use crate::models::universe::UniverseState;
use luma_patterns::laser::{Draw, Layer};
use serde::{Deserialize, Serialize};

/// Scans a second a frame aims for.
pub const FRAME_RATE: u32 = 30;
/// Scans a second below which a scan visibly flickers.
pub const FLICKER_RATE: f64 = 25.;
/// The longest mirror move between two points with the light off, in
/// optical degrees.
const BLANK_STEP: f64 = 2.4;
/// The longest move between two points of a lit stroke, in optical degrees:
/// short enough that the mirrors follow it rather than cut its corners.
const LINE_STEP: f64 = 0.6;
/// Points spent still at either end of a jump, so the mirrors settle before
/// the light turns on and do not trail it when it turns off: about two of
/// the mirrors' time constants at their rated speed.
const SETTLE: usize = 8;
/// How many pieces a stretch of an element is cut into to measure how long
/// it is in the projector's view, before it is drawn in line steps.
const MEASURE: usize = 16;
/// The fewest and most points a beam dwells for.
const DWELL: [usize; 2] = [4, 80];

/// How a projector's scanner is paced, in galvo units and points.
#[derive(Clone, Copy, Debug)]
struct Pace {
    /// The longest lit move between two points. Also how far inside a
    /// limit's edge lit points stay: the mirrors overshoot a fast move by
    /// about this much.
    line: f64,
    /// The longest dark move between two points.
    blank: f64,
    /// The points of one scan at [`FRAME_RATE`].
    budget: usize,
}

/// The longest dark move between two points of `settings`' scanner, in
/// galvo units.
pub fn blank_step(settings: &Settings) -> f64 {
    BLANK_STEP / settings.reach()
}

impl Pace {
    fn of(settings: &Settings) -> Self {
        Pace {
            line: LINE_STEP / settings.reach(),
            blank: blank_step(settings),
            budget: (settings.rate() / FRAME_RATE) as usize,
        }
    }
}

/// One point of a projector's stream: where its mirrors point, galvo
/// coordinates −1 to 1 across and up its scan, and how hard each diode is
/// driven, 0 to 1 ([`Settings::drive`]). Black is the light off.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LaserPoint {
    pub x: f32,
    pub y: f32,
    pub rgb: [f32; 3],
}

impl LaserPoint {
    pub fn is_lit(&self) -> bool {
        self.rgb.iter().any(|c| *c > 0.)
    }
}

/// One projector's scan, played on repeat at `rate` points a second until
/// the next frame replaces it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LaserFrame {
    pub projector: String,
    pub rate: u32,
    pub points: Vec<LaserPoint>,
}

impl LaserFrame {
    /// How many times a second the scan repeats. Below [`FLICKER_RATE`] it
    /// has more to draw than the scanner can keep steady.
    pub fn scans(&self) -> f64 {
        f64::from(self.rate) / self.points.len().max(1) as f64
    }
}

type Point = ([f64; 2], [f64; 3]);

/// What the scanner draws with the light on, between jumps in black.
#[derive(Clone, Debug)]
enum Stroke {
    /// A beam: one direction, dwelt on.
    Dot(Point),
    /// A lit run of an element, each point at most about a line step from
    /// the last.
    Line(Vec<Point>),
}

impl Stroke {
    fn first(&self) -> [f64; 2] {
        match self {
            Stroke::Dot((at, _)) => *at,
            Stroke::Line(points) => points[0].0,
        }
    }
    fn last(&self) -> [f64; 2] {
        match self {
            Stroke::Dot((at, _)) => *at,
            Stroke::Line(points) => points[points.len() - 1].0,
        }
    }
    fn reversed(mut self) -> Self {
        if let Stroke::Line(points) = &mut self {
            points.reverse();
        }
        self
    }
}

fn lit(rgb: [f64; 3]) -> bool {
    rgb.iter().any(|c| *c > 0.)
}

pub(super) fn frame(
    window: Window,
    projector: &Projector,
    state: &UniverseState,
    clock_s: f64,
) -> Option<LaserFrame> {
    if projector.rides {
        return None;
    }
    let gate = strobe_gate(projector, state, clock_s);
    if gate <= 0. {
        return None;
    }
    let pace = Pace::of(&projector.settings);
    let mut layers: Vec<&Layer> = state
        .lasers
        .iter()
        .filter(|layer| layer.projector == projector.id && layer.intensity > 0.)
        .collect();
    layers.sort_by_key(|layer| layer.layer);
    let strokes: Vec<Stroke> = layers
        .into_iter()
        .flat_map(|layer| strokes(window, projector, pace, layer, gate))
        .collect();
    if strokes.is_empty() {
        return None;
    }
    let points = plan(&route(strokes), pace)
        .into_iter()
        .map(|(at, rgb)| {
            let inside = projector
                .limit
                .as_deref()
                .is_none_or(|limit| inside(limit, at, pace.line));
            LaserPoint {
                x: at[0] as f32,
                y: at[1] as f32,
                rgb: if inside {
                    rgb.map(|c| c as f32)
                } else {
                    [0.; 3]
                },
            }
        })
        .collect();
    Some(LaserFrame {
        projector: projector.id.clone(),
        rate: projector.settings.rate(),
        points,
    })
}

/// Strobe gate for a projector on the process strobe clock. A projector with no
/// strobe clip on it stays steady (`1.0`).
fn strobe_gate(projector: &Projector, state: &UniverseState, clock_s: f64) -> f64 {
    let strobe = state
        .primitives
        .get(&format!("{}:0", projector.id))
        .or_else(|| state.primitives.get(&projector.id))
        .map_or(0.0, |p| p.strobe);
    if strobe <= 0.0 {
        return 1.0;
    }
    f64::from(luma_scene::strobe::gain(
        strobe,
        luma_scene::strobe::Slice {
            open: clock_s,
            length: 0.0,
        },
    ))
}

/// `strokes` in the order that keeps the jumps between them short: from the
/// first, always on to whichever is nearest, a line from whichever end is.
/// The first stays first, so the scan starts in the same place from one
/// frame to the next.
fn route(strokes: Vec<Stroke>) -> Vec<Stroke> {
    let mut left = strokes.into_iter();
    let mut route: Vec<Stroke> = left.next().into_iter().collect();
    let mut left: Vec<Stroke> = left.collect();
    while !left.is_empty() {
        let at = route[route.len() - 1].last();
        let (next, backward) = left
            .iter()
            .enumerate()
            .flat_map(|(i, stroke)| {
                [
                    (i, false, distance(at, stroke.first())),
                    (i, true, distance(at, stroke.last())),
                ]
            })
            .min_by(|a, b| a.2.total_cmp(&b.2))
            .map(|(i, backward, _)| (i, backward))
            .expect("a stroke left");
        // Not `swap_remove`: strokes as near as each other keep their order.
        let stroke = left.remove(next);
        route.push(if backward { stroke.reversed() } else { stroke });
    }
    route
}

/// What `layer` draws on `projector`: individual beams it can reach and that
/// are lit, or the lit runs along a polyline or closed loop. A stretch the
/// scanner cannot reach or that is black is left out, and the scan jumps over
/// it in black.
fn strokes(
    window: Window,
    projector: &Projector,
    pace: Pace,
    layer: &Layer,
    gate: f64,
) -> Vec<Stroke> {
    let scale = layer.intensity * gate;
    let project = |at: [f64; 2], rgb: [f64; 3]| -> Option<Point> {
        Some((
            projector.galvo(window.direction(at[0], at[1]))?,
            projector.settings.drive(rgb.map(|c| c * scale)),
        ))
    };
    let n = layer.points.len();
    if n == 0 {
        return Vec::new();
    }
    if layer.draw == Draw::Beams || n == 1 {
        return layer
            .points
            .iter()
            .filter_map(|pt| project(pt.at, pt.rgb).filter(|(_, rgb)| lit(*rgb)))
            .map(Stroke::Dot)
            .collect();
    }
    let closed = layer.draw == Draw::Loop;
    let segs = if closed { n } else { n - 1 };
    let measure = if segs <= 4 { MEASURE } else { 4 };
    let mut runs: Vec<Vec<Point>> = Vec::new();
    let mut open = false;
    let mut push_sample = |sample: Option<Point>| match sample.filter(|(_, rgb)| lit(*rgb)) {
        Some(point) if open => {
            let run = runs.last_mut().expect("an open run");
            let same = run
                .last()
                .is_some_and(|prev| distance(prev.0, point.0) < 1e-9);
            if !same {
                run.push(point);
            }
        }
        Some(point) => {
            runs.push(vec![point]);
            open = true;
        }
        None => open = false,
    };
    let lerp3 = |a: [f64; 3], b: [f64; 3], t: f64| -> [f64; 3] {
        [
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
        ]
    };
    for s in 0..segs {
        let a = layer.points[s];
        let b = layer.points[(s + 1) % n];
        let at_t = |t: f64| project(lerp2(a.at, b.at, t), lerp3(a.rgb, b.rgb, t));
        let length: f64 = (0..measure)
            .filter_map(|k| {
                let t0 = k as f64 / measure as f64;
                let t1 = (k + 1) as f64 / measure as f64;
                Some(distance(at_t(t0)?.0, at_t(t1)?.0))
            })
            .sum();
        let steps_count = ((length / pace.line).ceil() as usize).max(1);
        if s == 0 {
            push_sample(at_t(0.));
        }
        for k in 1..=steps_count {
            let t = k as f64 / steps_count as f64;
            // Avoid duplicating the start point on the closing vertex of a loop
            // if the seam stays open; we still close the stroke right up to it.
            push_sample(at_t(t));
        }
    }
    // A closed loop lit across its seam is one run.
    if closed
        && open
        && runs.len() > 1
        && project(layer.points[0].at, layer.points[0].rgb).is_some_and(|(_, rgb)| lit(rgb))
    {
        let mut last = runs.pop().expect("runs");
        if last
            .last()
            .zip(runs[0].first())
            .is_some_and(|(a, b)| distance(a.0, b.0) < 1e-9)
        {
            last.pop();
        }
        runs[0].splice(0..0, last);
    }
    runs.into_iter().map(Stroke::Line).collect()
}

fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn lerp2(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// Points along a move from `from` to `to`, `from` excluded and `to`
/// included, at most `step` apart.
fn steps(from: [f64; 2], to: [f64; 2], step: f64) -> impl Iterator<Item = [f64; 2]> {
    let n = (distance(from, to) / step).ceil().max(1.) as usize;
    (1..=n).map(move |i| lerp2(from, to, i as f64 / n as f64))
}

/// The stream for `strokes`: a jump in black to each, settled at both
/// ends, each beam dwelt on, each line drawn point by point, and a jump
/// back to the start so the scan repeats seamlessly.
fn plan(strokes: &[Stroke], pace: Pace) -> Vec<Point> {
    let black = [0.; 3];
    let start = strokes[0].first();
    // What the jumps and lines cost, so the rest of the budget can go to
    // dwell.
    let mut fixed = 0;
    let mut at = start;
    for stroke in strokes {
        fixed += steps(at, stroke.first(), pace.blank).count() + 2 * SETTLE;
        if let Stroke::Line(points) = stroke {
            fixed += points.len();
        }
        at = stroke.last();
    }
    fixed += steps(at, start, pace.blank).count();
    let dots = strokes
        .iter()
        .filter(|stroke| matches!(stroke, Stroke::Dot(_)))
        .count();
    let dwell = ((pace.budget.saturating_sub(fixed) as f64 / dots.max(1) as f64).round() as usize)
        .clamp(DWELL[0], DWELL[1]);

    let mut out = Vec::new();
    let mut at = start;
    for stroke in strokes {
        // Jump in black and settle.
        out.extend(steps(at, stroke.first(), pace.blank).map(|p| (p, black)));
        out.extend(std::iter::repeat_n((stroke.first(), black), SETTLE));
        match stroke {
            Stroke::Dot(point) => out.extend(std::iter::repeat_n(*point, dwell)),
            Stroke::Line(points) => out.extend(points.iter().copied()),
        }
        at = stroke.last();
        out.extend(std::iter::repeat_n((at, black), SETTLE));
    }
    out.extend(steps(at, start, pace.blank).map(|p| (p, black)));
    out
}

fn inside(polygon: &[[f64; 2]], p: [f64; 2], margin: f64) -> bool {
    let mut crossings = false;
    let mut nearest = f64::INFINITY;
    for i in 0..polygon.len() {
        let (a, b) = (polygon[i], polygon[(i + 1) % polygon.len()]);
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let x = a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
            if p[0] < x {
                crossings = !crossings;
            }
        }
        let edge = [b[0] - a[0], b[1] - a[1]];
        let length = edge[0] * edge[0] + edge[1] * edge[1];
        let t = if length > 0. {
            (((p[0] - a[0]) * edge[0] + (p[1] - a[1]) * edge[1]) / length).clamp(0., 1.)
        } else {
            0.
        };
        nearest = nearest.min(distance(p, lerp2(a, b, t)));
    }
    crossings && nearest >= margin
}

#[cfg(test)]
mod tests {
    use super::super::tests::facing_house;
    use super::super::{Key, LaserRig};
    use super::*;
    use luma_patterns::laser::Point as LayerPoint;

    fn beams_layer(layer: u32, xs: &[f64]) -> Layer {
        Layer {
            projector: "p".into(),
            layer,
            draw: Draw::Beams,
            points: xs
                .iter()
                .map(|&x| LayerPoint {
                    at: [x, 0.],
                    rgb: [1.; 3],
                })
                .collect(),
            intensity: 1.,
        }
    }

    fn beam(layer: u32, x: f64) -> Layer {
        beams_layer(layer, &[x])
    }

    fn line_layer(layer: u32, points: Vec<LayerPoint>) -> Layer {
        Layer {
            projector: "p".into(),
            layer,
            draw: Draw::Line,
            points,
            intensity: 1.,
        }
    }

    fn ring_layer(layer: u32, count: usize, radius: f64) -> Layer {
        Layer {
            projector: "p".into(),
            layer,
            draw: Draw::Loop,
            points: (0..count)
                .map(|i| {
                    let a = std::f64::consts::TAU * i as f64 / count as f64;
                    LayerPoint {
                        at: [a.cos() * radius, a.sin() * radius],
                        rgb: [1.; 3],
                    }
                })
                .collect(),
            intensity: 1.,
        }
    }

    fn rig() -> LaserRig {
        LaserRig {
            projectors: vec![facing_house("p", 0.)],
            window: Some(Window {
                turn: [-20., 20.],
                tilt: [0., 20.],
            }),
            shared: Settings::default(),
        }
    }

    fn solve(lasers: Vec<Layer>) -> LaserFrame {
        let state = UniverseState {
            lasers,
            ..UniverseState::default()
        };
        rig().solve_at(&state, 0.0).pop().expect("a frame")
    }

    fn lit(frame: &LaserFrame) -> Vec<LaserPoint> {
        frame
            .points
            .iter()
            .copied()
            .filter(LaserPoint::is_lit)
            .collect()
    }

    fn spots(points: &[LaserPoint]) -> std::collections::BTreeSet<(i32, i32)> {
        points
            .iter()
            .map(|p| ((p.x * 1e4) as i32, (p.y * 1e4) as i32))
            .collect()
    }

    #[test]
    fn nothing_to_draw_no_frame() {
        assert!(rig().solve(&UniverseState::default()).is_empty());
    }

    /// Beams light only their own spots; every move between them is dark.
    #[test]
    fn beams_dwell_and_jump_in_black() {
        let frame = solve(vec![beams_layer(0, &[0., 1. / 3., 2. / 3., 1.])]);
        assert_eq!(spots(&lit(&frame)).len(), 4);
        for pair in frame.points.windows(2) {
            if pair[0].is_lit() && pair[1].is_lit() {
                assert_eq!((pair[0].x, pair[0].y), (pair[1].x, pair[1].y));
            }
        }
    }

    /// A line is a sweep at an even pace: many lit places, each move short,
    /// and the mirrors never stop on the way.
    #[test]
    fn a_line_sweeps_without_stopping() {
        let frame = solve(vec![line_layer(
            0,
            vec![
                LayerPoint {
                    at: [-0.5, 0.],
                    rgb: [1.; 3],
                },
                LayerPoint {
                    at: [0.5, 0.],
                    rgb: [1.; 3],
                },
            ],
        )]);
        let points = lit(&frame);
        assert!(spots(&points).len() > 20, "{}", points.len());
        for pair in points.windows(2) {
            assert_ne!((pair[0].x, pair[0].y), (pair[1].x, pair[1].y));
            let step = (pair[0].x - pair[1].x).hypot(pair[0].y - pair[1].y);
            assert!(f64::from(step) < LINE_STEP / 30. * 1.5, "{step}");
        }
    }

    /// A ring lit all round is one closed stroke: it ends where it began,
    /// with no jump in black across its seam.
    #[test]
    fn a_ring_is_drawn_round_once() {
        let frame = solve(vec![ring_layer(0, 16, 0.5)]);
        let first = frame.points.iter().position(LaserPoint::is_lit).unwrap();
        let last = frame.points.iter().rposition(LaserPoint::is_lit).unwrap();
        assert!(frame.points[first..=last].iter().all(LaserPoint::is_lit));
        let (a, b) = (frame.points[first], frame.points[last]);
        assert!((a.x - b.x).hypot(a.y - b.y) < 0.03, "{a:?} {b:?}");
    }

    /// Colour dark along part of a line is blanked: the scan jumps over the
    /// dark stretch in black rather than drawing it, so it takes fewer
    /// points than the same line lit all the way.
    #[test]
    fn a_dark_stretch_is_jumped_in_black() {
        let whole_pts = |levels: [f64; 6]| -> Vec<LayerPoint> {
            levels
                .into_iter()
                .enumerate()
                .map(|(i, level)| LayerPoint {
                    at: [-0.5 + i as f64 / 5., 0.],
                    rgb: [level; 3],
                })
                .collect()
        };
        let whole = solve(vec![line_layer(0, whole_pts([1.; 6]))]);
        let dashes = solve(vec![line_layer(0, whole_pts([1., 1., 0., 0., 1., 1.]))]);
        assert!(lit(&dashes).len() < lit(&whole).len());
        // Two dashes: the light goes off and on again once in the middle.
        let switches = dashes
            .points
            .windows(2)
            .filter(|pair| pair[0].is_lit() != pair[1].is_lit())
            .count();
        assert_eq!(switches, 4, "{dashes:?}");
    }

    /// Each point's colour is its own: a red beam beside a blue one.
    #[test]
    fn each_element_has_its_own_colour() {
        let layer = Layer {
            projector: "p".into(),
            layer: 0,
            draw: Draw::Beams,
            points: vec![
                LayerPoint {
                    at: [-0.5, 0.],
                    rgb: [1., 0., 0.],
                },
                LayerPoint {
                    at: [0.5, 0.],
                    rgb: [0., 0., 1.],
                },
            ],
            intensity: 1.,
        };
        // Which diode each spot drives hardest, left to right.
        let mut spots = lit(&solve(vec![layer]));
        spots.sort_by(|a, b| a.x.total_cmp(&b.x));
        let hardest = |p: &LaserPoint| (0..3).max_by(|a, b| p.rgb[*a].total_cmp(&p.rgb[*b]));
        assert_eq!(hardest(&spots[0]), Some(0), "{:?}", spots[0]);
        assert_eq!(hardest(&spots[spots.len() - 1]), Some(2));
    }

    /// Splitting the frame over more beams gives each less time: the
    /// projector's light is shared, not multiplied.
    #[test]
    fn more_beams_share_the_frame() {
        let dwell = |n: usize| {
            let xs: Vec<f64> = (0..n).map(|i| i as f64 / n as f64 - 0.5).collect();
            let frame = solve(vec![beams_layer(0, &xs)]);
            lit(&frame).len() as f64 / frame.points.len() as f64 / n as f64
        };
        assert!(dwell(2) > dwell(12));
    }

    #[test]
    fn the_scan_returns_to_its_start() {
        let frame = solve(vec![beams_layer(0, &[-0.5, 0.5])]);
        let (first, last) = (frame.points[0], frame.points[frame.points.len() - 1]);
        assert!(!last.is_lit());
        assert!((first.x - last.x).abs() < 0.1, "{first:?} {last:?}");
    }

    /// A limit blanks the light outside it; the beam inside still shows.
    #[test]
    fn a_limit_blanks_outside_and_keeps_inside() {
        let mut rig = rig();
        rig.projectors[0].limit = Some(vec![[-1., -1.], [0., -1.], [0., 1.], [-1., 1.]]);
        let state = UniverseState {
            lasers: vec![beam(0, -0.5), beam(1, 0.5)],
            ..UniverseState::default()
        };
        let frame = rig.solve_at(&state, 0.0).pop().unwrap();
        assert!(lit(&frame).iter().all(|p| p.x < 0.), "{frame:?}");
        assert!(!lit(&frame).is_empty());
    }

    #[test]
    fn a_beam_outside_the_field_is_dropped() {
        let mut rig = rig();
        rig.window = Some(Window {
            turn: [-80., 80.],
            tilt: [0., 20.],
        });
        let state = UniverseState {
            lasers: vec![beams_layer(0, &[1., 0.])],
            ..UniverseState::default()
        };
        let frame = rig.solve_at(&state, 0.0).pop().unwrap();
        assert!(lit(&frame).iter().all(|p| p.x.abs() < 1e-6));
    }

    /// Beams from two clips that cross are visited by where they are, not
    /// clip by clip: the scan spends less of its frame jumping in black.
    #[test]
    fn strokes_are_visited_nearest_next() {
        let lasers: Vec<Layer> = [-0.9, 0.9, -0.8, 0.8, -0.7, 0.7]
            .into_iter()
            .enumerate()
            .map(|(i, x)| beam(i as u32, x))
            .collect();
        let frame = solve(lasers);
        let visited: Vec<f32> = lit(&frame)
            .chunk_by(|a, b| a.x == b.x)
            .map(|spot| spot[0].x)
            .collect();
        let crossings = visited
            .windows(2)
            .filter(|pair| pair[0].signum() != pair[1].signum())
            .count();
        assert_eq!(crossings, 1, "{visited:?}");
    }

    /// The plan is the projector's own: paced in degrees whatever its scan
    /// angle, at its scanner's points a second.
    #[test]
    fn the_plan_follows_the_scanner() {
        let line = |change: fn(&mut Settings)| {
            let mut rig = rig();
            change(&mut rig.projectors[0].settings);
            let state = UniverseState {
                lasers: vec![line_layer(
                    0,
                    vec![
                        LayerPoint {
                            at: [-0.5, 0.],
                            rgb: [1.; 3],
                        },
                        LayerPoint {
                            at: [0.5, 0.],
                            rgb: [1.; 3],
                        },
                    ],
                )],
                ..UniverseState::default()
            };
            rig.solve_at(&state, 0.0).pop().expect("a frame")
        };
        let reference = line(|_| {});
        // The line is as many degrees long through any scan, so it takes as
        // many points, further apart in a narrower scan's galvo units.
        let narrow = line(|settings| settings.set(Key::Angle, 45.));
        let (points, narrow_points) = (lit(&reference).len(), lit(&narrow).len());
        assert!(
            points.abs_diff(narrow_points) <= points / 10,
            "{points} {narrow_points}"
        );
        let width = |frame: &LaserFrame| {
            let xs = lit(frame).into_iter().map(|p| p.x);
            xs.clone().fold(f32::MIN, f32::max) - xs.fold(f32::MAX, f32::min)
        };
        assert!(width(&narrow) > 1.2 * width(&reference));
        // A faster scanner is sent more points a second, and repeats the
        // same picture more often.
        let fast = line(|settings| settings.set(Key::Speed, 60.));
        assert!(fast.rate > reference.rate && fast.scans() > reference.scans());
    }

    /// What the stream carries is drive levels: the power cap is in them.
    #[test]
    fn the_power_cap_reaches_the_stream() {
        let mut rig = rig();
        rig.projectors[0].settings.set(Key::Cap, 0.2);
        let state = UniverseState {
            lasers: vec![beam(0, 0.)],
            ..UniverseState::default()
        };
        let frame = rig.solve_at(&state, 0.0).pop().unwrap();
        let peak = lit(&frame).iter().flat_map(|p| p.rgb).fold(0f32, f32::max);
        assert!(peak > 0. && peak <= 0.2 + 1e-6, "{peak}");
    }

    /// A strobe clip on the projector gates its output on the process strobe clock.
    #[test]
    fn strobe_gates_a_projector_on_off_ticks() {
        let mut state = UniverseState {
            lasers: vec![beam(0, 0.)],
            ..UniverseState::default()
        };
        state.primitives.insert(
            "p:0".into(),
            crate::models::universe::PrimitiveState {
                strobe: 1.0, // 20 Hz -> 1 frame on, 1 frame off
                ..crate::eval::composite::nothing()
            },
        );
        let on = rig().solve_at(&state, 0.5 * luma_scene::strobe::FRAME_S);
        let off = rig().solve_at(&state, 1.5 * luma_scene::strobe::FRAME_S);
        assert_eq!(on.len(), 1);
        assert!(off.is_empty());
    }

    #[test]
    fn inside_honours_the_margin() {
        let square = [[-1., -1.], [1., -1.], [1., 1.], [-1., 1.]];
        assert!(inside(&square, [0., 0.], 0.1));
        assert!(!inside(&square, [0.95, 0.], 0.1));
        assert!(!inside(&square, [1.5, 0.], 0.));
    }
}
