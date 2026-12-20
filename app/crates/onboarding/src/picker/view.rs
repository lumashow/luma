use luma_core::Luma;
use luma_core::keymap::{Action, SHORTCUTS};
use luma_lib::models::venues::{
    ROLE_OWNER, SHARE_CODE_ALPHABET, SHARE_CODE_LEN, Venue, VenueMember,
};
use luma_ui::Borders as _;
use luma_ui::float::{self, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::shortcut::{self, Keystroke};
use luma_ui::text_input::{self, TextInput};
use luma_ui::{fonts, glass, ladder, radius};
use rune::{Cursor, Cx, El, KeyEvent, ScrollSpec, Tx, col, el, row, text};

use super::share;
use super::{
    Route, Sharing, VenuePicker, cancel_create, cancel_join, close_share, code_changed, create,
    create_demo, display_code, join, key, member_name, name_changed, open_listed, picker,
    query_changed, shareable, show_create, show_join,
};
use crate::age::{local_date, relative_age};

/// Venue rows are taller than a track row: a venue carries a name, a
/// description and a date, and the row is the primary object on this screen
/// rather than one of hundreds.
const CARD_HEIGHT: f32 = 54.;

fn field_of(s: &mut Luma, pick: fn(&mut VenuePicker) -> &mut TextInput) -> &mut TextInput {
    let me = crate::me_mut(s);
    match me.picker.is_some() {
        true => pick(me.picker.as_mut().unwrap()),
        false => &mut me.scratch,
    }
}

pub(crate) fn keys_for(s: &Luma, action: Action) -> Option<String> {
    let shortcut = SHORTCUTS.iter().find(|row| row.action == action)?;
    let keys = s
        .shell
        .shortcuts
        .value()
        .get(shortcut.id)
        .and_then(|keys| keys.first().cloned())
        .or_else(|| shortcut.keys.first().map(|key| (*key).to_string()))?;
    Keystroke::parse(&keys).map(|stroke| shortcut::binding_text(&[stroke]))
}

fn status_dot(status: luma_core::agent_links::ChatStatus, subject: &str) -> El {
    use luma_core::agent_links::ChatStatus;
    let (color, word) = match status {
        ChatStatus::Working => (ladder::status_warn(), "working"),
        ChatStatus::Finished => (ladder::status_ok(), "finished"),
    };
    el().size(6.0, 6.0)
        .radius(3.0)
        .fill(color)
        .agent_node(Role::Text, format!("{subject} {word}"))
}

pub fn welcome_page(s: &Luma, _cx: &mut Cx<Luma>) -> Option<El> {
    let state = picker(s).filter(|state| state.welcoming())?;
    let option =
        |title: &'static str, hint: &'static str, key: &'static str, act: fn(&mut Luma)| {
            float::menu_row(RowState::Rest, key)
                .focusable(true)
                .w(200.0)
                // A resting plate: with no list around them, the hover wash alone
                // would leave these reading as captions.
                .fill(glass::ink(0.04))
                .px(16.0)
                .py(12.0)
                .radius(radius::PANEL)
                .on_press(act)
                .child(
                    col()
                        .grow(1.0)
                        .items_center()
                        .gap(2.0)
                        .child(
                            text(title)
                                .font(fonts::sans(17.0, fonts::REGULAR))
                                .color(ladder::foreground()),
                        )
                        .child(
                            text(hint)
                                .font(fonts::sans(12.5, fonts::REGULAR))
                                .color(ladder::muted_foreground()),
                        ),
                )
                .agent_node(Role::Button, title)
        };
    Some(
        col()
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .items_center()
            .justify_center()
            .gap(28.0)
            .px(40.0)
            .child(
                text("Light it up.")
                    .font(fonts::sans(32.0, fonts::SEMIBOLD).lh(38.0))
                    .color(ladder::foreground())
                    .agent_node(Role::Text, "Light it up"),
            )
            .child(
                row()
                    .gap(8.0)
                    .child(option(
                        "Demo venue",
                        if state.creating {
                            "Setting up…"
                        } else {
                            "A stage ready to light"
                        },
                        "welcome-demo",
                        create_demo,
                    ))
                    .child(option(
                        "New venue",
                        "Start from scratch",
                        "welcome-create",
                        show_create,
                    ))
                    .child(option(
                        "Join a venue",
                        "Invite code",
                        "welcome-join",
                        show_join,
                    )),
            )
            .children(state.create_failed.then(|| {
                el().max_w(560.0).child(luma_ui::notice::line(
                    "The venue was not created".to_owned(),
                ))
            })),
    )
}

