//! The graph is the room as a projector looks out at it: across is the turn
//! from straight ahead into the house, up is the tilt from level.
//!
//! A window outside a projector's scan is light that projector cannot draw.

use luma_core::Luma;
use luma_core::library::Lasers;
use luma_lib::laser::Window;
use luma_ui::Borders as _;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, ladder, rpx};
use rune::{Cursor, Drag, El, Phase, Shape, Tx, canvas_with, el, text};

use crate::page::Patch;
use crate::page_mut;

/// In points: fills the 760px Output dialog's inner card width cleanly.
pub(super) const WIDTH: f32 = 692.0;
const HEIGHT: f32 = 240.0;
/// Degrees.
const TURN: [f64; 2] = [-90., 90.];
const TILT: [f64; 2] = [-30., 60.];
/// A grid line every this many degrees.
const GRID: f64 = 15.;
/// How near, in degrees, the window is drawn to a place worth landing on.
const SNAP: f64 = 2.5;
const HANDLE: f32 = 9.0;
const REACH: f32 = 15.0;
/// The narrowest and shortest a window is dragged to, degrees.
const LEAST: f64 = 2.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Grab {
    Move,
    /// −1 the lower edge of turn or tilt, 1 the upper, 0 neither.
    Edges {
        turn: i8,
        tilt: i8,
    },
    Draw,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Hold {
    grab: Grab,
    from: Window,
    /// Where on the graph the press was, degrees.
    press: [f64; 2],
}

/// A line the window has been drawn to, shown while it holds: a turn
/// (upright) or a tilt (level), degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Guide {
    upright: bool,
    at: f64,
}

fn angles([w, h]: [f32; 2], [x, y]: [f32; 2]) -> [f64; 2] {
    let (x, y) = (f64::from(x / w.max(1.0)), f64::from(y / h.max(1.0)));
    [
        TURN[0] + x * (TURN[1] - TURN[0]),
        TILT[1] - y * (TILT[1] - TILT[0]),
    ]
}

/// Each 0 to 1 from the graph's left and top.
#[allow(clippy::cast_possible_truncation)]
fn place([turn, tilt]: [f64; 2]) -> [f32; 2] {
    [
        ((turn - TURN[0]) / (TURN[1] - TURN[0])) as f32,
        ((TILT[1] - tilt) / (TILT[1] - TILT[0])) as f32,
    ]
}

fn land(value: f64, targets: &[f64], snapping: bool) -> (f64, Option<f64>) {
    let nearest = targets
        .iter()
        .copied()
        .filter(|target| snapping && (target - value).abs() <= SNAP)
        .min_by(|a, b| (a - value).abs().total_cmp(&(b - value).abs()));
    (nearest.unwrap_or_else(|| value.round()), nearest)
}

impl Hold {
    fn window(&self, at: [f64; 2], centred: bool, snapping: bool) -> (Window, Vec<Guide>) {
        let delta = [at[0] - self.press[0], at[1] - self.press[1]];
        let from = [self.from.turn, self.from.tilt];
        // The widest each range may be: a window's own bounds.
        let bound = [180., 90.];
        let mut guides = Vec::new();
        let mut ranges = from;
        for axis in 0..2 {
            let [low, high] = from[axis];
            let moved = match self.grab {
                Grab::Move => {
                    let (anchor, targets) = if axis == 0 {
                        ((low + high) / 2., [0.])
                    } else {
                        (low, [0.])
                    };
                    let (to, held) = land(anchor + delta[axis], &targets, snapping);
                    let by = (to - anchor).clamp(-bound[axis] - low, bound[axis] - high);
                    if held.is_some() && (by - (to - anchor)).abs() < 1e-9 {
                        guides.push(Guide {
                            upright: axis == 0,
                            at: 0.,
                        });
                    }
                    [low + by, high + by]
                }
                Grab::Edges { turn, tilt } => {
                    let edge = [turn, tilt][axis];
                    if edge == 0 {
                        [low, high]
                    } else {
                        let (held_edge, other) = if edge < 0 { (low, high) } else { (high, low) };
                        let targets = if axis == 0 && !centred {
                            vec![0., -other]
                        } else {
                            vec![0.]
                        };
                        let (to, held) = land(held_edge + delta[axis], &targets, snapping);
                        let other = if centred {
                            other - (to - held_edge)
                        } else {
                            other
                        };
                        let to = to.clamp(-bound[axis], bound[axis]);
                        let other = other.clamp(-bound[axis], bound[axis]);
                        if held.is_some() {
                            guides.push(Guide {
                                upright: axis == 0,
                                // Ahead, or level: an even split is about ahead.
                                at: 0.,
                            });
                        }
                        if edge < 0 {
                            [to.min(other - LEAST), other]
                        } else {
                            [other, to.max(other + LEAST)]
                        }
                    }
                }
                Grab::Draw => {
                    let (to, held) = land(at[axis], &[0., -self.press[axis].round()], snapping);
                    let anchor = self.press[axis].round();
                    if held.is_some() {
                        guides.push(Guide {
                            upright: axis == 0,
                            at: 0.,
                        });
                    }
                    let (low, high) = (anchor.min(to), anchor.max(to));
                    [low, high.max(low + LEAST)]
                }
            };
            ranges[axis] = moved;
        }
        let window = Window {
            turn: ranges[0],
            tilt: ranges[1],
        };
        (window, guides)
    }
}

