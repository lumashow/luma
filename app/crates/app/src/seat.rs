//! When the slot changes hands, or nothing holds the keyboard, focus goes to
//! the region keyed with the slot's context, so its bindings are live without
//! a click.

use luma_core::Luma;
use luma_core::keymap::context;
use luma_core::workspace::{Mode, Target};
use std::time::Duration;

use rune::Tx;

#[derive(Clone, PartialEq, Default)]
pub enum Slot {
    Overlay,
    Fullscreen,
    Settings,
    Tracks,
    Body(Target),
    #[default]
    Shell,
}

#[derive(Default)]
pub struct Seat {
    slot: Slot,
    layout: (bool, bool),
    owed: Option<(f64, Owed)>,
}

#[derive(Clone, PartialEq)]
enum Owed {
    Changed,
    Unseated,
    /// The panels around the page changed with the keyboard on this path.
    Relaid(Option<String>),
}

fn slot(s: &Luma) -> Slot {
    if luma_stage::fullscreen_presented(s) {
        Slot::Fullscreen
    } else if s.shell.overlay.is_some() {
        Slot::Overlay
    } else if s.shell.settings_open {
        Slot::Settings
    } else if crate::shell::track_list_shown(s) {
        Slot::Tracks
    } else if let Some(target) = s.workspace.active() {
        Slot::Body(target.clone())
    } else {
        Slot::Shell
    }
}

/// `None` where the slot seats itself: a dialog's modal trap
/// focuses inside its card and hands focus back as it closes.
fn target(slot: &Slot, mode: Mode) -> Option<&'static str> {
    match slot {
        Slot::Overlay | Slot::Shell => None,
        Slot::Fullscreen => Some(context::VISUALIZER_FULLSCREEN),
        Slot::Settings => Some(context::SETTINGS),
        Slot::Tracks => Some(context::TRACKS),
        Slot::Body(_) => Some(body_context(mode)),
    }
}

pub fn body_context(mode: Mode) -> &'static str {
    match mode {
        Mode::Rig => context::PATCH,
        Mode::Arrange => context::TRACK_EDITOR,
        Mode::Live => context::PERFORM,
    }
}

/// Fullscreen and settings hold the keyboard as a dialog does; elsewhere a
/// click into the agent panel is focus moved on purpose, and anything focused
/// counts.
fn seated(slot: &Slot, tx: &Tx) -> bool {
    match slot {
        Slot::Overlay => true,
        Slot::Fullscreen => tx.focus_within(context::VISUALIZER_FULLSCREEN),
        Slot::Settings => tx.focus_within(context::SETTINGS),
        _ => tx.focused().is_some(),
    }
}

/// Leaving a dialog or the settings page lets them hand focus back to where
/// it was; a mode switch or a new body takes it.
///
/// Seating waits a frame: a handler's `tx.focus` lands after its change is on
/// screen, so a field an area focused in the same change (a patch row's
/// address) would read as unfocused here and lose to the shell.
pub fn take_focus(s: &mut Luma, clock: f64, tx: &mut Tx) {
    let now = slot(s);
    let layout = (s.shell.visualizer_hidden, s.shell.agent_hidden);
    let seat = s.area_mut::<Seat>();
    let was = std::mem::replace(&mut seat.slot, now.clone());
    let relaid = std::mem::replace(&mut seat.layout, layout) != layout;
    // Leaving fullscreen, the stage hands the keyboard to its own viewport
    // when it is back in the page.
    let hands_back =
        |slot: &Slot| matches!(slot, Slot::Overlay | Slot::Settings | Slot::Fullscreen);
    if now != was && !hands_back(&was) {
        seat.owed = Some((clock, Owed::Changed));
    } else if relaid && seat.owed.is_none() {
        seat.owed = Some((clock, Owed::Relaid(tx.focused_path().map(str::to_owned))));
    } else if !seated(&now, tx) && seat.owed.is_none() {
        seat.owed = Some((clock, Owed::Unseated));
    }
    let Some((since, owed)) = seat.owed.clone() else {
        return;
    };
    if clock <= since {
        tx.wake_after(Duration::ZERO);
        return;
    }
    seat.owed = None;
    let Some(key) = target(&now, s.workspace.mode()) else {
        return;
    };
    let take = match owed {
        Owed::Changed => !tx.focus_within(key),
        Owed::Unseated => !seated(&now, tx),
        // Focus survives a panel shown or hidden around it
        // when the focused element kept its path; when it was removed,
        // Rune handed the keyboard to some other focusable, the chat
        // composer among them, which the person never chose.
        Owed::Relaid(before) => {
            before.is_some() && tx.focused_path() != before.as_deref() && !tx.focus_within(key)
        }
    };
    if take {
        tx.focus_when_shown(key, false);
    }
}