/// Like the track palette, the picker owns its own morph card: the shell
/// hands it no box to live in.
pub(crate) fn card(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let Some(state) = picker(s) else {
        return el();
    };
    luma_ui::dialog::morph::card(state.morph(), "Venue dialog", |route| {
        route_body(s, state, *route)
    })
}

fn route_body(s: &Luma, state: &VenuePicker, route: Route) -> El {
    let body = match route {
        Route::Browse => browser(s, state),
        Route::Create => create_body(state),
        Route::Join => join_body(state),
        Route::Share => share_body(state),
    };
    col()
        .w_full()
        .h_full()
        .clip_rounded(0.0)
        .child(header(s, state, route))
        .child(col().grow(1.0).min_h(0.0).w_full().child(body))
        .child(footer(s, state, route))
        .on_key(|s: &mut Luma, event: &KeyEvent, tx: &mut Tx| key(s, event, tx))
}

fn header(s: &Luma, state: &VenuePicker, route: Route) -> El {
    let mut band = float::header_band();
    let back: Option<(bool, fn(&mut Luma, &mut Tx))> = match route {
        Route::Browse => None,
        Route::Create => Some((!state.creating, cancel_create)),
        Route::Join => Some((!state.joining, cancel_join)),
        Route::Share => Some((true, close_share)),
    };
    if let Some((enabled, go_back)) = back {
        let mut cap = float::key_cap().key("venue-dialog-back");
        cap = if enabled {
            float::key_cap_pressable(cap)
                .focusable(true)
                .on_press_tx(move |s: &mut Luma, tx| go_back(s, tx))
        } else {
            cap
        };
        band = band.child(
            cap.child(
                IconName::ArrowLeft
                    .el(12.5)
                    .color(ladder::foreground_alpha(0.70)),
            )
            // Named for where it goes: the window's own Back is a button too.
            .agent_node(
                Role::Button,
                match route {
                    Route::Create => "Cancel",
                    Route::Share => "Back to venues",
                    _ => "Back",
                },
            )
            .agent_disabled(!enabled),
        );
    }
    band = band.child(match route {
        Route::Share => share_title(state),
        // The code is typed into its places in the body.
        Route::Join => text("Join a venue")
            .grow(1.0)
            .min_w(0.0)
            .font(fonts::sans(14.0, fonts::REGULAR))
            .color(ladder::foreground())
            .agent_node(Role::Text, "Join a venue"),
        _ => field(state, route),
    });
    if route == Route::Browse && state.loaded && !state.load_failed {
        band = band.child(join_entry(s));
    }
    if let Some(chip) = commit_chip(s, state, route) {
        band = band.child(chip);
    }
    band.child(
        float::key_cap_pressable(float::key_cap())
            .key("close-venues")
            .focusable(true)
            .on_press_tx(|s: &mut Luma, tx| {
                s.dismiss_overlay(tx);
            })
            .child(float::cap_text("esc"))
            .agent_node(Role::Button, "Close"),
    )
}