#[derive(Default)]
pub(super) struct State {
    drag: Option<Hold>,
    guides: Vec<Guide>,
}

fn grab_at(window: Window, [w, h]: [f32; 2], [x, y]: [f32; 2]) -> Grab {
    let [left, top] = place([window.turn[0], window.tilt[1]]);
    let [right, bottom] = place([window.turn[1], window.tilt[0]]);
    let reach = rpx(REACH) / 2.0;
    for (turn, tilt) in handles() {
        let hx = [left, (left + right) / 2., right][(turn + 1) as usize] * w;
        let hy = [bottom, (top + bottom) / 2., top][(tilt + 1) as usize] * h;
        if (x - hx).abs() <= reach && (y - hy).abs() <= reach {
            return Grab::Edges { turn, tilt };
        }
    }
    if x >= left * w && x <= right * w && y >= top * h && y <= bottom * h {
        return Grab::Move;
    }
    Grab::Draw
}

fn handles() -> impl Iterator<Item = (i8, i8)> {
    [-1i8, 0, 1].into_iter().flat_map(|turn| {
        [-1i8, 0, 1]
            .into_iter()
            .filter(move |tilt| turn != 0 || *tilt != 0)
            .map(move |tilt| (turn, tilt))
    })
}

fn grab(s: &mut Luma, venue: &str, size: [f32; 2], at: [f32; 2]) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    let Some(from) = page.data.as_ref().map(|data| data.lasers.rig.window()) else {
        return;
    };
    page.lasers.window.drag = Some(Hold {
        grab: grab_at(from, size, at),
        from,
        press: angles(size, at),
    });
}

fn drag_to(s: &mut Luma, venue: &str, size: [f32; 2], at: [f32; 2], tx: &Tx) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    let Some(drag) = page.lasers.window.drag else {
        return;
    };
    let mods = tx.mods();
    let (window, guides) = drag.window(angles(size, at), mods.alt, !mods.primary());
    if window.check().is_err() {
        return;
    }
    page.lasers.window.guides = guides;
    super::set_window(s, venue.to_owned(), Some(window), false);
}

fn drop(s: &mut Luma, venue: &str) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    let Some(drag) = page.lasers.window.drag.take() else {
        return;
    };
    page.lasers.window.guides.clear();
    let now = page.data.as_ref().map(|data| data.lasers.rig.window());
    // A press that never moved changes nothing: a venue following its
    // projectors keeps following them.
    if let Some(window) = now.filter(|now| *now != drag.from) {
        super::set_window(s, venue.to_owned(), Some(window), true);
    }
}

fn mark(said: impl Into<String>, [x, y]: [f32; 2], [dx, dy]: [f32; 2]) -> El {
    text(said.into())
        .absolute(x * rpx(WIDTH) + rpx(dx), y * rpx(HEIGHT) + rpx(dy))
        .font(fonts::sans(rpx(10.0), fonts::REGULAR))
        .color(ladder::foreground_alpha(0.38))
}

