use std::time::{Duration, Instant};

use luma_core::Luma;
use rune::{Tx, WheelEvent};

use crate::editor::Editor;
use crate::layout::{LANE_HEIGHT, TRACK_AREA_Y, View, lane_count};
use crate::zoom_motion;

#[derive(Clone, Copy)]
pub(crate) struct Anchor {
    offset: f32,
    time: f64,
    at: Instant,
}

/// How long a zoom gesture's anchor survives without another notch: long
/// enough to cover a momentum flick, which keeps delivering after the fingers
/// lift.
const ANCHOR_IDLE: Duration = Duration::from_millis(120);

#[derive(Clone, Copy)]
pub(crate) enum Wheel {
    Scroll,
    Zoom(f32),
    Lanes,
}

impl Editor {
    /// The one place [`View::scroll_y`] is written, so the bound a scroll
    /// container would apply for free is applied once here instead.
    pub(crate) fn set_lane_scroll(&mut self, scroll: f32) {
        self.view.scroll_y = scroll.clamp(0., self.layout().max_scroll);
    }

    /// The anchor is rows from the top of the block rather than a pixel: zoom
    /// about a pixel and the lane under the pointer would drift away.
    fn zoom_lanes(&mut self, delta: f32, at: f32) {
        if at < TRACK_AREA_Y {
            return;
        }
        let rows = self.layout().rows_from_top(at);
        self.view.zoom_y =
            (self.view.zoom_y * delta.exp()).clamp(View::MIN_ZOOM_Y, View::MAX_ZOOM_Y);
        // The block's top is `TRACK_AREA_Y - scroll_y` by construction, so
        // holding `rows` lanes between it and the pointer is one line.
        self.set_lane_scroll(rows * self.layout().lane + TRACK_AREA_Y - at);
    }

    /// No anchor, so the block goes back to the top, which on a canvas too
    /// short even at the minimum is where the layer everything plays over
    /// belongs.
    pub(crate) fn fit_lanes(&mut self) {
        let rows = lane_count(&self.clips) as f32;
        // A lane is drawn at a whole-pixel height, so fit the whole pixels: a
        // height that rounds up would push the last lane off the canvas by
        // the stack's accumulated remainder.
        let lane = ((self.height() - TRACK_AREA_Y) / rows).floor();
        self.view.zoom_y = (lane / LANE_HEIGHT).clamp(View::MIN_ZOOM_Y, View::MAX_ZOOM_Y);
        self.set_lane_scroll(0.);
    }

    pub(crate) fn min_zoom(&self) -> f32 {
        let (width, duration) = (self.width(), self.transport.duration);
        if duration > 0. && width > 0. {
            View::MIN_ZOOM.min(width / duration)
        } else {
            View::MIN_ZOOM
        }
    }

    /// The one place scroll is written, so it applies the content's bound
    /// once.
    pub(crate) fn set_scroll(&mut self, scroll: f32) {
        let content = f64::from(self.transport.duration).max(0.) as f32 * self.view.zoom;
        self.view.scroll = scroll.clamp(0., (content - self.width()).max(0.));
    }

    pub(crate) fn tick_zoom(&mut self, now: Instant) -> bool {
        let Some(motion) = &mut self.zoom_motion else {
            return false;
        };
        let (zoom, settled) = motion.advance(now);
        self.view.zoom = zoom;
        if let Some(anchor) = self.anchor {
            self.set_scroll(anchor.time as f32 * zoom - anchor.offset);
        }
        if settled {
            self.zoom_motion = None;
        }
        true
    }

    pub(crate) fn follow_playhead(&mut self) {
        if !self.follow {
            return;
        }
        self.set_scroll(self.transport.position * self.view.zoom - self.width() / 2.);
    }

    /// The amount is in log space because that is what the eased motion
    /// integrates, and because it makes successive steps add.
    pub(crate) fn zoom_about(&mut self, offset: f32, amount: f32, reduced_motion: bool) {
        if amount == 0. || !amount.is_finite() {
            return;
        }
        let now = Instant::now();
        self.tick_zoom(now);
        let anchor = match self.anchor {
            Some(anchor) if now.duration_since(anchor.at) < ANCHOR_IDLE => anchor,
            _ => Anchor {
                offset,
                time: self.view.time_at(offset),
                at: now,
            },
        };
        if reduced_motion {
            self.zoom_motion = None;
            self.view.zoom = (self.view.zoom * amount.exp()).clamp(self.min_zoom(), View::MAX_ZOOM);
            self.set_scroll(anchor.time as f32 * self.view.zoom - anchor.offset);
        } else {
            let floor = self.min_zoom();
            self.zoom_motion
                .get_or_insert_with(|| zoom_motion::Zoom::new(self.view.zoom, floor, now))
                .push(amount);
        }
        self.anchor = Some(Anchor { at: now, ..anchor });
    }
}

/// Turning following on with the transport stopped should still centre what
/// is already on screen.
pub(crate) fn toggle_follow(s: &mut Luma) {
    crate::with_active(s, |editor| {
        editor.follow = !editor.follow;
        editor.follow_playhead();
    });
}

/// A bare wheel scrolls both axes, because this canvas is its own scroll
/// container. Recomputing the zoom anchor per event is what lets a momentum
/// flick walk it across the track.
pub(crate) fn wheel(s: &mut Luma, event: WheelEvent, tx: &mut Tx) -> bool {
    // Two modifiers, two rates: the platform key is a wheel and control is a
    // trackpad pinch, which sends a fifth the distance for the same gesture.
    // Rune's deltas already move the content the way the fingers go.
    let gesture = if event.mods.alt {
        Wheel::Lanes
    } else if event.mods.ctrl {
        Wheel::Zoom(View::ZOOM_PER_PIXEL_PINCH)
    } else if event.mods.cmd {
        Wheel::Zoom(View::ZOOM_PER_PIXEL)
    } else {
        Wheel::Scroll
    };
    let reduced = luma_ui::runtime::Runtime::with(|runtime| runtime.reduced_motion);
    let Some(target) = crate::active_target(s) else {
        return false;
    };
    match gesture {
        Wheel::Scroll => crate::live_view(s, &target, tx, |editor| {
            editor.anchor = None;
            editor.zoom_motion = None;
            editor.set_scroll(editor.view.scroll - event.dx);
            editor.set_lane_scroll(editor.view.scroll_y - event.dy);
        }),
        Wheel::Lanes => {
            crate::edit_tab(s, &target, |editor| {
                editor.anchor = None;
                editor.zoom_motion = None;
                editor.zoom_lanes(event.dy * View::ZOOM_Y_PER_PIXEL, event.y);
            });
        }
        Wheel::Zoom(rate) => {
            crate::edit_tab(s, &target, |editor| {
                editor.zoom_about(event.x, event.dy * rate, reduced);
            });
            tx.wake_at(tx.clock());
        }
    }
    true
}

/// A trackpad pinch: `delta` is the magnification, fingers apart positive,
/// and its log turns the `1 + delta` factor into the additive step the wheel
/// uses.
pub(crate) fn magnify(s: &mut Luma, x: f32, delta: f32, tx: &mut Tx) -> bool {
    let reduced = luma_ui::runtime::Runtime::with(|runtime| runtime.reduced_motion);
    crate::with_active(s, |editor| editor.zoom_about(x, delta.ln_1p(), reduced));
    tx.wake_at(tx.clock());
    true
}