/// Browse's filter and Create's name share one slot, because they are the
/// same question one step apart.
fn field(state: &VenuePicker, route: Route) -> El {
    let (input, placeholder, key): (&TextInput, &str, &str) = match route {
        Route::Browse => (&state.search, "Search venues…", "venue-search"),
        Route::Create => (&state.name, "Venue name", "venue-name"),
        Route::Join | Route::Share => return el(),
    };
    // The semantic label is the value once there is one: a driver asserting
    // on this field is asking what it says.
    let label = if input.is_empty() {
        placeholder.to_string()
    } else {
        input.text().to_string()
    };
    let view = match route {
        Route::Browse => input
            .view(|s: &mut Luma| field_of(s, |p| &mut p.search))
            .on_event(|s: &mut Luma, event, _| {
                if event == text_input::Event::Edited {
                    query_changed(s);
                }
            }),
        _ => input
            .view(|s: &mut Luma| field_of(s, |p| &mut p.name))
            .on_event(|s: &mut Luma, event, _| {
                if event == text_input::Event::Edited {
                    name_changed(s);
                }
            }),
    };
    el().grow(1.0)
        .min_w(0.0)
        .child(
            view.key(key)
                .on_key(|s: &mut Luma, event: &KeyEvent, tx: &mut Tx| super::key(s, event, tx))
                .build(),
        )
        .agent_node(Role::Input, label)
        .agent_focused(input.is_focused())
}

/// Share's header names the room, in the slot every other route puts its
/// field: the question this route answers is "who can open this?".
fn share_title(state: &VenuePicker) -> El {
    let name = state
        .sharing
        .as_ref()
        .map(|sharing| sharing.venue.name.clone())
        .unwrap_or_default();
    row()
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .items_center()
        .child(
            text("Share")
                .font(fonts::sans(14.0, fonts::REGULAR))
                .color(ladder::muted_foreground()),
        )
        .child(
            text(name.clone())
                .truncate()
                .shrink()
                .font(fonts::sans(14.0, fonts::MEDIUM))
                .color(ladder::foreground()),
        )
        .agent_node(Role::Text, format!("Share {name}"))
}

/// Browse's way to Join: a quiet chip beside the lit Create chip, because
/// joining is the less common of the two ways to get a venue.
fn join_entry(s: &Luma) -> El {
    let mut chip = quiet_chip()
        .key("show-join-venue")
        .focusable(true)
        .on_press(show_join);
    if let Some(keys) = keys_for(s, Action::JoinVenue) {
        chip = chip.child(
            text(keys)
                .font(fonts::mono(11.0, fonts::REGULAR))
                .color(ladder::foreground_alpha(0.5)),
        );
    }
    chip.child(quiet_label("Join"))
        .agent_node(Role::Button, "Join a venue")
}

fn quiet_chip() -> El {
    row()
        .h(float::KEY_CAP_HEIGHT)
        .px(8.0)
        .radius(radius::CAP)
        .center()
        .gap(5.0)
        .fill(glass::ink(0.06))
        .cursor(Cursor::Pointer)
        .hover_fill(glass::ink(0.10))
}

fn quiet_label(words: &str) -> El {
    text(words.to_string())
        .font(fonts::sans(12.0, fonts::REGULAR))
        .color(ladder::foreground_alpha(0.85))
}

/// One label per intent, because from where the person sits it is one
/// intent.
fn commit_chip(s: &Luma, state: &VenuePicker, route: Route) -> Option<El> {
    let (glyph, label, enabled, act): (Option<El>, &str, bool, fn(&mut Luma, &mut Tx)) = match route
    {
        Route::Browse if !state.loaded || state.load_failed => return None,
        Route::Browse => (
            keys_for(s, Action::CreateVenue).map(|keys| {
                text(keys)
                    .font(fonts::mono(11.0, fonts::REGULAR))
                    .color(ladder::background())
            }),
            "Create venue",
            true,
            |s, _| show_create(s),
        ),
        Route::Create => (
            Some(return_glyph()),
            if state.creating {
                "Creating…"
            } else {
                "Create venue"
            },
            !state.name.text().trim().is_empty() && !state.creating,
            create,
        ),
        Route::Join => (
            Some(return_glyph()),
            if state.joining { "Joining…" } else { "Join" },
            !state.code.text().trim().is_empty() && !state.joining,
            join,
        ),
        Route::Share => return None,
    };
    let mut chip = float::btn_primary_chip().key("venue-dialog-commit");
    chip = if enabled {
        chip.focusable(true)
            .on_press_tx(move |s: &mut Luma, tx| act(s, tx))
    } else {
        chip.opacity(float::INERT_OPACITY)
    };
    // The glyph must match the chord the footer legend promises.
    if let Some(glyph) = glyph {
        chip = chip.child(glyph);
    }
    Some(
        chip.child(float::primary_text(label, 12.0))
            .agent_node(Role::Button, label)
            .agent_disabled(!enabled),
    )
}