pub(super) fn editor(page: &Patch, lasers: &Lasers) -> El {
    let window = lasers.rig.window();
    let dragging = page.lasers.window.drag.is_some();
    let guides = page.lasers.window.guides.clone();

    let scans: Vec<Vec<[f32; 2]>> = lasers
        .rig
        .projectors
        .iter()
        .map(|projector| {
            let side = |from: [f64; 2], to: [f64; 2]| {
                (0..=16).map(move |k| {
                    let t = f64::from(k) / 16.;
                    [
                        from[0] + (to[0] - from[0]) * t,
                        from[1] + (to[1] - from[1]) * t,
                    ]
                })
            };
            [
                ([-1., -1.], [1., -1.]),
                ([1., -1.], [1., 1.]),
                ([1., 1.], [-1., 1.]),
                ([-1., 1.], [-1., -1.]),
            ]
            .into_iter()
            .flat_map(|(from, to)| side(from, to))
            .map(|galvo| place(Window::angles(projector.direction(galvo))))
            .collect()
        })
        .collect();

    let picture = canvas_with(move |[w, h], _| {
        let at = |[x, y]: [f32; 2]| [x * w, y * h];
        let stroke = |shape: Shape, points: &[[f32; 2]], width: f32, colour| {
            let points: Vec<[f32; 2]> = points.iter().copied().map(at).collect();
            shape.stroke(points, width, colour)
        };
        let mut shape = Shape::new();
        let lines = |[from, to]: [f64; 2]| {
            #[allow(clippy::cast_possible_truncation)]
            let (first, last) = ((from / GRID).ceil() as i32, (to / GRID).floor() as i32);
            (first..=last).map(|k| f64::from(k) * GRID)
        };
        for turn in lines(TURN) {
            let x = place([turn, 0.])[0];
            let ink = if turn == 0. { 0.2 } else { 0.07 };
            shape = stroke(
                shape,
                &[[x, 0.], [x, 1.]],
                1.0,
                ladder::foreground_alpha(ink),
            );
        }
        for tilt in lines(TILT) {
            let y = place([0., tilt])[1];
            let ink = if tilt == 0. { 0.2 } else { 0.07 };
            shape = stroke(
                shape,
                &[[0., y], [1., y]],
                1.0,
                ladder::foreground_alpha(ink),
            );
        }
        // A scan that looks away from the house runs off one side of the
        // graph and back in at the other: drawn as the runs it is in, not
        // joined across.
        for scan in &scans {
            for run in scan.chunk_by(|a, b| (a[0] - b[0]).abs() < 0.5) {
                if run.len() > 1 {
                    shape = stroke(shape, run, 1.0, ladder::foreground_alpha(0.3));
                }
            }
        }
        for guide in &guides {
            let [x, y] = place([guide.at, guide.at]);
            let line = if guide.upright {
                [[x, 0.], [x, 1.]]
            } else {
                [[0., y], [1., y]]
            };
            shape = stroke(shape, &line, 1.0, ladder::accent());
        }
        shape
    })
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));

    let [left, top] = place([window.turn[0], window.tilt[1]]);
    let [right, bottom] = place([window.turn[1], window.tilt[0]]);
    let (w, h) = (rpx(WIDTH), rpx(HEIGHT));
    let body = el()
        .key("rig/laser-window-body")
        .absolute(left * w, top * h)
        .size(((right - left).max(0.)) * w, ((bottom - top).max(0.)) * h)
        .radius(rpx(2.0))
        .fill(ladder::accent().alpha(0.16))
        .border_all(1.0, ladder::accent())
        .agent_node(
            Role::Card,
            format!(
                "Laser window: turn {:.0} to {:.0}, tilt {:.0} to {:.0}",
                window.turn[0], window.turn[1], window.tilt[0], window.tilt[1]
            ),
        );
    let handle_els: Vec<El> = handles()
        .map(|(turn, tilt)| {
            let x = [left, (left + right) / 2., right][(turn + 1) as usize];
            let y = [bottom, (top + bottom) / 2., top][(tilt + 1) as usize];
            let name = match (turn, tilt) {
                (-1, -1) => "bottom left",
                (-1, 0) => "left",
                (-1, 1) => "top left",
                (0, -1) => "bottom",
                (0, 1) => "top",
                (1, -1) => "bottom right",
                (1, 0) => "right",
                _ => "top right",
            };
            el().key(format!("rig/laser-window-{turn}-{tilt}"))
                .absolute(x * w - rpx(REACH) / 2., y * h - rpx(REACH) / 2.)
                .size(rpx(REACH), rpx(REACH))
                .items_center()
                .justify_center()
                .child(
                    el().size(rpx(HANDLE), rpx(HANDLE))
                        .radius(rpx(2.0))
                        .fill(ladder::background())
                        .border_all(1.0, ladder::accent()),
                )
                .agent_node(Role::Button, format!("Laser window {name} handle"))
        })
        .collect();

    let size = format!(
        "{:.0}° wide · {:.0}° tall",
        window.turn[1] - window.turn[0],
        window.tilt[1] - window.tilt[0]
    );
    let ticks = [-90., -45., 0., 45., 90.].map(|turn: f64| {
        let x = place([turn, 0.])[0];
        let nudge = if turn > 80. { -24.0 } else { 4.0 };
        mark(format!("{turn:.0}°"), [x, 1.0], [nudge, -16.0])
    });
    let venue = page.venue_id.clone();
    el().key("rig/laser-window-graph")
        .size(w, h)
        .radius(rpx(luma_ui::radius::ROW))
        .fill(luma_ui::glass::ink(0.06))
        .clip_rounded(rpx(luma_ui::radius::ROW))
        .cursor(if dragging {
            Cursor::Grabbing
        } else {
            Cursor::Default
        })
        .on_drag(move |s: &mut Luma, drag: &mut Drag, tx| {
            let (size, at) = ([drag.w, drag.h], [drag.x, drag.y]);
            match drag.phase {
                Phase::Down => grab(s, &venue, size, at),
                Phase::Up => drop(s, &venue),
                _ => drag_to(s, &venue, size, at, tx),
            }
        })
        .child(picture)
        .children(ticks)
        .child(mark("Level", place([TURN[0], 0.]), [6.0, 3.0]))
        .child(mark("Ahead", place([0., TILT[1]]), [5.0, 4.0]))
        .child(body)
        .child(
            text(size.clone())
                .absolute(left * w, top * h - rpx(18.0))
                .font(fonts::sans(rpx(10.5), fonts::REGULAR))
                .color(ladder::accent())
                .agent_node(Role::Text, format!("Laser window is {size}")),
        )
        .children(handle_els)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FROM: Window = Window {
        turn: [-20., 30.],
        tilt: [5., 25.],
    };

    fn drag(grab: Grab, press: [f64; 2]) -> Hold {
        Hold {
            grab,
            from: FROM,
            press,
        }
    }

    #[test]
    fn a_move_keeps_the_size_and_finds_the_middle() {
        let moving = drag(Grab::Move, [0., 10.]);
        let (window, guides) = moving.window([7.3, 14.4], false, true);
        assert_eq!(window.turn, [-13., 37.]);
        assert_eq!(window.tilt, [9., 29.]);
        assert!(guides.is_empty());

        // Its middle is at 5: four degrees left is one short of ahead.
        let (window, guides) = moving.window([-4., 10.], false, true);
        assert_eq!(window.turn, [-25., 25.], "drawn to the middle");
        assert_eq!(guides.len(), 1);
        let (window, _) = moving.window([-4., 10.], false, false);
        assert_eq!(
            window.turn,
            [-24., 26.],
            "let go of, it is where it was put"
        );

        // Its foot is at 5: four down is one short of level.
        let (window, _) = moving.window([0., 6.], false, true);
        assert_eq!(window.tilt, [0., 20.]);
    }

    #[test]
    fn an_edge_resizes_and_evens_the_split() {
        let right = drag(Grab::Edges { turn: 1, tilt: 0 }, [30., 10.]);
        let (window, _) = right.window([41.2, 50.], false, true);
        assert_eq!(window.turn, [-20., 41.]);
        assert_eq!(window.tilt, FROM.tilt, "the other way is untouched");

        let (window, guides) = right.window([21., 10.], false, true);
        assert_eq!(window.turn, [-20., 20.], "as far right as it is left");
        assert_eq!(guides.len(), 1);

        let (window, _) = right.window([40., 10.], true, true);
        assert_eq!(window.turn, [-30., 40.], "about its middle");

        let (window, _) = right.window([-60., 10.], false, false);
        assert!(window.turn[1] > window.turn[0]);
        assert!(window.check().is_ok());
    }

    #[test]
    fn a_drag_on_the_graph_draws_a_window() {
        let drawing = drag(Grab::Draw, [10., 30.]);
        let (window, _) = drawing.window([-25.4, 12.2], false, false);
        assert_eq!(window.turn, [-25., 10.]);
        assert_eq!(window.tilt, [12., 30.]);
    }

    #[test]
    fn a_place_on_the_graph_is_its_angles() {
        let size = [WIDTH, HEIGHT];
        for angle in [[0., 0.], [-90., 60.], [45., -30.], [12., 33.]] {
            let [x, y] = place(angle);
            let back = angles(size, [size[0] * x, size[1] * y]);
            assert!((back[0] - angle[0]).abs() < 1e-3 && (back[1] - angle[1]).abs() < 1e-3);
        }
    }
}
