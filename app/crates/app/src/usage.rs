//! The shell's part of anonymous usage data (`luma_lib::usage`): which screen
//! is in view and what every press landed on.

use luma_core::Luma;
use luma_core::shell::Gate;
use luma_core::workspace::Mode;
use luma_lib::usage::Event;
use luma_ui::node::Tag;
use rune::{Pick, Picked, PointerButton, PointerEvent, Tx};

#[derive(Default)]
pub struct Usage {
    /// The screen last counted, so a screen is counted when it changes.
    screen: Option<&'static str>,
}

fn me(s: &Luma) -> &Usage {
    s.area::<Usage>()
}

fn me_mut(s: &mut Luma) -> &mut Usage {
    s.area_mut::<Usage>()
}

/// The screen in view, by a fixed name. `None` while a splash is up: that is
/// a wait, not a place.
fn screen(s: &Luma) -> Option<&'static str> {
    Some(match &s.shell.gate {
        Some(Gate::Splash(_)) => return None,
        Some(Gate::RefreshError) => "refresh_error",
        Some(Gate::SignIn { .. }) => "sign_in",
        Some(Gate::UpdateRequired) => "update_required",
        Some(Gate::Terms) => "terms",
        Some(Gate::PickAgent) => "pick_agent",
        Some(Gate::AboutYou) => "about_you",
        None if s.shell.settings_open => "settings",
        None if s.venues.current().is_none() => "venues",
        None if crate::shell::track_list_shown(s) => "songs",
        None => match s.workspace.mode() {
            Mode::Rig => "rig",
            Mode::Arrange => "arrange",
            Mode::Live => "live",
        },
    })
}

/// Runs every poll: one comparison when nothing moved.
pub fn frame(s: &mut Luma) {
    if let Some(now) = screen(s).filter(|now| me(s).screen != Some(*now)) {
        me_mut(s).screen = Some(now);
        s.library.usage(Event::screen_viewed(now));
    }
}

/// Every primary press in the window, counted by the role of what it landed
/// on and by its label where the code wrote one. A press on nothing labelled
/// (the stage, empty space) is not counted.
pub fn pressed(_: &mut Luma, button: PointerButton, at: PointerEvent, tx: &mut Tx) {
    if button != PointerButton::Primary {
        return;
    }
    tx.element_at_with(
        at.window_x,
        at.window_y,
        Pick::new().interactive(true),
        |s: &mut Luma, picked: Option<Picked>, _: &mut Tx| {
            let Some(tag) = picked.as_ref().and_then(Picked::data::<Tag>) else {
                return;
            };
            let screen = screen(s).unwrap_or("splash");
            s.library
                .usage(Event::clicked(tag.role.as_str(), tag.label, screen));
        },
    );
}