fn return_glyph() -> El {
    IconName::Return.el(12.5).color(ladder::background())
}

fn footer(s: &Luma, state: &VenuePicker, route: Route) -> El {
    let mut band = float::footer_band();
    let hint = |action: Action, label: &'static str| {
        keys_for(s, action).map(|keys| shortcut::hint_of(keys, label))
    };
    let mut hints: Vec<El> = Vec::new();
    match route {
        Route::Browse => {
            hints.push(float::key_hint_pair(
                IconName::ArrowUp,
                IconName::ArrowDown,
                "Navigate",
            ));
            hints.push(float::key_hint(IconName::ArrowRight, "Open"));
            hints.extend(hint(Action::CreateVenue, "Create"));
            hints.extend(hint(Action::JoinVenue, "Join"));
            if state.shown.get(state.active).is_some_and(shareable) {
                hints.extend(hint(Action::ShareVenue, "Share"));
            }
        }
        Route::Create => {
            hints.push(float::key_hint(IconName::ArrowLeft, "Back"));
            hints.push(float::key_hint(IconName::Return, "Create"));
        }
        Route::Join => {
            hints.push(float::key_hint(IconName::ArrowLeft, "Back"));
            hints.push(float::key_hint(IconName::Return, "Join"));
        }
        Route::Share => {
            hints.push(float::key_hint(IconName::ArrowLeft, "Back"));
            if state
                .sharing
                .as_ref()
                .is_some_and(|sharing| sharing.venue.share_code.is_some())
            {
                hints.extend(hint(Action::CopyShareCode, "Copy code"));
            }
        }
    }
    for hint in hints {
        band = band.child(hint);
    }
    band.child(el().grow(1.0).min_w(0.0))
}

fn browser(s: &Luma, state: &VenuePicker) -> El {
    if state.load_failed {
        return venue_error();
    }
    if !state.loaded {
        return float::viewport().w_full().child(
            float::list().child(float::skeleton_rows(5).agent_node(Role::Text, "Loading venues…")),
        );
    }
    if state.shown.is_empty() {
        return float::viewport().w_full().child(float::list().child(
            float::empty_row("No matching venues").agent_node(Role::Text, "No matching venues"),
        ));
    }
    venue_list(s, state)
}

/// Every venue is built rather than virtualised: a catalogue is tens of
/// venues, not thousands, and every venue must stay reachable by keyboard.
fn venue_list(s: &Luma, state: &VenuePicker) -> El {
    let mut list = float::list();
    for (index, venue) in state.shown.iter().enumerate() {
        list = list.child(venue_card(s, venue, index == state.active));
    }
    // The gutters live on the viewport, outside the scroller: vertical
    // padding inside a scroll container pinned the last venue flush to the
    // footer when it was scrolled into view.
    float::viewport().w_full().child(
        col()
            .key("venue-list")
            .w_full()
            .h_full()
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(list),
    )
}

