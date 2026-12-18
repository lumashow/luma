use luma_core::Luma;
use luma_ui::float::Nav;
use rune::{Key, KeyEvent, Tx};

use super::{ImportChoice, Purpose, Route, dialog, dialog_mut, open};

pub(crate) fn show_add_tracks(s: &mut Luma, tx: &mut Tx) {
    open(s, Route::TrackBrowser, Purpose::AddToVenue, tx);
}

pub(crate) fn show_track_to_play(s: &mut Luma, tx: &mut Tx) {
    open(s, Route::TrackBrowser, Purpose::PlayVirtual, tx);
}

pub(crate) fn show_track_import(s: &mut Luma, tx: &mut Tx) {
    if let Some(activity) = &mut crate::library_mut(s).import {
        activity.seen = true;
    }
    open(s, Route::Progress, Purpose::AddToVenue, tx);
}

pub(super) fn route_to(s: &mut Luma, route: Route, tx: &mut Tx) {
    if let Some(state) = dialog_mut(s) {
        state.request(route, tx);
    }
    super::preview::reap_preview(s, tx);
}

pub(super) fn key(s: &mut Luma, event: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(state) = dialog(s) else {
        return false;
    };
    let route = state.route();
    let query_empty = state.query_is_empty(route);
    let menu_open = state.source_menu;
    if event.mods.shift && matches!(event.key, Key::Left | Key::Right) {
        let step = if event.key == Key::Left {
            -super::preview::SEEK_STEP
        } else {
            super::preview::SEEK_STEP
        };
        return super::preview::nudge_source_preview(s, step);
    }
    if matches!(&event.key, Key::Text(t) if t == " ") && !event.mods.cmd {
        return space(s, tx);
    }
    match Nav::of(event, query_empty) {
        // Innermost first: escape closes the menu if one is open, and only
        // then the dialog — the same order the shell dismisses in.
        Some(Nav::Dismiss) if menu_open => toggle_source_menu(s),
        Some(Nav::Dismiss) => super::close(s, tx),
        Some(Nav::Back) => back(s, route, tx),
        Some(Nav::Step(delta)) => step(s, route, delta, tx),
        Some(Nav::Open) => activate(s, route, tx),
        // The commit chord is `Action::ImportTracks`, wherever the shortcut
        // table puts it: a rebind leaves ⌘↵ meaning nothing.
        Some(Nav::Submit) | None => return false,
    }
    true
}

pub(crate) fn chord(s: &mut Luma, tx: &mut Tx) -> bool {
    let Some(route) = dialog(s).map(super::AddTracks::route) else {
        return false;
    };
    submit(s, route, tx);
    true
}

/// `false` — so the field
/// types a space — when the person is typing a query rather than walking the
/// list.
fn space(s: &mut Luma, tx: &mut Tx) -> bool {
    let Some(state) = dialog(s) else {
        return false;
    };
    if state.route() != Route::SourceLibrary
        || !(state.source_navigating || state.source_filter.is_empty())
    {
        return false;
    }
    let Some(id) = state.active_source_track().map(|track| track.id.clone()) else {
        return false;
    };
    super::preview::toggle_source_preview(s, &id, tx);
    true
}

fn step(s: &mut Luma, route: Route, delta: isize, tx: &mut Tx) {
    let Some(state) = dialog_mut(s) else {
        return;
    };
    let count = state.row_count(route);
    if count == 0 {
        return;
    }
    let wrap = |at: usize| (at as isize + delta).rem_euclid(count as isize) as usize;
    match route {
        Route::TrackBrowser => {
            state.browser_active = wrap(state.browser_active);
            if let Some(track) = state.browser_shown.get(state.browser_active) {
                tx.scroll_into_view(super::browser::row_key(&track.id));
            }
        }
        Route::SourceLibrary => {
            state.source_active = wrap(state.source_active);
            state.source_navigating = true;
            if let Some(track) = state.active_source_track() {
                tx.scroll_into_view(super::source::row_key(&track.id));
            }
        }
        Route::Sources => state.source_cursor = wrap(state.source_cursor),
        Route::Progress | Route::Connect(_) => {}
    }
}

fn activate(s: &mut Luma, route: Route, tx: &mut Tx) {
    let Some(state) = dialog(s) else {
        return;
    };
    match route {
        Route::TrackBrowser => {
            let Some(track) = state
                .browser_shown
                .get(state.browser_active)
                .map(|t| t.id.clone())
            else {
                return;
            };
            super::browser::pick_library_track(s, track, tx);
        }
        // The source list is multi-select: activating a row toggles it, and
        // ⌘⏎ is what commits the set.
        Route::SourceLibrary => {
            let Some(id) = state.active_source_track().map(|track| track.id.clone()) else {
                return;
            };
            super::source::toggle_source_track(s, &id);
        }
        Route::Sources => {
            let Some(kind) = state.shown_sources().get(state.source_cursor).copied() else {
                return;
            };
            super::deck_sources::choose_deck_source(s, kind, tx);
        }
        Route::Connect(kind) => super::deck_sources::keep_source(s, kind, tx),
        Route::Progress => {}
    }
}

pub(super) fn submit(s: &mut Luma, route: Route, tx: &mut Tx) {
    match route {
        // "Import" is a question — from where? — so the chord opens the menu
        // that asks it rather than guessing a source.
        Route::TrackBrowser if !picking_to_play(s) => {
            toggle_source_menu(s);
        }
        Route::TrackBrowser | Route::Sources => {}
        Route::SourceLibrary => super::source::import_source_selection(s, tx),
        Route::Progress => super::close(s, tx),
        Route::Connect(kind) => super::deck_sources::keep_source(s, kind, tx),
    }
}

fn picking_to_play(s: &Luma) -> bool {
    dialog(s)
        .is_some_and(|state| matches!(state.purpose, Purpose::PlayVirtual | Purpose::AddSource))
}

pub(super) fn toggle_source_menu(s: &mut Luma) {
    if let Some(state) = dialog_mut(s) {
        state.source_menu = !state.source_menu;
    }
}

/// The two DJ libraries open their browser route; files go straight to the
/// platform picker, because there is no list to show first.
pub(super) fn choose_import_source(s: &mut Luma, choice: ImportChoice, tx: &mut Tx) {
    if let Some(state) = dialog_mut(s) {
        state.source_menu = false;
    }
    match choice {
        ImportChoice::EngineDj => super::source::choose_source(s, true, tx),
        ImportChoice::Rekordbox => super::source::choose_source(s, false, tx),
        ImportChoice::Files => super::import::import_track_files(false, tx),
        ImportChoice::Folder => super::import::import_track_files(true, tx),
    }
}

/// At the root there is nowhere back to go, so the whole
/// dialog closes — the same thing the gesture means one level down.
pub(super) fn back(s: &mut Luma, route: Route, tx: &mut Tx) {
    let Some(state) = dialog(s) else {
        return;
    };
    let parent = state.parent(route);
    // Backing out of a source's page is not keeping it.
    if matches!(route, Route::Connect(_)) {
        super::deck_sources::abandon_source_trial(s, tx);
    }
    match parent {
        Some(parent) => route_to(s, parent, tx),
        None => super::close(s, tx),
    }
}
