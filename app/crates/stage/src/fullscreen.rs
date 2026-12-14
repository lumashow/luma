use std::time::Instant;

use luma_core::Luma;
use luma_core::keymap;
use luma_ui::{
    ladder, motion,
    node::{AgentNode as _, Role},
};
use rune::{Cx, El, Tx, el};

use crate::geometry::Rect;
use crate::{area, area_mut, visualizer};

pub(crate) struct State {
    open: bool,
    from: f32,
    since: Instant,
    /// One sample per frame keeps the shell and the overlay in agreement.
    frame_progress: f32,
    /// The embedded slot keeps measuring while the view moves above the shell.
    pub(crate) slot: Rect,
    native: Native,
}

/// Fullscreen requests are asynchronous on desktop platforms. A reversal waits
/// for the outstanding request before issuing its opposite.
struct Native {
    original: bool,
    observed: bool,
    pending: Option<bool>,
}

impl Native {
    fn new(fullscreen: bool) -> Self {
        Self {
            original: fullscreen,
            observed: fullscreen,
            pending: None,
        }
    }

    fn observe(&mut self, actual: bool) -> bool {
        let external_exit = self.observed && !actual && self.pending != Some(false);
        self.observed = actual;
        if self.pending == Some(actual) {
            self.pending = None;
        }
        if external_exit {
            self.original = false;
        }
        external_exit
    }

    fn request(&mut self, open: bool) -> bool {
        let desired = open || self.original;
        if self.pending.is_none() && self.observed != desired {
            self.pending = Some(desired);
            true
        } else {
            false
        }
    }

    fn restored(&self) -> bool {
        self.pending.is_none() && self.observed == self.original
    }
}

impl State {
    fn progress(&self) -> f32 {
        let target = if self.open { 1. } else { 0. };
        if luma_ui::runtime::Runtime::with(|runtime| runtime.reduced_motion) {
            return target;
        }
        let span = motion::SWEEP_MS as f32;
        let t = (self.since.elapsed().as_secs_f32() * 1000. / span).min(1.);
        // Ease out, as the surface spring settles.
        let eased = 1. - (1. - t).powi(3);
        motion::lerp(self.from, target, eased)
    }

    fn retarget(&mut self, open: bool) {
        self.from = self.progress();
        self.open = open;
        self.since = Instant::now();
    }

    fn visible(&self) -> bool {
        self.open || self.frame_progress > 0.
    }
}

pub(crate) fn presented(s: &Luma) -> bool {
    area(s).fullscreen.as_ref().is_some_and(State::visible)
}

pub(crate) fn covers(s: &Luma) -> bool {
    area(s)
        .fullscreen
        .as_ref()
        .is_some_and(|state| state.visible() && state.frame_progress >= 1.)
}

pub(crate) fn toggle(s: &mut Luma, tx: &mut Tx) -> bool {
    let stage = area_mut(s);
    let Some(visualizer) = stage.visualizer.as_mut() else {
        return false;
    };
    match &mut stage.fullscreen {
        Some(state) => state.retarget(!state.open),
        None => {
            stage.fullscreen = Some(State {
                open: true,
                from: 0.,
                since: Instant::now(),
                frame_progress: 0.,
                slot: visualizer.stage_pane(),
                native: Native::new(stage.window_full_screen.get()),
            });
        }
    }
    visualizer.prepare_presentation();
    tx.focus("stage/viewport", false);
    tx.wake_after(std::time::Duration::ZERO);
    true
}

pub(crate) fn dismiss(s: &mut Luma, tx: &mut Tx) -> bool {
    let stage = area_mut(s);
    if let Some(visualizer) = stage.visualizer.as_mut()
        && visualizer.settings.is_open()
    {
        visualizer.settings.close();
        tx.focus("stage/viewport", false);
        return true;
    }
    let Some(state) = stage.fullscreen.as_mut().filter(|state| state.open) else {
        return false;
    };
    state.retarget(false);
    if let Some(visualizer) = stage.visualizer.as_mut() {
        visualizer.prepare_presentation();
    }
    tx.wake_after(std::time::Duration::ZERO);
    true
}