fn venue_card(s: &Luma, venue: &Venue, cursor: bool) -> El {
    let id = venue.id.clone();
    let mut words = col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(
        text(venue.name.clone())
            .truncate()
            .font(fonts::sans(14.0, fonts::MEDIUM))
            .color(ladder::foreground()),
    );
    if let Some(description) = &venue.description {
        words = words.child(
            text(description.clone())
                .truncate()
                .font(fonts::sans(12.0, fonts::REGULAR))
                .color(ladder::muted_foreground()),
        );
    }
    let mut card = float::menu_row(RowState::of(false, cursor), format!("venue-{id}"))
        .focusable(true)
        .w_full()
        .h(CARD_HEIGHT)
        .px(10.0)
        .gap(12.0)
        .on_press_tx(move |s: &mut Luma, tx| open_listed(s, &id, tx))
        .child(words);
    if let Some(status) = s.venue_chat_status(&venue.id) {
        card = card.child(status_dot(status, &venue.name));
    }
    // Whose room this is, said once: a venue someone shared carries the word;
    // a venue this account owns carries the way to share it, shown where the
    // pointer or the keyboard is so a list of rooms does not read as a list
    // of buttons.
    if venue.is_member() {
        card = card.child(
            text("Shared with you")
                .font(fonts::sans(11.0, fonts::REGULAR))
                .color(ladder::muted_foreground())
                .agent_node(Role::Text, format!("{} is shared with you", venue.name)),
        );
    }
    if shareable(venue) {
        let id = venue.id.clone();
        let mut chip = quiet_chip()
            .key(format!("share-{id}"))
            .focusable(true)
            .on_press_tx(move |s: &mut Luma, tx| share::show(s, &id, tx))
            .child(quiet_label("Share"))
            .agent_node(Role::Button, format!("Share {}", venue.name));
        if !cursor {
            chip = chip.group_opacity(0.0, 1.0);
        }
        card = card.child(chip);
    }
    card.child(
        text(local_date(&venue.updated_at))
            .font(fonts::sans(11.0, fonts::REGULAR))
            .color(ladder::muted_foreground()),
    )
    .agent_node(Role::Card, venue.name.clone())
}

/// The words are fixed and the backend's text is in the log: a catalogue read
/// that fails is a bug, and a backend can hand back thousands of lines.
fn venue_error() -> El {
    col()
        .w_full()
        .h_full()
        .items_center()
        .justify_center()
        .gap(12.0)
        .px(40.0)
        .child(
            row()
                .w_full()
                .max_w(520.0)
                .h(36.0)
                .clip_rounded(0.0)
                .center()
                .child(luma_ui::notice::line("Could not load your venues"))
                .agent_node(Role::Card, "Venue error viewport"),
        )
        .child(
            float::btn("Retry", "retry-venues")
                .focusable(true)
                .on_press(super::show_venues)
                .agent_node(Role::Button, "Retry"),
        )
}

/// Create and Join are the same screen asking different things.
fn prompt(heading: &str, line: &str, refused: Option<String>) -> El {
    let mut column = col()
        .w_full()
        .h_full()
        .items_center()
        .justify_center()
        .gap(10.0)
        .px(40.0)
        .child(
            text(heading.to_string())
                .font(fonts::sans(22.0, 300.0))
                .color(ladder::foreground())
                .agent_node(Role::Text, heading.to_string()),
        )
        .child(
            text(line.to_string())
                .wrap()
                .font(fonts::sans(12.5, fonts::REGULAR))
                .color(ladder::muted_foreground()),
        );
    if let Some(refused) = refused {
        column = column.child(el().max_w(560.0).child(luma_ui::notice::line(refused)));
    }
    column
}

fn create_body(state: &VenuePicker) -> El {
    let heading = if state.venues.is_empty() {
        "Create your first venue"
    } else {
        "A new room to light"
    };
    prompt(
        heading,
        if cfg!(target_os = "macos") {
            "Name it in the field above, then press Return."
        } else {
            "Name it in the field above, then press Enter."
        },
        state
            .create_failed
            .then(|| "The venue was not created".to_owned()),
    )
    .children(
        (crate::mvr::ENABLED && !state.creating)
            .then(|| float::btn("Import MVR…", "venue-import").on_press_tx(crate::mvr::pick)),
    )
}

