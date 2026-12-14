//! A menu rather than the picker's dialog, because switching venue is the
//! everyday act and a list one press deep is all it needs. The dialog stays
//! for what needs a field: the menu's acts open it straight at their route.

use luma_core::keymap::Action;
use luma_core::workspace::{Mode, Target};
use luma_core::{Event, Luma};
use luma_lib::models::venues::Venue;
use luma_ui::float::{self, RowState};
use luma_ui::icons::{IconName, icon};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, glass, shortcut};
use rune::{Cx, El, Tx, el, row, text};

use crate::picker::{self, Entry};
use crate::{me, me_mut};

const VENUE_MENU_WIDTH: f32 = 260.;
const TRIGGER: &str = "venue-menu-trigger";

pub(crate) struct OpenVenue {
    pub(crate) id: String,
    name: String,
    shared: bool,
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

pub(crate) struct VenueMenu {
    generation: u64,
    venues: Option<Result<Vec<Venue>, ()>>,
}

fn toggle(s: &mut Luma) {
    if me(s).menu.is_some() {
        return close(s);
    }
    let generation = {
        let me = me_mut(s);
        me.picker_generation = me.picker_generation.wrapping_add(1);
        me.picker_generation
    };
    me_mut(s).menu = Some(VenueMenu {
        generation,
        venues: None,
    });
    let pending = s.library.venues();
    s.spawn(pending, move |s, result, _| {
        if let Some(menu) = me_mut(s)
            .menu
            .as_mut()
            .filter(|menu| menu.generation == generation)
        {
            menu.venues = Some(result.map_err(|error| {
                log::warn!("could not read the venues: {error}");
            }));
        }
    });
}

/// Every row does this first: the gesture is over the moment one is pressed.
fn close(s: &mut Luma) {
    me_mut(s).menu = None;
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
        let gone = !venues.iter().any(|venue| venue.id == venue_id);
        match me_mut(s).open.as_mut().filter(|open| open.id == venue_id) {
            Some(open) if open.gone != gone => {
                open.gone = gone;
                true
            }
            _ => false,
        }
    });
}

/// The page on screen comes along: a switch changes the venue, not where the
/// person is in it.
fn switch(s: &mut Luma, id: &str, tx: &mut Tx) {
    let venue = me(s)
        .menu
        .as_ref()
        .and_then(|menu| menu.venues.as_ref())
        .and_then(|venues| venues.as_ref().ok())
        .and_then(|venues| venues.iter().find(|venue| venue.id == id).cloned());
    close(s);
    let current = me(s).open.as_ref().map(|open| open.id.clone());
    if let Some(venue) = venue.filter(|venue| Some(&venue.id) != current.as_ref()) {
        let id = venue.id.clone();
        picker::open_venue(s, venue, tx);
        land_on(s, id, tx);
    }
}

/// Rig and Live always have something to show, so a venue seen for the first
/// time opens their body; Arrange lands on the song list, which the library
/// area carries the selected song to.
fn land_on(s: &mut Luma, venue: String, tx: &mut Tx) {
    let target = match s.workspace.mode() {
        Mode::Rig => Target::Venue { venue },
        Mode::Live => Target::Perform { venue },
        Mode::Arrange => return,
    };
    if s.workspace.active().is_none() {
        s.emit(
            Event::Open {
                target,
                thread: None,
            },
            tx,
        );
    }
}

pub fn venue_crumb(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let name = me(s)
        .open
        .as_ref()
        .map_or_else(|| "Venues".to_string(), |open| open.name.clone());
    if let Some(menu) = me(s).menu.as_ref() {
        float::mount(float::anchored_below(
            "venue-menu",
            TRIGGER,
            float::Dismiss::on_press_out(|s: &mut Luma, _| close(s)),
            venue_menu(s, menu),
        ));
    }
    float::nav_row(RowState::of(me(s).menu.is_some(), false), TRIGGER)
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

fn quiet(words: &str) -> El {
    text(words.to_string())
        .font(fonts::sans(11.0, fonts::REGULAR))
        .color(glass::ink(glass::TEXT_TERTIARY))
}

#[derive(Clone)]
enum Act {
    Dialog(Entry),
    Settings,
    SignOut,
}

fn venue_menu(s: &Luma, menu: &VenueMenu) -> El {
    let open = me(s).open.as_ref();
    let current = open.map(|open| open.id.as_str());
    let mut card = float::popover_card()
        .w(VENUE_MENU_WIDTH)
        .child(menu_heading("Venues"));
    match &menu.venues {
        None => card = card.child(menu_note("Loading venues…")),
        Some(Err(())) => card = card.child(menu_note("Could not load your venues")),
        Some(Ok(venues)) => {
            // The open venue, when it has left the library: still on screen,
            // so still in the list, with what became of it.
            if let Some((name, state)) =
                open.and_then(|open| Some((open.name.clone(), open.gone_state()?)))
            {
                card = card.child(
                    menu_row("venue-menu:gone".to_owned(), name.clone())
                        .child(quiet(state).agent_node(Role::Text, format!("{name}: {state}"))),
                );
            }
            for venue in venues {
                let here = current == Some(venue.id.as_str());
                let id = venue.id.clone();
                let mut entry = menu_row(format!("venue-menu:{}", venue.id), venue.name.clone())
                    .on_press_tx(move |s: &mut Luma, tx| switch(s, &id, tx));
                if let Some(status) = s.venue_chat_status(&venue.id) {
                    entry = entry.child(crate::picker::status_dot(status, &venue.name));
                }
                if venue.is_member() {
                    entry = entry.child(
                        quiet("Shared with you")
                            .agent_node(Role::Text, format!("{} is shared with you", venue.name)),
                    );
                }
                card = card.child(
                    entry
                        .child(float::check(here))
                        .agent_node(Role::Row, venue.name.clone()),
                );
            }
        }
    }
    let share = menu
        .venues
        .as_ref()
        .and_then(|venues| venues.as_ref().ok())
        .and_then(|venues| {
            venues
                .iter()
                .find(|venue| current == Some(venue.id.as_str()))
        })
        .filter(|venue| picker::shareable(venue))
        .map(|venue| (venue.id.clone(), venue.name.clone()));
    let act = |key: &'static str, label: String, chord: Option<Action>, act: Act| {
        let mut entry =
            menu_row(key.to_string(), label.clone()).on_press_tx(move |s: &mut Luma, tx| {
                close(s);
                match act.clone() {
                    Act::Dialog(entry) => picker::show_dialog(s, Some(entry)),
                    Act::Settings => s.shell.settings_open = true,
                    Act::SignOut => s.emit(Event::SignOut, tx),
                }
            });
        if let Some(keys) = chord.and_then(|action| crate::picker::keys_for(s, action)) {
            entry = entry.child(shortcut::cap_of(keys));
        }
        entry.agent_node(Role::Row, label)
    };
    card = card
        .child(menu_rule())
        .child(act(
            "venue-menu-new",
            "New venue…".into(),
            None,
            Act::Dialog(Entry::Create),
        ))
        .child(act(
            "venue-menu-join",
            "Join with code…".into(),
            None,
            Act::Dialog(Entry::Join),
        ));
    if let Some((id, name)) = share {
        card = card.child(act(
            "venue-menu-share",
            format!("Share {name}…"),
            None,
            Act::Dialog(Entry::Share(id)),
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

fn menu_heading(words: &'static str) -> El {
    row()
        .h(24.0)
        .items_center()
        .px(float::ROW_INSET)
        .child(quiet(words))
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
