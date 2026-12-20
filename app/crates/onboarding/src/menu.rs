//! The open venue's menu: what to do with it, and the way to another. The
//! venues themselves are the picker's dialog, which can be searched.

use luma_core::keymap::Action;
use luma_core::{Event, Luma};
use luma_lib::models::venues::Venue;
use luma_ui::float::{self, RowState};
use luma_ui::icons::{IconName, icon};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, glass, shortcut};
use rune::{Cx, El, el, text};

use crate::picker::{self, Entry};
use crate::{me, me_mut};

const VENUE_MENU_WIDTH: f32 = 260.;
const TRIGGER: &str = "venue-menu-trigger";

pub(crate) struct OpenVenue {
    pub(crate) id: String,
    name: String,
    shared: bool,
    /// Whether this account may share it.
    manage: bool,
    /// A download removed it from this library while it was open: its owner
    /// took this account off it, or it was deleted.
    gone: bool,
}

impl OpenVenue {
    pub(crate) fn of(venue: &Venue) -> Self {
        Self {
            id: venue.id.clone(),
            name: venue.name.clone(),
            shared: venue.is_member(),
            manage: picker::shareable(venue),
            gone: false,
        }
    }

    fn gone_state(&self) -> Option<&'static str> {
        self.gone.then_some(if self.shared {
            "No longer shared with you"
        } else {
            "Deleted"
        })
    }
}

fn toggle(s: &mut Luma) {
    let me = me_mut(s);
    me.menu = !me.menu;
}

/// Every row does this first: the gesture is over the moment one is pressed.
fn close(s: &mut Luma) {
    me_mut(s).menu = false;
}

pub(crate) fn check_open_venue(s: &mut Luma) {
    let Some(venue_id) = me(s).open.as_ref().map(|open| open.id.clone()) else {
        return;
    };
    let pending = s.library.venues();
    s.spawn_if(pending, move |s, venues, _| {
        let Ok(venues) = venues else {
            return false;
        };
        picker::remember(s, &venues);
        let here = venues.iter().find(|venue| venue.id == venue_id);
        let (gone, manage) = (here.is_none(), here.is_some_and(picker::shareable));
        match me_mut(s).open.as_mut().filter(|open| open.id == venue_id) {
            Some(open) if (open.gone, open.manage) != (gone, manage) => {
                open.gone = gone;
                open.manage = manage;
                true
            }
            _ => false,
        }
    });
}

pub fn venue_crumb(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let name = me(s)
        .open
        .as_ref()
        .map_or_else(|| "Venues".to_string(), |open| open.name.clone());
    if me(s).menu {
        float::mount(float::anchored_below(
            "venue-menu",
            TRIGGER,
            float::Dismiss::on_press_out(|s: &mut Luma, _| close(s)),
            venue_menu(s),
        ));
    }
    float::nav_row(RowState::of(me(s).menu, false), TRIGGER)
        .on_press(toggle)
        .gap(4.0)
        .child(
            text(name.clone())
                .font(fonts::sans(13.0, fonts::MEDIUM))
                .color(glass::ink(0.8)),
        )
        .child(icon(IconName::ChevronDown, 12.0).color(glass::ink(0.45)))
        .agent_node(Role::Button, name)
}

fn menu_row(key: String, label: String) -> El {
    float::menu_row(RowState::Rest, key).child(
        el().grow(1.0)
            .shrink()
            .min_w(0.0)
            .child(float::row_label(label)),
    )
}

#[derive(Clone)]
enum Act {
    Import,
    Export(String, String),
    Dialog(Option<Entry>),
    Settings,
    SignOut,
}

fn venue_menu(s: &Luma) -> El {
    let open = me(s).open.as_ref();
    let mut card = float::popover_card().w(VENUE_MENU_WIDTH);
    // The open venue, when it has left the library: still on screen, so the
    // menu says what became of it.
    if let Some(state) = open.and_then(OpenVenue::gone_state) {
        card = card.child(menu_note(state)).child(menu_rule());
    }
    let act = |key: &'static str, label: String, chord: Option<Action>, act: Act| {
        let mut entry =
            menu_row(key.to_string(), label.clone()).on_press_tx(move |s: &mut Luma, tx| {
                close(s);
                match act.clone() {
                    Act::Import => crate::mvr::pick(s, tx),
                    Act::Export(id, name) => crate::mvr::save(s, id, name, tx),
                    Act::Dialog(entry) => picker::show_dialog(s, entry),
                    Act::Settings => s.shell.settings_open = true,
                    Act::SignOut => s.emit(Event::SignOut, tx),
                }
            });
        if let Some(keys) = chord.and_then(|action| crate::picker::keys_for(s, action)) {
            entry = entry.child(shortcut::cap_of(keys));
        }
        entry.agent_node(Role::Row, label)
    };
    card = card.child(act(
        "venue-menu-switch",
        "Switch venue…".into(),
        None,
        Act::Dialog(None),
    ));
    if crate::mvr::ENABLED {
        card = card.child(act("venue-import", "Import MVR…".into(), None, Act::Import));
        if let Some(open) = open.filter(|open| !open.gone) {
            card = card.child(act(
                "venue-export",
                "Export MVR…".into(),
                None,
                Act::Export(open.id.clone(), open.name.clone()),
            ));
        }
    }
    if let Some(open) = open.filter(|open| open.manage && !open.gone) {
        card = card.child(act(
            "venue-menu-share",
            format!("Share {}…", open.name),
            None,
            Act::Dialog(Some(Entry::Share(open.id.clone()))),
        ));
    }
    card.child(menu_rule())
        .child(act(
            "venue-menu-settings",
            "Settings…".into(),
            Some(Action::OpenSettings),
            Act::Settings,
        ))
        .child(act(
            "venue-menu-sign-out",
            if s.shell.signing_out {
                "Signing out…".into()
            } else {
                "Sign out".into()
            },
            None,
            Act::SignOut,
        ))
}

fn menu_note(words: &'static str) -> El {
    el().px(float::ROW_INSET)
        .py(6.0)
        .child(
            text(words)
                .font(fonts::sans(12.0, fonts::REGULAR))
                .color(glass::ink(glass::TEXT_SECONDARY)),
        )
        .agent_node(Role::Text, words)
}

fn menu_rule() -> El {
    el().my(4.0).h(1.0).w_full().fill(glass::inner_rule())
}

/// The bare title band's way out, while the welcome page has the window: the
/// venue menu holds the account's way out, and without the menu the band
/// carries it itself.
pub fn welcome_sign_out(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let signing_out = s.shell.signing_out;
    luma_ui::button(
        if signing_out {
            "Signing out…"
        } else {
            "Sign out"
        },
        luma_ui::Enabled::from(!signing_out),
    )
    .key("welcome-sign-out")
    .on_press_tx(|s: &mut Luma, tx| s.emit(Event::SignOut, tx))
    .agent_node(Role::Button, "Sign out")
    .el()
}