fn join_body(state: &VenuePicker) -> El {
    let typed: Vec<(char, bool)> = state
        .code
        .text()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .take(SHARE_CODE_LEN)
        .map(|c| {
            let wrong = !c.is_ascii() || !SHARE_CODE_ALPHABET.contains(&(c as u8));
            (c, wrong)
        })
        .collect();
    let line = if typed.iter().any(|(_, wrong)| *wrong) {
        "Codes never use 0, O, 1, I, L or U."
    } else if state.joining {
        "Joining…"
    } else {
        "Type or paste the code the venue's owner shared with you."
    };
    let label = if state.code.is_empty() {
        "Invite code".to_string()
    } else {
        state.code.text().to_string()
    };
    let input = state
        .code
        .view(|s: &mut Luma| field_of(s, |p| &mut p.code))
        .key("venue-code")
        .on_key(|s: &mut Luma, event: &KeyEvent, tx: &mut Tx| key(s, event, tx))
        .on_event(|s: &mut Luma, event, tx| {
            if event == text_input::Event::Edited {
                code_changed(s, tx);
            }
        });
    let focused = state.code.is_focused();
    let mut column = prompt("Enter your invite code", line, None).child(
        el().pt(14.0).child(
            luma_ui::code_entry::places(
                &typed,
                SHARE_CODE_LEN,
                Some(SHARE_CODE_LEN / 2),
                Some(input),
                !state.joining,
            )
            .agent_node(Role::Input, label)
            .agent_focused(focused),
        ),
    );
    if let Some(refused) = &state.join_error {
        column = column.child(
            el().pt(6.0)
                .max_w(560.0)
                .child(luma_ui::notice::line(refused.clone())),
        );
    }
    column
}

fn share_body(state: &VenuePicker) -> El {
    let Some(sharing) = state.sharing.as_ref() else {
        return el();
    };
    col()
        .w_full()
        .h_full()
        .px(16.0)
        .pt(16.0)
        .gap(18.0)
        .child(code_section(sharing))
        .child(people_section(sharing))
}

fn code_section(sharing: &Sharing) -> El {
    let live = !sharing.busy;
    let action = |label: &'static str,
                  key: &'static str,
                  node: &'static str,
                  act: fn(&mut Luma, &mut Tx)| {
        let mut button = float::btn(label, key).focusable(true);
        button = if live {
            button.on_press_tx(move |s: &mut Luma, tx| act(s, tx))
        } else {
            button.opacity(float::INERT_OPACITY)
        };
        button.agent_node(Role::Button, node).agent_disabled(!live)
    };
    let plate = row()
        .grow(1.0)
        .min_w(0.0)
        .h(44.0)
        .px(14.0)
        .radius(radius::PANEL)
        .fill(glass::ink(0.04))
        .border_all(1.0, glass::hairline(0.06))
        .items_center();
    let line = row().items_center().gap(6.0);
    let line = match display_code(&sharing.venue) {
        Some(shown) => line
            .child(
                plate.child(
                    text(shown.clone())
                        .font(fonts::mono(20.0, fonts::MEDIUM))
                        .color(ladder::foreground())
                        .agent_node(Role::Text, shown),
                ),
            )
            .child(action(
                if sharing.copied { "Copied" } else { "Copy" },
                "copy-share-code",
                "Copy code",
                share::copy_code,
            ))
            .child(action(
                "New code",
                "rotate-share-code",
                "New code",
                |s, _| share::rotate_code(s),
            ))
            .child(action(
                "Revoke",
                "revoke-share-code",
                "Revoke code",
                |s, _| share::revoke_code(s),
            )),
        None => {
            let mut button = float::btn_primary(if sharing.busy {
                "Creating…"
            } else {
                "Create invite code"
            })
            .key("create-share-code")
            .focusable(true);
            button = if live {
                button.on_press(share::rotate_code)
            } else {
                button.opacity(float::INERT_OPACITY)
            };
            line.child(
                plate.child(
                    text("No invite code")
                        .font(fonts::sans(13.0, fonts::REGULAR))
                        .color(ladder::muted_foreground())
                        .agent_node(Role::Text, "No invite code"),
                ),
            )
            .child(
                button
                    .agent_node(Role::Button, "Create invite code")
                    .agent_disabled(!live),
            )
        }
    };
    let note = if sharing.venue.share_code.is_some() {
        // Short enough for one line. What a new code or a revoke does to the
        // people already in (nothing) is said by the list below not changing.
        "Anyone with this code can open and edit this venue."
    } else {
        "Create a code and send it to someone to let them open and edit this venue."
    };
    let mut column = col()
        .gap(8.0)
        .child(el().px(2.0).child(float::label("Invite code")))
        .child(line)
        .child(
            el().px(2.0).child(
                text(note)
                    .wrap()
                    .font(fonts::sans(12.0, fonts::REGULAR))
                    .color(ladder::muted_foreground()),
            ),
        );
    if let Some(refused) = sharing.refused {
        column = column.child(el().px(2.0).child(luma_ui::notice::line(refused)));
    }
    column
}