pub(crate) fn sync(s: &mut Luma, tx: &mut Tx) -> bool {
    let stage = area_mut(s);
    if std::mem::take(&mut stage.refocus) {
        tx.focus("stage/viewport", false);
    }
    let window_full_screen = stage.window_full_screen.get();
    let Some(state) = &mut stage.fullscreen else {
        return false;
    };
    if (state.native.observe(window_full_screen) || stage.visualizer.is_none()) && state.open {
        state.retarget(false);
        if let Some(visualizer) = stage.visualizer.as_mut() {
            visualizer.prepare_presentation();
        }
    }
    let before = state.frame_progress;
    let was_visible = state.visible();
    state.frame_progress = state.progress();
    let moved = state.frame_progress != before;
    if was_visible && !state.visible() {
        // The viewport is still the fullscreen one until the next build.
        stage.refocus = true;
        tx.wake_after(std::time::Duration::ZERO);
    }
    if state.native.request(state.open) {
        tx.toggle_full_screen();
    }
    if !state.visible() && state.native.restored() {
        stage.fullscreen = None;
        return true;
    } else if state.native.pending.is_some()
        || state.frame_progress != if state.open { 1. } else { 0. }
    {
        tx.wake_after(std::time::Duration::ZERO);
    }
    moved
}

/// Measure the normal slot without mounting a second live renderer.
pub(crate) fn placeholder() -> El {
    el().key("stage/fullscreen/slot")
        .w_full()
        .h_full()
        .on_layout(|s: &mut Luma, rect: [f32; 4]| {
            if let Some(state) = area_mut(s).fullscreen.as_mut() {
                state.slot = Rect {
                    origin: glam::Vec2::new(rect[0], rect[1]),
                    size: glam::Vec2::new(rect[2], rect[3]),
                };
            }
        })
}

pub(crate) fn content(s: &Luma, cx: &mut Cx<Luma>) -> Option<El> {
    // Rune reads the window's own full screen to views only; the next
    // frame's sync takes it from here.
    area(s).window_full_screen.set(cx.is_full_screen());
    let state = area(s)
        .fullscreen
        .as_ref()
        .filter(|state| state.visible())?;
    let progress = state.frame_progress;
    let slot = state.slot;
    let (w, h) = cx.window_size();
    let interpolate = |from: f32, to: f32| motion::lerp(from, to, progress);
    let transport = s
        .stage
        .fullscreen_transport
        .and_then(|transport| transport(s, cx));
    let stage = area(s).visualizer.as_ref().map(|visualizer| {
        visualizer::visualizer(
            s,
            visualizer,
            visualizer::Chrome::Fullscreen { transport },
            cx,
        )
    });
    let mut frame = el()
        .key(keymap::context::VISUALIZER_FULLSCREEN)
        .absolute(
            interpolate(slot.origin.x, 0.),
            interpolate(slot.origin.y, 0.),
        )
        .size(interpolate(slot.size.x, w), interpolate(slot.size.y, h))
        .clip_rounded(0.);
    if let Some(stage) = stage {
        frame = frame.child(stage);
    }
    Some(
        el().key("stage/fullscreen")
            .pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .child(
                luma_ui::instant_paint(el())
                    .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                    .fill(ladder::background().alpha(progress)),
            )
            .child(frame.agent_node(Role::Card, "Fullscreen visualizer")),
    )
}

#[cfg(test)]
mod tests {
    use super::Native;

    #[test]
    fn rapid_exit_waits_for_native_entry_before_restoring() {
        let mut native = Native::new(false);
        assert!(native.request(true));
        assert!(!native.request(false));
        assert!(!native.observe(true));
        assert!(native.request(false));
        assert!(!native.observe(false));
        assert!(native.restored());
    }

    #[test]
    fn preserves_existing_fullscreen_and_recognizes_os_exit() {
        let mut native = Native::new(true);
        assert!(!native.request(true));
        assert!(!native.request(false));
        assert!(native.restored());
        assert!(native.observe(false));
        assert!(!native.request(false));
        assert!(native.restored());
    }
}
