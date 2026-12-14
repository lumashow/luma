//! Fractions of a box Rune does not know the size of at build time are laid
//! out with flex: a spacer growing by `1 - f` beside one growing by `f` puts
//! what sits between them `f` of the way along the free travel.

use rune::{Color, Cursor, El, Phase, Tx, col, el, row};

use luma_ui_base::color::ColorExt as _;
use luma_ui_base::node::{AgentNode as _, Role};
use luma_ui_base::{ladder, radius};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Horizontal,
    Vertical,
}

/// [`fader_track`] that a drag moves, 0 to 1.
pub fn luma_fader<S: 'static>(
    id: impl Into<String>,
    value: f32,
    axis: Axis,
    on_change: impl Fn(&mut S, f32, &mut Tx) + 'static,
) -> El {
    let id = id.into();
    let vertical = axis == Axis::Vertical;
    fader_track(value, axis)
        .key(id.clone())
        .child(el().agent_node(Role::Text, format!("{id} = {:.2}", value.clamp(0.0, 1.0))))
        .cursor(if vertical {
            Cursor::ResizeNs
        } else {
            Cursor::ResizeEw
        })
        .on_drag(move |s: &mut S, drag, tx| {
            if drag.phase != Phase::Move || drag.w <= 0.0 || drag.h <= 0.0 {
                return;
            }
            let at = if vertical {
                1.0 - (drag.y / drag.h).clamp(0.0, 1.0)
            } else {
                (drag.x / drag.w).clamp(0.0, 1.0)
            };
            on_change(s, at, tx);
        })
}

fn cover() -> El {
    row().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
}

fn cover_col() -> El {
    col().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
}

/// A fader as it looks, without the drag, for a fader shown where a drag means
/// something else (a layout being arranged).
pub fn fader_track(value: f32, axis: Axis) -> El {
    let f = value.clamp(0.0, 1.0);
    let rail = |el: El| el.radius(FADER_RAIL / 2.0);
    let track = ladder::foreground_alpha(0.16);
    let ink = ladder::foreground_alpha(0.93);
    let cap = |w: f32, h: f32| {
        el().w(w).h(h).radius(3.0).fill(ink).shadow(
            1.0,
            3.0,
            Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.45,
            },
        )
    };
    // The cap's travel is the box less its own length, so it stays inside at
    // both ends.
    let (track, fill, cap) = match axis {
        Axis::Vertical => (
            cover()
                .justify_center()
                .child(rail(el().w(FADER_RAIL).h_full().fill(track))),
            cover_col()
                .items_center()
                .child(el().grow(1.0 - f))
                .child(rail(el().w(FADER_RAIL).grow(f).fill(ink))),
            cover_col()
                .items_center()
                .child(el().grow(1.0 - f))
                .child(cap(FADER_CAP_LONG, FADER_CAP_SHORT))
                .child(el().grow(f)),
        ),
        Axis::Horizontal => (
            cover_col()
                .justify_center()
                .child(rail(el().h(FADER_RAIL).w_full().fill(track))),
            cover()
                .items_center()
                .child(rail(el().h(FADER_RAIL).w_frac(f).fill(ink))),
            cover()
                .items_center()
                .child(el().grow(f))
                .child(cap(FADER_CAP_SHORT, FADER_CAP_TALL))
                .child(el().grow(1.0 - f)),
        ),
    };
    el().child(track).child(fill).child(cap)
}

const FADER_RAIL: f32 = 4.0;
/// The cap across a standing fader: wide and short.
const FADER_CAP_LONG: f32 = 30.0;
const FADER_CAP_SHORT: f32 = 10.0;
/// The cap of a lying fader: narrow and tall.
const FADER_CAP_TALL: f32 = 18.0;

const FADER_EDGE: f32 = 2.0;

const DETENT_INSET: f32 = 2.0;
/// The fill at the lowest level: a nub wide enough to keep its corners round
/// and hold the bright edge clear of them.
const DETENT_NUB: f32 = 14.0;
/// How far inside the fill's end the bright edge sits, so it never meets a
/// corner at either end of the travel.
const DETENT_EDGE_INSET: f32 = 4.0;

/// `fraction` need not be on a level: a drag follows the pointer and settles
/// when it lets go. [`detent_fraction`] is the pointer's side of the same geometry.
pub fn detent_fader(fraction: f32, count: usize, tint: Color) -> El {
    let fraction = fraction.clamp(0.0, 1.0);
    let steps = count.saturating_sub(1).max(1) as f32;
    let edge_centre = DETENT_EDGE_INSET + FADER_EDGE / 2.0;
    // The fill's end travels across this box, and its start hangs a nub's
    // width off the left of it.
    let travel = row().pin(
        Some(DETENT_INSET + DETENT_NUB),
        Some(DETENT_INSET),
        Some(DETENT_INSET),
        Some(DETENT_INSET),
    );
    let ticks = (1..count.saturating_sub(1)).map(|level| {
        row()
            .pin(Some(0.0), Some(0.0), None, Some(0.0))
            .w_frac(level as f32 / steps)
            .items_center()
            .justify_end()
            .child(
                el().w(1.0)
                    .h(6.0)
                    .mr(edge_centre - 0.5)
                    .fill(ladder::foreground_alpha(0.3)),
            )
    });
    let fill = row().h_full().w_frac(fraction).child(
        el().pin(Some(-DETENT_NUB), Some(0.0), Some(0.0), Some(0.0))
            .radius(radius::CONTROL - DETENT_INSET)
            .fill(tint.opacity(0.62))
            .child(
                el().pin(None, Some(3.0), Some(DETENT_EDGE_INSET), Some(3.0))
                    .w(FADER_EDGE)
                    .radius(FADER_EDGE / 2.0)
                    .fill(ladder::foreground_alpha(0.9)),
            ),
    );
    el().radius(radius::CONTROL)
        .fill(ladder::foreground_alpha(0.10))
        .child(travel.children(ticks).child(fill))
}

/// The fraction whose bright edge is under the pointer, so a press on a tick
/// lands on that tick's level.
#[must_use]
pub fn detent_fraction(x: f32, width: f32) -> f32 {
    let start = DETENT_INSET + DETENT_NUB - DETENT_EDGE_INSET - FADER_EDGE / 2.0;
    let travel = width - 2.0 * DETENT_INSET - DETENT_NUB;
    ((x - start) / travel.max(1.0)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod detent_tests {
    use super::{DETENT_EDGE_INSET, DETENT_INSET, DETENT_NUB, FADER_EDGE, detent_fraction};

    #[test]
    fn the_pointer_lands_where_the_edge_rests() {
        let width = 232.0;
        let travel = width - 2.0 * DETENT_INSET - DETENT_NUB;
        for step in 0..=10 {
            let fraction = step as f32 / 10.0;
            let fill_end = DETENT_INSET + DETENT_NUB + travel * fraction;
            let edge = fill_end - DETENT_EDGE_INSET - FADER_EDGE / 2.0;
            assert!((detent_fraction(edge, width) - fraction).abs() < 1e-4);
        }
        assert_eq!(detent_fraction(-20.0, width), 0.0);
        assert_eq!(detent_fraction(0.0, width), 0.0);
        assert_eq!(detent_fraction(width, width), 1.0);
        assert_eq!(detent_fraction(width + 40.0, width), 1.0);
    }
}
