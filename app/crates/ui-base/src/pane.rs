//! The sidebar and the workspace panel each
//! want the same two behaviours — a width that eases between two values, and
//! a seam the mouse can pull — so they are stated once here rather than twice
//! in the shell. Where a region's gutter to its neighbour goes is the shell's
//! business, not this module's.
//!
//! # Why the content is laid out at the target width
//!
//! The content is laid out at its final width for the
//! whole transition, so a sliding panel reveals text rather than re-wrapping it
//! forty times on the way in.

use std::sync::LazyLock;

use rune::{Anim, Color, Cursor, Curve, Drag, Easing, El, Tx, col, el};

use crate::motion::{self, SURFACE, instant_paint};

/// Rune springs the element from wherever it is drawn
/// to a new width, so reversing mid-slide reverses from the visible width.
#[derive(Debug, Clone, Copy)]
pub struct PaneWidth {
    target: f32,
}

impl PaneWidth {
    #[must_use]
    pub fn new(width: f32) -> Self {
        Self { target: width }
    }

    pub fn retarget(&mut self, to: f32) {
        self.target = to;
    }

    /// Answering "is it open" from this rather
    /// than from a second boolean is what stops the two disagreeing mid-slide.
    #[must_use]
    pub fn target(&self) -> f32 {
        self.target
    }

    /// Set the width with no animation — a drag, which is already continuous.
    /// The drag's handler also calls `tx.instant()`, or Rune springs the
    /// width behind the pointer.
    pub fn set(&mut self, width: f32) {
        self.target = width;
    }
}

/// The content fades with
/// the slide ([`motion::reveal_opacity`]) so a sliding region does not read
/// as a window moving over content that sits still.
pub fn pane(width: f32, content: f32, inner: El) -> El {
    let openness = if content > 0.0 { width / content } else { 1.0 };
    let opacity = motion::reveal_opacity(openness);
    let inner = el()
        .w_full()
        .h_full()
        .opacity(opacity)
        .opacity_motion(reveal_curve(opacity >= 1.0))
        .child(inner);
    opaque_pane(width, content, inner)
}

/// The fade is `reveal_opacity(width / content)` of the live width. Rune moves
/// the width between commits without the view, so the fade is that function of
/// time, baked: the width rides [`SURFACE`], whose physics (damping ratio 0.9,
/// angular frequency 8.480845 / 0.5 s) gives the openness `s(x)` at each fraction `x` of the
/// slide. Opening, the opacity is `min(s / REVEAL_AT, 1)`; closing, the
/// openness is `1 - s`, so the fade holds until it falls under `REVEAL_AT`.
fn reveal_curve(opening: bool) -> Anim {
    static OPEN: LazyLock<&'static [[f32; 2]]> = LazyLock::new(|| reveal_stops(true));
    static CLOSE: LazyLock<&'static [[f32; 2]]> = LazyLock::new(|| reveal_stops(false));
    let stops = if opening { *OPEN } else { *CLOSE };
    Curve::tween(motion::SWEEP_MS as f32 / 1000.0, Easing::Piecewise(stops)).into()
}

/// 64 stops keep the baked curve within 0.3% of the spring, under what an
/// 8-bit opacity shows.
fn reveal_stops(opening: bool) -> &'static [[f32; 2]] {
    const STOPS: usize = 64;
    let stops: Vec<[f32; 2]> = (0..=STOPS)
        .map(|i| {
            let x = i as f32 / STOPS as f32;
            let s = surface_openness(x);
            let shown = if opening {
                motion::reveal_opacity(s)
            } else {
                1.0 - motion::reveal_opacity(1.0 - s)
            };
            [x, shown]
        })
        .collect();
    Box::leak(stops.into_boxed_slice())
}

/// How open a pane is `x` of the way through a slide, on the spring a
/// [`pane`]'s width rides.
#[must_use]
pub fn surface_openness(x: f32) -> f32 {
    const DAMPING: f32 = 0.9;
    const FREQUENCY: f32 = 8.480_845;
    if x >= 1.0 {
        return 1.0;
    }
    let damped = (1.0 - DAMPING * DAMPING).sqrt();
    let phase = FREQUENCY * damped * x;
    let remaining =
        (-DAMPING * FREQUENCY * x).exp() * (phase.cos() + DAMPING / damped * phase.sin());
    (1.0 - remaining).clamp(0.0, 1.0)
}

/// A [`pane`] `openness` of the way open, landing where it is put: its
/// caller moves it frame by frame along [`surface_openness`], so what sits
/// beside it is laid out at every width on the way and not only at the last.
pub fn driven_pane(openness: f32, content: f32, inner: El) -> El {
    let inner = el()
        .w_full()
        .h_full()
        .opacity(motion::reveal_opacity(openness))
        .opacity_motion(Anim::INSTANT)
        .child(inner);
    el().h_full()
        .clip_soft(0.0)
        .w(content * openness)
        .frame_motion(Anim::INSTANT)
        .child(col().h_full().w(content).child(inner))
}

pub fn opaque_pane(width: f32, content: f32, inner: El) -> El {
    el().h_full()
        .clip_soft(0.0)
        .w(width)
        .motion(SURFACE)
        .child(col().h_full().w(content).child(inner))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seam {
    Vertical,
    Horizontal,
}

/// `at` is an offset along the seam's own axis, in the coordinates of the
/// region the seam divides.
///
/// A grip has to be thicker than the rule it pulls — a 1px target is not
/// aimable — so it overhangs both neighbours. The caller mounts it as the
/// **last child of the region it divides**, which is what puts it over both
/// neighbours rather than only the one that happened to draw first; Rune
/// gives a press to the topmost target only. Last within its *region*, not
/// at the top of the window: an overlay (a dialog, a menu) is drawn after the
/// shell and must keep the pointer it covers, seam included.
///
/// `drag` gets each move of the drag (Rune's `Drag` carries the pointer in
/// window points); a double press runs `reset`.
pub fn resize_handle<S: 'static>(
    key: &'static str,
    seam: Seam,
    at: f32,
    hover: Color,
    drag: impl Fn(&mut S, &Drag, &mut Tx) + 'static,
    reset: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let lead = at - HANDLE_WIDTH / 2.0;
    let handle = match seam {
        Seam::Vertical => el()
            .pin(Some(lead), Some(0.0), None, Some(0.0))
            .w(HANDLE_WIDTH)
            .cursor(Cursor::ResizeColumn),
        Seam::Horizontal => el()
            .pin(Some(0.0), Some(lead), Some(0.0), None)
            .h(HANDLE_WIDTH)
            .cursor(Cursor::ResizeRow),
    };
    instant_paint(handle)
        .key(key)
        .hover_fill(hover)
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| drag(s, d, tx))
        .on_double_press_tx(reset)
}

/// Narrow enough
/// to read as a seam, wide enough to hit without aiming.
pub const HANDLE_WIDTH: f32 = 5.0;

/// A fade band at one edge of a scrolling region, so content dissolves under
/// the chrome above or below it rather than being cut off by it.
///
/// `top` and `bottom` are sized independently because the two edges of the
/// thread column meet different chrome: the titlebar overlays one and the
/// composer stack the other.
pub fn edge_fade(band: f32, color: Color, top: bool) -> El {
    let clear = color.alpha(0.0);
    let el = if top {
        el().pin(Some(0.0), Some(0.0), Some(0.0), None)
            .gradient(color, clear)
    } else {
        el().pin(Some(0.0), None, Some(0.0), Some(0.0))
            .gradient(clear, color)
    };
    el.h(band)
}