fn people_section(sharing: &Sharing) -> El {
    let heading = match &sharing.members {
        Some(Ok(members)) => format!("People with access · {}", members.len()),
        _ => "People with access".to_string(),
    };
    let mut rows = col().pb(8.0).gap(2.0);
    match &sharing.members {
        None => rows = rows.child(float::empty_row("Loading…")),
        Some(Err(())) => {
            rows = rows.child(
                float::empty_row("Could not load who has the venue")
                    .agent_node(Role::Text, "Could not load who has the venue"),
            );
        }
        Some(Ok(members)) => {
            for member in members {
                let confirming = sharing.confirm_remove.as_deref() == Some(member.uid.as_str());
                rows = rows.child(member_row(member, confirming));
            }
            if members.iter().all(|member| member.is_you) {
                rows = rows.child(
                    float::empty_row("Nobody else has access yet.")
                        .agent_node(Role::Text, "Nobody else has access yet."),
                );
            }
        }
    }
    col()
        .grow(1.0)
        .min_h(0.0)
        .gap(6.0)
        .child(el().px(2.0).child(float::label(heading)))
        .child(
            el().key("venue-members")
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(rows),
        )
}

fn member_row(member: &VenueMember, confirming: bool) -> El {
    let name = member_name(member);
    let detail = if member.role == ROLE_OWNER {
        "Owner".to_string()
    } else {
        match relative_age(&member.since).as_str() {
            "now" => "Joined just now".to_string(),
            age => format!("Joined {age} ago"),
        }
    };
    let name_font = if member.is_you {
        fonts::sans(13.0, fonts::REGULAR)
    } else {
        fonts::mono(12.0, fonts::REGULAR)
    };
    let mut line = row()
        .items_center()
        .gap(10.0)
        .h(40.0)
        .px(float::ROW_INSET)
        .radius(radius::ROW)
        .child(
            text(name.clone())
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate()
                .font(name_font)
                .color(ladder::foreground()),
        )
        .child(
            text(detail)
                .font(fonts::sans(11.5, fonts::REGULAR))
                .color(ladder::muted_foreground()),
        );
    if !member.is_you {
        let uid = member.uid.clone();
        let label = if confirming {
            "Remove access?"
        } else {
            "Remove"
        };
        let mut button = float::btn(label, format!("remove-{uid}"))
            .h(28.0)
            .px(10.0)
            .focusable(true)
            .on_press(move |s: &mut Luma| share::remove_member(s, &uid));
        if confirming {
            button = button.color(ladder::danger());
        }
        line = line.child(button.agent_node(
            Role::Button,
            if confirming {
                format!("Confirm removing {name}")
            } else {
                format!("Remove {name}")
            },
        ));
    }
    line.agent_node(Role::Row, name)
}
